//! Phase 12 shard 1: pre-navigation `init-script` injection and auto-redacted `net headers`.

mod common;

use common::{eval_text, isolated_daemon, req};
#[cfg(feature = "live-chrome")]
use farsite_proto::EngineKind;
use farsite_proto::{InitScriptOp, IpcCommand, IpcResponse, NetOp, RequestOptions};
use farsite_testkit::{TestSandbox, parse_http_header, start_html_server, start_http_server};

#[tokio::test]
async fn native_init_script_runs_before_page_scripts() {
    let sandbox = TestSandbox::new("p12-init-script-native");
    let mut daemon = isolated_daemon(&sandbox);
    let opts = RequestOptions::default();
    let base = start_html_server(
        r#"<!doctype html><html><body><div id="out">missing</div>
        <script>document.getElementById('out').textContent = globalThis.__farsiteEarly || 'none';</script>
        </body></html>"#,
    )
    .await;

    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::InitScript {
                op: InitScriptOp::Add { script: "globalThis.__farsiteEarly = 'before_page';".into() },
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Json from InitScript::Add");
    };
    assert_eq!(value["count"], 1);

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::InitScript { op: InitScriptOp::List }, opts.clone()))
        .await
    else {
        panic!("expected Json from InitScript::List");
    };
    assert_eq!(value["count"], 1);

    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone()))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));
    assert_eq!(eval_text(&mut daemon, &opts, "document.getElementById('out').textContent").await, "before_page");

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::InitScript { op: InitScriptOp::Clear }, opts))
        .await
    else {
        panic!("expected Json from InitScript::Clear");
    };
    assert_eq!(value["count"], 0);
}

#[tokio::test]
async fn native_extra_headers_sent_and_auto_redacted() {
    let sandbox = TestSandbox::new("p12-headers-native");
    let mut daemon = isolated_daemon(&sandbox);
    let opts = RequestOptions::default();

    let base = start_http_server(|_, raw| {
        let auth = parse_http_header(raw, "authorization");
        let trace = parse_http_header(raw, "x-agent-run");
        ("text/html; charset=utf-8", format!("<html><body><p id='echo'>{auth}|{trace}</p></body></html>"))
    })
    .await;

    let _ = daemon
        .handle_request(req(
            IpcCommand::Net {
                op: NetOp::HeadersSet {
                    headers: vec![
                        ("Authorization".into(), "Bearer super-secret-xyz".into()),
                        ("X-Agent-Run".into(), "run-42".into()),
                    ],
                },
            },
            opts.clone(),
        ))
        .await;

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::Net { op: NetOp::HeadersList }, opts.clone()))
        .await
    else {
        panic!("expected Json from HeadersList");
    };
    let text = value.to_string();
    assert!(!text.contains("super-secret-xyz"), "secret leaked: {text}");
    assert!(text.contains("run-42"));

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone()))
        .await;
    assert_eq!(
        eval_text(&mut daemon, &opts, "document.getElementById('echo').textContent").await,
        "Bearer super-secret-xyz|run-42"
    );

    let _ = daemon
        .handle_request(req(IpcCommand::Net { op: NetOp::HeadersClear }, opts.clone()))
        .await;
    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone()))
        .await;
    assert_eq!(eval_text(&mut daemon, &opts, "document.getElementById('echo').textContent").await, "none|none");
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn live_chrome_init_script_and_extra_headers() {
    assert!(farsite_cdp::find_chrome_binary().is_some(), "live-chrome requires Chrome installed");
    let sandbox = TestSandbox::new("p12-live-init-headers");
    let mut daemon = isolated_daemon(&sandbox);
    let base = start_http_server(|_, raw| {
        let hdr = parse_http_header(raw, "x-extra-hdr");
        (
            "text/html; charset=utf-8",
            format!(
                r#"<!doctype html><html><body>
                <div id="early">missing</div><div id="hdr">{hdr}</div>
                <script>document.getElementById('early').textContent = window.__chromeEarly || 'none';</script>
                </body></html>"#
            ),
        )
    })
    .await;

    let chrome_opts = RequestOptions { engine: EngineKind::Chrome, ..RequestOptions::default() };
    let _ = daemon
        .handle_request(req(
            IpcCommand::InitScript {
                op: InitScriptOp::Add { script: "window.__chromeEarly = 'cdp_init_ok';".into() },
            },
            chrome_opts.clone(),
        ))
        .await;
    let _ = daemon
        .handle_request(req(
            IpcCommand::Net {
                op: NetOp::HeadersSet {
                    headers: vec![
                        ("Authorization".into(), "Bearer cdp-secret-999".into()),
                        ("X-Extra-Hdr".into(), "chrome-hdr-ok".into()),
                    ],
                },
            },
            chrome_opts.clone(),
        ))
        .await;

    let listed = daemon
        .handle_request(req(IpcCommand::Net { op: NetOp::HeadersList }, chrome_opts.clone()))
        .await;
    assert!(!format!("{listed:?}").contains("cdp-secret-999"));

    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, chrome_opts))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)), "open failed: {open:?}");

    let got = eval_text(
        &mut daemon,
        &RequestOptions::default(),
        "document.getElementById('early').textContent + '|' + document.getElementById('hdr').textContent",
    )
    .await;
    assert_eq!(got, "cdp_init_ok|chrome-hdr-ok");
    daemon.shutdown().await;
}
