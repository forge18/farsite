use crate::common::shared_daemon;
use farsite_daemon::capture::{
    FilmstripSchedule, MAX_FILMSTRIP_DURATION_MS, MAX_FILMSTRIP_FRAMES, MIN_FILMSTRIP_INTERVAL_MS,
};
use farsite_proto::{
    ActionOp, FilmstripStart, FindQuery, InlineCaptureOptions, IpcCommand, IpcResponse, PdfOptions,
    RequestOptions, ShotOptions,
};
use farsite_testkit::{TestSandbox, ipc_req, ipc_req_with, start_html_server};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_animated_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let html = r#"<!doctype html>
<html>
<head><title>Animated Canvas</title></head>
<body>
  <main>
    <h1>Animation Demo</h1>
    <canvas id="stage" width="240" height="120"></canvas>
    <button id="go">Start Animation</button>
    <div id="status">idle</div>
  </main>
  <script>
    const c = document.getElementById('stage');
    const ctx = c.getContext('2d');
    ctx.fillStyle = '#cc2222';
    ctx.fillRect(0, 0, 240, 120);
    document.getElementById('go').addEventListener('click', () => {
      document.getElementById('status').textContent = 'step-1';
      ctx.fillStyle = '#22aa44';
      ctx.fillRect(20, 20, 120, 80);
      setTimeout(() => {
        document.getElementById('status').textContent = 'step-2';
        ctx.fillStyle = '#2244cc';
        ctx.fillRect(80, 10, 140, 100);
      }, 100);
    });
  </script>
</body>
</html>"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[test]
fn filmstrip_schedule_enforces_hard_caps() {
    let s = FilmstripSchedule::from_params(FilmstripStart::Before, Some(99_999), Some(1));
    assert!(s.capture_before);
    assert_eq!(s.duration_ms, MAX_FILMSTRIP_DURATION_MS);
    assert_eq!(s.interval_ms, MIN_FILMSTRIP_INTERVAL_MS);
    let offsets = s.sample_offsets_ms(true);
    assert!(offsets.len() < MAX_FILMSTRIP_FRAMES);

    let delayed = FilmstripSchedule::from_params(FilmstripStart::DelayMs(150), Some(300), Some(100));
    assert!(!delayed.capture_before);
    assert_eq!(delayed.delay_ms, 150);
    assert_eq!(delayed.sample_offsets_ms(false), vec![0, 100, 200, 300]);
}

#[tokio::test]
async fn chrome_open_shot_and_query_shot_return_inline_base64() {
    let url = format!("{}/", start_animated_server().await);
    let mut state = shared_daemon("cap-shot").await;

    let opts = RequestOptions {
        capture: Some(InlineCaptureOptions { shot: true, ..Default::default() }),
        ..Default::default()
    };
    let IpcResponse::Json { value } = state
        .handle_request(ipc_req_with("s1", opts, IpcCommand::Open { url, headed: false }))
        .await
    else {
        panic!("expected Json response with inline capture");
    };
    assert_eq!(value["capture"]["engine"], "chrome");
    assert_eq!(value["capture"]["filmstrip"], false);
    assert!(value["capture"]["data_uri"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));
    assert!(value["text"].as_str().unwrap().contains("Animated Canvas"));

    let IpcResponse::Json { value: qv } = state
        .handle_request(ipc_req("s1", IpcCommand::Query { include: vec!["map".into(), "shot".into()] }))
        .await
    else {
        panic!("expected Json query response");
    };
    assert!(qv["map"].is_object());
    assert_eq!(qv["shot"]["engine"], "chrome");
    assert!(qv["shot"]["data_uri"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));
}

