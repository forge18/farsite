#[cfg(feature = "live-chrome")]
use farsite_cdp::find_chrome_binary;
use farsite_daemon::capture::{
    FilmstripSchedule, MAX_FILMSTRIP_DURATION_MS, MAX_FILMSTRIP_FRAMES, MIN_FILMSTRIP_INTERVAL_MS,
};
use farsite_daemon::{DaemonConfig, DaemonState};
#[cfg(feature = "live-chrome")]
use farsite_proto::{EngineKind, IpcRequest};
use farsite_proto::{
    ActionOp, FilmstripStart, FindQuery, InlineCaptureOptions, IpcCommand, IpcResponse,
    RequestOptions, ShotOptions,
};
use farsite_testkit::{TestSandbox, ipc_req, ipc_req_with};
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

fn sandbox_state(sandbox: &TestSandbox) -> DaemonState {
    DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    })
}

#[tokio::test]
async fn chrome_open_shot_and_query_shot_return_inline_base64() {
    let sandbox = TestSandbox::new("cap-shot");
    let url = format!("{}/", start_animated_server().await);
    let mut state = sandbox_state(&sandbox);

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
    let mut state = sandbox_state(&sandbox);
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
    let sandbox = TestSandbox::new("cap-delayed");
    let url = format!("{}/", start_animated_server().await);
    let mut state = sandbox_state(&sandbox);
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

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn inline_shot_query_shot_and_timed_filmstrip_work_on_live_chrome() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome enabled but no Chrome binary found"
    );
    let sandbox = TestSandbox::new("cap-chrome");
    let base = start_animated_server().await;
    let url = format!("{base}/");
    let mut state = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    });

    let chr_open = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("cap-chrome".into()),
                engine: EngineKind::Chrome,
                capture: Some(InlineCaptureOptions {
                    shot: true,
                    ..Default::default()
                }),
                ..Default::default()
            },
            command: IpcCommand::Open {
                url: url.clone(),
                headed: false,
            },
        })
        .await;
    let IpcResponse::Json { value: cv } = chr_open else {
        panic!("expected chrome open with inline capture, got: {chr_open:?}");
    };
    assert_eq!(cv["capture"]["engine"], "chrome");
    assert!(
        cv["capture"]["data_uri"]
            .as_str()
            .unwrap()
            .starts_with("data:image/jpeg;base64,")
    );

    let chr_q = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("cap-chrome".into()),
                engine: EngineKind::Chrome,
                ..Default::default()
            },
            command: IpcCommand::Query {
                include: vec!["map".into(), "shot".into()],
            },
        })
        .await;
    let IpcResponse::Json { value: cqv } = chr_q else {
        panic!("expected chrome query with shot");
    };
    assert_eq!(cqv["shot"]["engine"], "chrome");

    let chr_find = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("cap-chrome".into()),
                engine: EngineKind::Chrome,
                ..Default::default()
            },
            command: IpcCommand::Find(FindQuery {
                query: "start animation".into(),
                role: Some("button".into()),
                region: None,
                limit: 3, ..FindQuery::default() }),
        })
        .await;
    let IpcResponse::Json { value: cfv } = chr_find else {
        panic!("expected chrome find");
    };
    let chr_btn = cfv["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    let chr_strip = sandbox.file("chrome-anim.jpg");
    let chr_act = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("cap-chrome".into()),
                engine: EngineKind::Chrome,
                capture: Some(InlineCaptureOptions {
                    filmstrip: true,
                    start: FilmstripStart::Before,
                    duration_ms: Some(250),
                    interval_ms: Some(120),
                    out: Some(chr_strip.display().to_string()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            command: IpcCommand::Act {
                target: chr_btn,
                action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None },
                adaptive_key: None,
            },
        })
        .await;
    let IpcResponse::Json { value: cav } = chr_act else {
        panic!("expected chrome act filmstrip, got: {chr_act:?}");
    };
    assert_eq!(cav["capture"]["engine"], "chrome");
    assert_eq!(cav["capture"]["filmstrip"], true);
    assert!(cav["capture"]["frame_count"].as_u64().unwrap() >= 3);
    assert!(std::fs::read(&chr_strip).unwrap().starts_with(&[0xFF, 0xD8, 0xFF]));

    state.shutdown().await;
}
