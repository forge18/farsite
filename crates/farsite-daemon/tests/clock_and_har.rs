mod common;

use common::isolated_daemon;
#[cfg(feature = "live-chrome")]
use farsite_proto::EngineKind;
use farsite_proto::{
    ClockOp, IpcCommand, IpcRequest, IpcResponse, NetOp, RequestOptions,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_clock_har_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ctype, body) = if path.starts_with("/api/profile") {
                    (
                        "application/json",
                        r#"{"user":"alice@example.com","tier":"pro","token":"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3OCJ9.abcdefghijkl"}"#,
                    )
                } else {
                    ("text/html; charset=utf-8", CLOCK_HTML)
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nSet-Cookie: sid=secret-cookie\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

const CLOCK_HTML: &str = r#"<!doctype html>
<html>
<head><title>Clock & HAR Lab</title></head>
<body>
  <main>
    <div id="ticks">0</div>
    <button id="schedule">Schedule Timers</button>
  </main>
  <script>
    window.__ticks = [];
    window.scheduleDemo = function () {
      setTimeout(() => { window.__ticks.push('t1:' + Date.now()); }, 5000);
      setTimeout(() => { window.__ticks.push('t2:' + Date.now()); }, 12000);
    };
  </script>
</body>
</html>"#;

#[tokio::test]
async fn chrome_virtual_clock_freeze_pending_next_fast_forward_and_resume() {
    let sb = TestSandbox::new("phase10_clock_chrome");
    let base = start_clock_har_server().await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Open {
                url: base,
                headed: false,
            },
            options: opts.clone(),
        })
        .await;

    // Freeze at exact epoch 1_767_225_600_000 (2026-01-01T00:00:00Z).
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Clock {
                op: ClockOp::Freeze {
                    timestamp_ms: Some(1_767_225_600_000),
                },
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Json from clock freeze");
    };
    assert_eq!(value["frozen"], true);
    assert_eq!(value["now_ms"], 1_767_225_600_000_i64);

    // Schedule two timers at +5000ms and +12000ms.
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "window.scheduleDemo()".into(),
            },
            options: opts.clone(),
        })
        .await;

    // Inspect pending timers without guessing durations.
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Clock {
                op: ClockOp::Pending,
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Json from clock pending");
    };
    assert_eq!(value["timers"].as_array().unwrap().len(), 2);
    assert_eq!(value["timers"][0]["due_in_ms"], 5000);

    // Jump cleanly to next timer (+5000ms).
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Clock { op: ClockOp::Next },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Json from clock next");
    };
    assert_eq!(value["jumped_ms"], 5000);
    assert_eq!(value["fired"], 1);
    assert_eq!(value["pending_timers"], 1);

    // Fast-forward +10000ms fires the remaining +7000ms timer cleanly.
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Clock {
                op: ClockOp::FastForward { ms: 10_000 },
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Json from clock fast-forward");
    };
    assert_eq!(value["fired"], 1);
    assert_eq!(value["pending_timers"], 0);

    let IpcResponse::Text { content } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "JSON.stringify(window.__ticks)".into(),
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Eval text");
    };
    assert_eq!(
        content,
        r#"["t1:1767225605000","t2:1767225612000"]"#
    );

    // Resume restores real clock cleanly.
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Clock {
                op: ClockOp::Resume,
            },
            options: opts,
        })
        .await
    else {
        panic!("expected Json from clock resume");
    };
    assert_eq!(value["frozen"], false);
}

#[tokio::test]
async fn chrome_har_export_scrubs_pii_and_replays_ignoring_volatile_params() {
    let sb = TestSandbox::new("phase10_har_chrome");
    let base = start_clock_har_server().await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions {
        session: Some("rec".into()),
        ..RequestOptions::default()
    };

    // Hit /api/profile with volatile query params and a Bearer auth header.
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Req {
                method: "GET".into(),
                url: format!("{base}/api/profile?ts=111&utm_source=ads&id=7"),
                headers: vec![("Authorization".into(), "Bearer super-secret-token".into())],
                data: None,
                assertions: Vec::new(),
            },
            options: opts.clone(),
        })
        .await;

    // Export HAR with --scrub-pii -> secrets, cookies, email, and JWT must all be scrubbed.
    let har_path = sb.path().join("scrubbed.har");
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Har {
                path: har_path.to_string_lossy().into_owned(),
                scrub_pii: true,
            },
            options: opts,
        })
        .await
    else {
        panic!("expected Json from Har export");
    };
    assert_eq!(value["scrub_pii"], true);
    let har_raw = std::fs::read_to_string(&har_path).unwrap();
    assert!(!har_raw.contains("super-secret-token"));
    assert!(!har_raw.contains("secret-cookie"));
    assert!(!har_raw.contains("alice@example.com"));
    assert!(!har_raw.contains("eyJhbGci"));

    // Replay into a fresh strict-offline session with different ts/utm_source query params!
    let replay_opts = RequestOptions {
        session: Some("offline-replay".into()),
        ..RequestOptions::default()
    };
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Net {
                op: NetOp::ReplayHar {
                    path: har_path.to_string_lossy().into_owned(),
                    ignore_params: vec!["ts".into(), "utm_*".into()],
                    scrub_pii: true,
                    strict: true,
                },
            },
            options: replay_opts.clone(),
        })
        .await
    else {
        panic!("expected Json from net replay-har");
    };
    assert_eq!(value["rules_loaded"], 1);
    assert_eq!(value["strict_unmatched_abort"], true);

    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Req {
                method: "GET".into(),
                url: format!("{base}/api/profile?ts=999999&utm_source=email&id=7"),
                headers: Vec::new(),
                data: None,
                assertions: Vec::new(),
            },
            options: replay_opts,
        })
        .await
    else {
        panic!("expected mocked response from replayed HAR");
    };
    assert_eq!(value["status"], 200);
    assert_eq!(value["http_version"], "MOCK");
    assert!(value["body"].as_str().unwrap().contains("[REDACTED_EMAIL]"));
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn chrome_virtual_clock_and_har_replay() {
    assert!(
        farsite_cdp::find_chrome_binary().is_some(),
        "live-chrome feature requires Chrome/Chromium"
    );
    let sb = TestSandbox::new("phase10_clock_chrome");
    let base = start_clock_har_server().await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions {
        engine: EngineKind::Chrome,
        session: Some("chrome-p10".into()),
        ..RequestOptions::default()
    };

    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Open {
                url: base,
                headed: false,
            },
            options: opts.clone(),
        })
        .await;

    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Clock {
                op: ClockOp::Freeze {
                    timestamp_ms: Some(1_767_225_600_000),
                },
            },
            options: opts.clone(),
        })
        .await;
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "window.scheduleDemo()".into(),
            },
            options: opts.clone(),
        })
        .await;
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Clock { op: ClockOp::Next },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Chrome clock next");
    };
    assert_eq!(value["jumped_ms"], 5000);
    assert_eq!(value["fired"], 1);

    let IpcResponse::Text { content } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "JSON.stringify(window.__ticks)".into(),
            },
            options: opts,
        })
        .await
    else {
        panic!("expected Chrome eval");
    };
    assert_eq!(content, r#"["t1:1767225605000"]"#);

    daemon.shutdown().await;
}