#[tokio::test]
async fn chrome_act_inline_filmstrip_captures_pre_action_and_animated_ticks() {
    let sandbox = TestSandbox::new("cap-filmstrip");
    let url = format!("{}/", start_animated_server().await);
    let mut state = shared_daemon("cap-filmstrip").await;
    let _ = state.handle_request(ipc_req("s2", IpcCommand::Open { url, headed: false })).await;

    let IpcResponse::Json { value: fv } = state
        .handle_request(ipc_req("s2", IpcCommand::Find(FindQuery {
            query: "start animation".into(), role: Some("button".into()), region: None, limit: 3, ..FindQuery::default() })))
        .await
    else {
        panic!("expected find response");
    };
    let btn_ref = fv["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    let strip_path = sandbox.file("chrome-anim.jpg");

    let opts = RequestOptions {
        capture: Some(InlineCaptureOptions {
            filmstrip: true,
            start: FilmstripStart::Before,
            duration_ms: Some(250),
            interval_ms: Some(100),
            out: Some(strip_path.display().to_string()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let IpcResponse::Json { value: av } = state
        .handle_request(ipc_req_with("s2", opts, IpcCommand::Act { target: btn_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None, }))
        .await
    else {
        panic!("expected Json act response with filmstrip");
    };
    assert_eq!(av["capture"]["engine"], "chrome");
    assert_eq!(av["capture"]["filmstrip"], true);
    assert!(av["capture"]["frame_count"].as_u64().unwrap() >= 4);
    assert!(av["capture"]["width"].as_u64().unwrap() > 320);
    assert!(std::fs::read(&strip_path).unwrap().starts_with(&[0xFF, 0xD8, 0xFF]));
}

#[tokio::test]
async fn chrome_standalone_delayed_filmstrip_captures_bounded_frames() {
    let url = format!("{}/", start_animated_server().await);
    let mut state = shared_daemon("cap-delayed").await;
    let _ = state.handle_request(ipc_req("s3", IpcCommand::Open { url, headed: false })).await;

    let IpcResponse::Json { value: dv } = state
        .handle_request(ipc_req("s3", IpcCommand::Shot(ShotOptions {
            filmstrip: true,
            base64: true,
            start: FilmstripStart::DelayMs(50),
            duration_ms: Some(120),
            interval_ms: Some(60),
            ..Default::default()
        })))
        .await
    else {
        panic!("expected delayed filmstrip shot");
    };
    assert_eq!(dv["filmstrip"], true);
    assert!(dv["frame_count"].as_u64().unwrap() >= 3);
}

#[tokio::test]
async fn chrome_shot_clip_preserves_transparency_and_pdf_options_render() {
    let sandbox = TestSandbox::new("clip-pdf-options");
    let html = r#"<style>html,body{margin:0;background:transparent}#box{position:absolute;left:10px;top:10px;width:12px;height:12px;background:#e02020}.page{height:3000px}</style><div id="box"></div><div class="page"></div>"#;
    let base = start_html_server(html).await;
    let mut daemon = shared_daemon("clip-pdf-options").await;
    let _ = daemon.handle_request(ipc_req("clip-pdf", IpcCommand::Open { url: base, headed: false })).await;
    let shot_path = sandbox.file("clipped.png");
    let IpcResponse::Json { value } = daemon.handle_request(ipc_req("clip-pdf", IpcCommand::Shot(ShotOptions {
        clip: Some((0, 0, 40, 30)), omit_background: true, out: Some(shot_path.display().to_string()), ..Default::default()
    }))).await else { panic!("expected clipped screenshot"); };
    assert_eq!((value["width"].as_u64(), value["height"].as_u64()), (Some(40), Some(30)));
    let frame = farsite_paint::decode_image_to_frame(&std::fs::read(shot_path).unwrap()).unwrap();
    assert_eq!(frame.rgba[3], 0);
    assert!(frame.rgba[(15 * frame.width as usize + 15) * 4 + 3] > 240);

    let pdf_path = sandbox.file("ranged.pdf");
    let mut pdf = PdfOptions::from_path(pdf_path.display().to_string());
    pdf.page_ranges = Some("2".into());
    pdf.scale = Some(0.75);
    let response = daemon.handle_request(ipc_req("clip-pdf", IpcCommand::Pdf(pdf))).await;
    assert!(matches!(response, IpcResponse::Json { .. }), "expected ranged PDF, got {response:?}");
    assert!(std::fs::read(pdf_path).unwrap().starts_with(b"%PDF-"));
}
