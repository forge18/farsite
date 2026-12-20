//! Phase 9 shard 2: tab/popup lifecycle, content-aware downloads, session-isolated virtual clipboard, and live-Chrome parity.


use crate::common::{eval_text, find_first_ref, shared_daemon, req};
use farsite_proto::WaitSpec;
use farsite_proto::{
    ActionOp, ClipboardOp, DiagnosticCode, DownloadOp, HttpPolicy, IpcCommand, IpcResponse,
    RequestOptions, TabOp,
};
use farsite_testkit::{TestSandbox, start_html_server, start_http_server};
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
async fn chrome_hover_reveals_menu_and_waits() {
    let base = start_workbench_server().await;
    let mut daemon = shared_daemon("phase9_tabs").await;
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, opts.clone()))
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
}

#[tokio::test]
async fn chrome_tabs_and_auto_popup_capture() {
    let base = start_workbench_server().await;
    let mut daemon = shared_daemon("phase9_tabs").await;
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
async fn chrome_wait_popup_activates_popup_and_close_returns_to_opener() {
    let _sandbox = TestSandbox::new("wait-popup");
    let base = start_html_server(r#"<title>Opener</title><button id="sso">Sign in</button><button id="approve">Approve</button><script>document.getElementById('sso').onclick=()=>window.open('/oauth','_blank')</script>"#).await;
    let mut daemon = shared_daemon("wait-popup").await;
    let opts = RequestOptions::default();
    let IpcResponse::Map(opened) = daemon.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, opts.clone())).await else { panic!("expected opener map"); };
    let opener = opened.tab_id;
    let IpcResponse::Json { value: bg } = daemon.handle_request(req(IpcCommand::Tab { op: TabOp::New { url: format!("{base}/background") } }, opts.clone())).await else { panic!("expected background tab"); };
    daemon.handle_request(req(IpcCommand::Tab { op: TabOp::Switch { tab: opener } }, opts.clone())).await;
    let sso = find_first_ref(&mut daemon, &opts, "Sign in").await;
    let popup_opts = RequestOptions { wait_popup: true, popup_timeout_ms: Some(2000), ..opts.clone() };
    let IpcResponse::Json { value } = daemon.handle_request(req(IpcCommand::Act { target: sso, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, popup_opts)).await else { panic!("expected popup JSON"); };
    assert_eq!(value["popup_opened"], true);
    let popup = value["popup_tab_id"].as_u64().unwrap();
    let approve = find_first_ref(&mut daemon, &opts, "Approve").await;
    assert!(matches!(daemon.handle_request(req(IpcCommand::Act { target: approve, action: ActionOp::Hover, adaptive_key: None }, opts.clone())).await, IpcResponse::Diff { .. }));
    let IpcResponse::Json { value: closed } = daemon.handle_request(req(IpcCommand::Tab { op: TabOp::Close { tab: Some(popup) } }, opts)).await else { panic!("expected popup close"); };
    assert_eq!(closed["active_tab"], opener);
    assert_eq!(closed["remaining_tabs"], 2);
    assert_ne!(bg["tab_id"].as_u64().unwrap(), opener);
}

#[tokio::test]
async fn chrome_content_aware_download_and_policy_enforcement() {
    let sb = TestSandbox::new("phase9_downloads");
    let base = start_workbench_server().await;
    let mut daemon = shared_daemon("phase9_downloads").await;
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
async fn chrome_download_wait_collects_eval_triggered_download() {
    let sandbox = TestSandbox::new("download-wait");
    let base = start_http_server(|path, _| if path == "/download" {
        ("application/octet-stream", "waited-download".into())
    } else {
        ("text/html; charset=utf-8", r#"<a id="download" href="/download" download="waited.bin">Download</a>"#.into())
    }).await;
    let mut daemon = shared_daemon("download-wait").await;
    let opts = RequestOptions::default();
    let _ = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await;
    let clicked = daemon.handle_request(req(IpcCommand::Eval { expression: "document.querySelector('#download').click()".into() }, opts.clone())).await;
    assert!(matches!(clicked, IpcResponse::Text { .. }));
    let out = sandbox.path().join("nested/waited.bin");
    let IpcResponse::Json { value } = daemon.handle_request(req(IpcCommand::Download {
        op: DownloadOp::Wait { timeout_ms: 2000, out: Some(out.to_string_lossy().into_owned()) },
    }, opts)).await else { panic!("expected download wait record"); };
    assert_eq!(value["filename"], "waited.bin");
    assert_eq!(std::fs::read(&out).unwrap(), b"waited-download");
    assert_eq!(value["saved_path"], farsite_proto::format_display_path(&farsite_proto::normalize_os_path(&out.to_string_lossy())));
    #[cfg(unix)] {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&out).unwrap().permissions().mode() & 0o777, 0o600);
    }
}

#[tokio::test]
async fn chrome_virtual_clipboard_is_session_isolated() {
    let base = start_workbench_server().await;
    let mut daemon = shared_daemon("phase9_clipboard").await;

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
