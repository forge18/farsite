//! Phase 9 shard 2: tab/popup lifecycle, content-aware downloads, session-isolated virtual clipboard, and live-Chrome parity.

mod common;

use common::{eval_text, find_first_ref, isolated_daemon, req};
#[cfg(feature = "live-chrome")]
use farsite_proto::{EngineKind, WaitSpec};
use farsite_proto::{
    ActionOp, ClipboardOp, DiagnosticCode, DownloadOp, HttpPolicy, IpcCommand, IpcResponse,
    RequestOptions, TabOp,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const WORKBENCH_HTML: &str = r#"<!doctype html>
<html>
<head><title>Phase 9 Workbench</title></head>
<body>
  <main>
    <button id="menu-trigger">Actions Menu</button>
    <div id="menu-host"></div>
    <input id="first-input" type="text" placeholder="First Field" value="" />
    <button id="open-popup">Sign in with SSO</button>
    <a id="csv-link" href="/report.csv" download="quarterly.csv">Download Report</a>
  </main>
  <script>
    document.getElementById('menu-trigger').addEventListener('mouseenter', () => {
      const host = document.getElementById('menu-host');
      if (!host.querySelector('#revealed-item')) {
        const b = document.createElement('button');
        b.id = 'revealed-item';
        b.textContent = 'Export Archive';
        host.appendChild(b);
      }
    });
    document.getElementById('open-popup').addEventListener('click', () => {
      window.open('/popup', '_blank');
    });
  </script>
</body>
</html>"#;

async fn start_workbench_server() -> String {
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
                let raw = String::from_utf8_lossy(&buf[..n]);
                let path = raw
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ctype, extra_hdr, body) = match path {
                    "/report.csv" => (
                        "text/csv",
                        "Content-Disposition: attachment; filename=\"quarterly.csv\"\r\n",
                        "id,region,revenue\n1,North,1200\n2,South,3400\n",
                    ),
                    "/popup" => (
                        "text/html; charset=utf-8",
                        "",
                        "<!doctype html><html><head><title>OAuth Popup</title></head><body><main><h1>Approve Access</h1></main></body></html>",
                    ),
                    "/tab2" => (
                        "text/html; charset=utf-8",
                        "",
                        "<!doctype html><html><head><title>Second Tab</title></head><body><main><h1>Tab Two</h1></main></body></html>",
                    ),
                    _ => ("text/html; charset=utf-8", "", WORKBENCH_HTML),
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\n{extra_hdr}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn chrome_tabs_and_auto_popup_capture() {
    let sb = TestSandbox::new("phase9_tabs");
    let base = start_workbench_server().await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, opts.clone()))
        .await;

    let sso = find_first_ref(&mut daemon, &opts, "Sign in with SSO").await;
    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(IpcCommand::Act { target: sso, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None, }, opts.clone()))
        .await
    else {
        panic!("expected Diff from popup click");
    };
    let popup_id = diff.popup_opened.expect("popup tab automatically captured");

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::Tab { op: TabOp::Switch { tab: popup_id } }, opts.clone()))
        .await
    else {
        panic!("expected Json from tab switch");
    };
    assert_eq!(value["title"], "OAuth Popup");

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::Tab { op: TabOp::New { url: format!("{base}/tab2") } }, opts.clone()))
        .await
    else {
        panic!("expected Json from tab new");
    };
    let tab2 = value["tab_id"].as_u64().unwrap();
    assert_eq!(value["title"], "Second Tab");

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::Tab { op: TabOp::Close { tab: Some(tab2) } }, opts))
        .await
    else {
        panic!("expected Json from tab close");
    };
    assert_eq!(value["remaining_tabs"], 2);
}

#[tokio::test]
async fn chrome_content_aware_download_and_policy_enforcement() {
    let sb = TestSandbox::new("phase9_downloads");
    let base = start_workbench_server().await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone()))
        .await;

    let dl_ref = find_first_ref(&mut daemon, &opts, "Download Report").await;
    let out_file = sb.path().join("downloads/quarterly.csv");
    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::Download {
                op: DownloadOp::Trigger {
                    target: dl_ref,
                    out: Some(out_file.to_string_lossy().into_owned()),
                },
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Json from download trigger");
    };
    assert_eq!(value["filename"], "quarterly.csv");
    assert_eq!(value["preview"]["kind"], "csv");
    assert_eq!(value["preview"]["row_count"], 2);
    assert_eq!(value["sha256"].as_str().unwrap().len(), 64);
    assert!(out_file.exists());

    let blocked_opts = RequestOptions {
        http_policy: HttpPolicy {
            block_origins: vec!["127.0.0.1".into()],
            ..HttpPolicy::default()
        },
        ..opts
    };
    let IpcResponse::Error { diagnostic } = daemon
        .handle_request(req(
            IpcCommand::Download { op: DownloadOp::Trigger { target: dl_ref, out: None } },
            blocked_opts,
        ))
        .await
    else {
        panic!("expected BlockedByGuardrail error");
    };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
}

