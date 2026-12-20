//! Phase 12 shard 1: pre-navigation `init-script` injection and auto-redacted `net headers`.


use crate::common::{eval_text, shared_daemon, req};
use farsite_proto::{InitScriptOp, IpcCommand, IpcResponse, NetOp, RequestOptions};
use farsite_testkit::{parse_http_header, start_http_server};

#[tokio::test]
async fn chrome_init_script_runs_before_page_scripts() {
    let mut daemon = shared_daemon("p12-init-script-chrome").await;
    let opts = RequestOptions::default();
    let base = start_http_server(|_, raw| {
        let header = parse_http_header(raw, "x-extra-hdr");
        ("text/html; charset=utf-8", format!(r#"<!doctype html><html><body><div id="out">missing</div><div id="hdr">{header}</div>
        <script>document.getElementById('out').textContent = globalThis.__farsiteEarly || 'none';</script>
        </body></html>"#))
    }).await;
    let _ = daemon.handle_request(req(IpcCommand::Net { op: NetOp::HeadersSet {
        headers: vec![("X-Extra-Hdr".into(), "chrome-hdr-ok".into())],
    } }, opts.clone())).await;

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
    assert_eq!(eval_text(&mut daemon, &opts, "document.getElementById('out').textContent + '|' + document.getElementById('hdr').textContent").await, "before_page|chrome-hdr-ok");

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::InitScript { op: InitScriptOp::Clear }, opts))
        .await
    else {
        panic!("expected Json from InitScript::Clear");
    };
    assert_eq!(value["count"], 0);
}

#[tokio::test]
async fn chrome_extra_headers_sent_and_auto_redacted() {
    let mut daemon = shared_daemon("p12-headers-chrome").await;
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
