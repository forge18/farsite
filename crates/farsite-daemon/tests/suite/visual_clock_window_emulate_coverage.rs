use crate::common::{eval_text, shared_daemon};
use farsite_proto::{
    ClockOp, EmulateConfig, IpcCommand, IpcResponse, PdfOptions, RequestOptions, ShotFormat,
    ShotOptions, WindowOp,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn page() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut s, _)) = listener.accept().await {
            let mut b = [0; 2048];
            let _ = s.read(&mut b).await;
            let h = "<!doctype html><body style='background:#fff'><h1>capture</h1>";
            let r = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{h}",
                h.len()
            );
            let _ = s.write_all(r.as_bytes()).await;
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn clock_window_and_emulation_report_real_browser_state() {
    let mut d = shared_daemon("visual_window").await;
    let o = RequestOptions::default();
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await, IpcResponse::Map(_)));
    for op in [ClockOp::Freeze { timestamp_ms: Some(1_700_000_000_000) }] {
        let _ = d.handle_request(crate::common::req(IpcCommand::Clock { op }, o.clone())).await;
    }
    assert_eq!(eval_text(&mut d, &o, "String(Date.now())").await, "1700000000000");
    for op in [ClockOp::Set { timestamp_ms: 1_710_000_000_000 }] {
        let _ = d.handle_request(crate::common::req(IpcCommand::Clock { op }, o.clone())).await;
    }
    assert_eq!(eval_text(&mut d, &o, "String(Date.now())").await, "1710000000000");
    for op in [ClockOp::Next, ClockOp::Step { frames: 2, fps: 60 }] {
        let _ = d.handle_request(crate::common::req(IpcCommand::Clock { op }, o.clone())).await;
    }
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Window { op: WindowOp::Get }, o.clone())).await, IpcResponse::Json { .. }));
    for op in [
        WindowOp::Minimize,
        WindowOp::Fullscreen,
        WindowOp::Restore,
        WindowOp::SetRect { x: Some(5), y: Some(7), width: Some(640), height: Some(480) },
        WindowOp::Maximize,
    ] {
        let _ = d.handle_request(crate::common::req(IpcCommand::Window { op }, o.clone())).await;
    }
    let cfg = EmulateConfig {
        is_mobile: Some(true), has_touch: Some(true), landscape: Some(true),
        user_agent: Some("CoverageAgent/1".into()), locale: Some("fr-FR".into()),
        timezone: Some("Europe/Paris".into()), geolocation: Some((48.8, 2.3)),
        offline: Some(true), reduced_motion: Some(true), throttle: Some("fast3g".into()),
        ..Default::default()
    };
    let _ = d.handle_request(crate::common::req(IpcCommand::Emulate(cfg), o.clone())).await;
    assert!(eval_text(&mut d, &o, "navigator.userAgent").await.contains("CoverageAgent/1"));
    assert!(eval_text(&mut d, &o, "Intl.DateTimeFormat().resolvedOptions().timeZone").await.contains("Paris"));
    assert_eq!(eval_text(&mut d, &o, "String(matchMedia('(prefers-reduced-motion: reduce)').matches)").await, "true");
}

#[tokio::test]
async fn screenshot_formats_and_pdf_have_valid_signatures() {
    let sandbox = TestSandbox::new("visual_capture");
    let mut d = shared_daemon("visual_capture").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await;
    let png = sandbox.path().join("a.png");
    let _ = d.handle_request(crate::common::req(IpcCommand::Shot(ShotOptions { out: Some(png.display().to_string()), ..Default::default() }), o.clone())).await;
    assert_eq!(&std::fs::read(&png).unwrap()[..8], b"\x89PNG\r\n\x1a\n");
    let jpg = sandbox.path().join("a.jpg");
    let _ = d.handle_request(crate::common::req(IpcCommand::Shot(ShotOptions {
        out: Some(jpg.display().to_string()), format: ShotFormat::Jpeg, quality: 60,
        clip: Some((0, 0, 100, 80)), disable_animations: true, omit_background: true, ..Default::default()
    }), o.clone())).await;
    assert_eq!(&std::fs::read(&jpg).unwrap()[..2], b"\xff\xd8");
    let webp = sandbox.path().join("a.webp");
    let _ = d.handle_request(crate::common::req(IpcCommand::Shot(ShotOptions { out: Some(webp.display().to_string()), format: ShotFormat::Webp, ..Default::default() }), o.clone())).await;
    assert_eq!(&std::fs::read(&webp).unwrap()[8..12], b"WEBP");
    let pdf = sandbox.path().join("a.pdf");
    let mut p = PdfOptions::from_path(pdf.display().to_string());
    p.print_background = false; p.header_template = Some("header".into()); p.footer_template = Some("footer".into());
    p.page_ranges = Some("1".into()); p.scale = Some(0.8); p.landscape = true;
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Pdf(p), o)).await, IpcResponse::Json { .. }));
    assert!(std::fs::read(pdf).unwrap().starts_with(b"%PDF-"));
}

#[tokio::test]
async fn clock_next_without_timers_and_resume_lifecycle() {
    let mut d = shared_daemon("clock_lifecycle").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await;
    for op in [ClockOp::Freeze { timestamp_ms: Some(1_700_000_000_000) }, ClockOp::Set { timestamp_ms: 1_710_000_000_000 }] { let _ = d.handle_request(crate::common::req(IpcCommand::Clock { op }, o.clone())).await; }
    let _ = d.handle_request(crate::common::req(IpcCommand::Eval { expression: "setTimeout(()=>window.fired=true,10)".into() }, o.clone())).await;
    for op in [ClockOp::Next, ClockOp::Next, ClockOp::Step { frames: 2, fps: 60 }, ClockOp::Resume] { let _ = d.handle_request(crate::common::req(IpcCommand::Clock { op }, o.clone())).await; }
}

#[tokio::test]
async fn eval_runtime_and_syntax_errors_return_diagnostics() {
    let mut d = shared_daemon("eval_errors").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await;
    for (expr, message) in [("function (", "SyntaxError"), ("throw new Error('boom')", "boom")] {
        let response = d.handle_request(crate::common::req(IpcCommand::Eval { expression: expr.into() }, o.clone())).await;
        assert!(matches!(response, IpcResponse::Error { .. }) && format!("{response:?}").contains(message), "{response:?}");
    }
}