#[tokio::test]
async fn chrome_virtual_clipboard_is_session_isolated() {
    let sb = TestSandbox::new("phase9_clipboard");
    let base = start_workbench_server().await;
    let mut daemon = isolated_daemon(&sb);

    let opts_a = RequestOptions { session: Some("agent-a".into()), ..RequestOptions::default() };
    let opts_b = RequestOptions { session: Some("agent-b".into()), ..RequestOptions::default() };
    for opts in [&opts_a, &opts_b] {
        let _ = daemon
            .handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, opts.clone()))
            .await;
    }

    let _ = daemon
        .handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Write { text: "secret-a".into() } }, opts_a.clone()))
        .await;
    let _ = daemon
        .handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Write { text: "secret-b".into() } }, opts_b.clone()))
        .await;

    let field = find_first_ref(&mut daemon, &opts_a, "First Field").await;
    let _ = daemon
        .handle_request(req(IpcCommand::Act { target: field, action: ActionOp::Focus, adaptive_key: None, }, opts_a.clone()))
        .await;
    let _ = daemon
        .handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Paste }, opts_a.clone()))
        .await;
    assert_eq!(eval_text(&mut daemon, &opts_a, "document.getElementById('first-input').value").await, "secret-a");

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Read }, opts_b))
        .await
    else {
        panic!("expected Clipboard read json");
    };
    assert_eq!(value["text"], "secret-b");
    assert_eq!(value["isolated"], true);
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn chrome_phase9_inputs_wait_popups_clipboard_and_download() {
    assert!(farsite_cdp::find_chrome_binary().is_some(), "live-chrome requires Chrome installed");
    let sb = TestSandbox::new("phase9_live_chrome");
    let base = start_workbench_server().await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions {
        engine: EngineKind::Chrome,
        session: Some("chrome-p9".into()),
        ..RequestOptions::default()
    };

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone()))
        .await;

    let menu = find_first_ref(&mut daemon, &opts, "Actions Menu").await;
    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(IpcCommand::Act { target: menu, action: ActionOp::Hover, adaptive_key: None, }, opts.clone()))
        .await
    else {
        panic!("expected Chrome Hover diff");
    };
    assert!(diff.added.iter().any(|n| n.name.as_deref() == Some("Export Archive")));

    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::Wait(WaitSpec { text: Some("Export Archive".into()), any: true, timeout_ms: 2000, ..WaitSpec::default() }),
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Chrome Wait json");
    };
    assert_eq!(value["satisfied"], true);

    let _ = daemon
        .handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Write { text: "chrome-iso-val".into() } }, opts.clone()))
        .await;
    let field = find_first_ref(&mut daemon, &opts, "First Field").await;
    let _ = daemon
        .handle_request(req(IpcCommand::Act { target: field, action: ActionOp::Focus, adaptive_key: None, }, opts.clone()))
        .await;
    let _ = daemon
        .handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Paste }, opts.clone()))
        .await;
    assert_eq!(eval_text(&mut daemon, &opts, "document.getElementById('first-input').value").await, "chrome-iso-val");

    let dl = find_first_ref(&mut daemon, &opts, "Download Report").await;
    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::Download { op: DownloadOp::Trigger { target: dl, out: None } }, opts.clone()))
        .await
    else {
        panic!("expected Chrome Download json");
    };
    assert_eq!(value["preview"]["kind"], "csv");
    assert_eq!(value["preview"]["row_count"], 2);

    let sso = find_first_ref(&mut daemon, &opts, "Sign in with SSO").await;
    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(IpcCommand::Act { target: sso, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None, }, opts))
        .await
    else {
        panic!("expected Chrome popup click diff");
    };
    assert!(diff.popup_opened.is_some());
    daemon.shutdown().await;
}
