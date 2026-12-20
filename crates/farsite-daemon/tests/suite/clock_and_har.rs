
use crate::common::{SessionGuard, eval_text, shared_daemon};
use farsite_proto::{
    CassetteOp, ClockOp, IpcCommand, IpcRequest, IpcResponse, NetOp, RequestOptions,
};
use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};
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

async fn open_clock_page() -> (SessionGuard, RequestOptions) {
    let base = start_clock_har_server().await;
    let mut daemon = shared_daemon("phase10_clock_chrome").await;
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

    (daemon, opts)
}

async fn freeze_clock(daemon: &mut SessionGuard, opts: &RequestOptions) -> serde_json::Value {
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
    value
}

async fn schedule_timers(daemon: &mut SessionGuard, opts: &RequestOptions) {
    // Schedule two timers at +5000ms and +12000ms.
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "window.scheduleDemo()".into(),
            },
            options: opts.clone(),
        })
        .await;
}

async fn next_timer(daemon: &mut SessionGuard, opts: &RequestOptions) -> serde_json::Value {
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
    value
}

#[tokio::test]
async fn chrome_virtual_clock_freeze_pending() {
    let (mut daemon, opts) = open_clock_page().await;
    let value = freeze_clock(&mut daemon, &opts).await;
    assert_eq!(value["frozen"], true);
    assert_eq!(value["now_ms"], 1_767_225_600_000_i64);

    schedule_timers(&mut daemon, &opts).await;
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
}

#[tokio::test]
async fn chrome_virtual_clock_next_timer() {
    let (mut daemon, opts) = open_clock_page().await;
    freeze_clock(&mut daemon, &opts).await;
    schedule_timers(&mut daemon, &opts).await;
    let value = next_timer(&mut daemon, &opts).await;
    assert_eq!(value["jumped_ms"], 5000);
    assert_eq!(value["fired"], 1);
    assert_eq!(value["pending_timers"], 1);
    let IpcResponse::Text { content } = daemon.handle_request(IpcRequest {
        command: IpcCommand::Eval { expression: "JSON.stringify(window.__ticks)".into() },
        options: opts.clone(),
    }).await else { panic!("expected clock eval after next"); };
    assert_eq!(content, r#"["t1:1767225605000"]"#);
}

#[tokio::test]
async fn chrome_virtual_clock_fast_forward_and_resume() {
    let (mut daemon, opts) = open_clock_page().await;
    freeze_clock(&mut daemon, &opts).await;
    schedule_timers(&mut daemon, &opts).await;
    next_timer(&mut daemon, &opts).await;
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

async fn record_scrubbed_har(sb: &TestSandbox) -> (SessionGuard, String, std::path::PathBuf, serde_json::Value) {
    let base = start_clock_har_server().await;
    let mut daemon = shared_daemon("phase10_har_chrome").await;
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
    (daemon, base, har_path, value)
}

#[tokio::test]
async fn chrome_har_export_scrubs_pii() {
    let sb = TestSandbox::new("phase10_har_chrome");
    let (_daemon, _base, har_path, value) = record_scrubbed_har(&sb).await;
    assert_eq!(value["scrub_pii"], true);
    let har_raw = std::fs::read_to_string(&har_path).unwrap();
    assert!(!har_raw.contains("super-secret-token"));
    assert!(!har_raw.contains("secret-cookie"));
    assert!(!har_raw.contains("alice@example.com"));
    assert!(!har_raw.contains("eyJhbGci"));
}

#[tokio::test]
async fn chrome_har_replay_ignores_volatile_params() {
    let sb = TestSandbox::new("phase10_har_chrome");
    let (mut daemon, base, har_path, _) = record_scrubbed_har(&sb).await;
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

#[tokio::test]
async fn chrome_cassette_records_scrubs_and_replays_graphql_offline() {
    let sb = TestSandbox::new("graphql-cassette");
    let base = start_route_server(|path, raw| if path == "/" { RouteResponse::html("200 OK", r#"<script>window.runQueries=async()=>Promise.all(['GetUser','GetTeam'].map(name=>fetch('/graphql',{method:'POST',headers:{'Content-Type':'application/json','Authorization':'Bearer cassette-secret'},body:JSON.stringify({query:'query '+name+' { value }',variables:{b:2,a:1}})}).then(r=>r.json())))</script>"#) } else if path == "/graphql" { RouteResponse::json("200 OK", if raw.contains("GetUser") { r#"{"data":{"value":"user"}}"# } else { r#"{"data":{"value":"team"}}"# }).with_header("Set-Cookie", "session=cassette-secret").with_header("X-Api-Key", "cassette-secret") } else { RouteResponse::text("404 Not Found", "missing") }).await;
    let mut daemon = shared_daemon("graphql-cassette").await;
    let opts = RequestOptions { session: Some("graphql".into()), ..Default::default() };
    let _ = daemon.handle_request(IpcRequest { command: IpcCommand::Open { url: base, headed: false }, options: opts.clone() }).await;
    let path = sb.file("cassette.json");
    let IpcResponse::Json { .. } = daemon.handle_request(IpcRequest { command: IpcCommand::Cassette { op: CassetteOp::Record { path: path.display().to_string() } }, options: opts.clone() }).await else { panic!("record start"); };
    assert!(eval_text(&mut daemon, &opts, "window.runQueries()").await.contains("user"));
    let IpcResponse::Json { value: stopped } = daemon.handle_request(IpcRequest { command: IpcCommand::Cassette { op: CassetteOp::Stop }, options: opts.clone() }).await else { panic!("record stop"); };
    assert_eq!((stopped["entries"].as_u64(), stopped["graphql_entries"].as_u64()), (Some(2), Some(2)));
    let stored = std::fs::read_to_string(&path).unwrap();
    assert!(!stored.contains("cassette-secret"));
    #[cfg(unix)] { use std::os::unix::fs::PermissionsExt; assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600); }
    let IpcResponse::Json { value: replay } = daemon.handle_request(IpcRequest { command: IpcCommand::Cassette { op: CassetteOp::Replay { path: path.display().to_string(), strict: true } }, options: opts.clone() }).await else { panic!("replay"); };
    assert_eq!((replay["replaying"].as_bool(), replay["strict"].as_bool(), replay["rules"].as_u64()), (Some(true), Some(true), Some(2)));
    assert!(eval_text(&mut daemon, &opts, "window.runQueries()").await.contains("team"));
}
