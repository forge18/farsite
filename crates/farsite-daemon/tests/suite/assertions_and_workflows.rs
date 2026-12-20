//! Focused competitor-parity integration tests:
//! - Network routes, `wait --request/--response/--status`, and `net inspect`
//! - Storage single-key delete + media/CPU emulation
//! - Semantic locators (`--testid`, `--title`), `get`, `is`, and `assert [--not]`
//! - Mouse, scroll, style/script injection, masked shot, PDF, coverage, and session close-all


use crate::common::{eval_text, shared_daemon, standalone_daemon, req};
use farsite_proto::{
    A11yOptions, AssertOp, CoverageOp, EmulateConfig, FindQuery, FrameOp, GetProp, IpcCommand,
    IpcResponse,
    IsState, MouseOp, NetOp, PdfOptions, RequestOptions, ShotOptions, SnapshotRef, StorageOp,
    StorageScope, WaitSpec,
};
use farsite_testkit::{TestSandbox, start_http_server};

async fn spawn_checkout_server() -> String {
    start_http_server(|path, _| match path {
        "/api/items" => ("application/json", r#"{"items":["a","b"]}"#.to_string()),
        _ => (
            "text/html; charset=utf-8",
            r#"<!doctype html><html><head><title>Checkout Portal</title></head><body>
            <main>
              <h1>Order Form</h1>
              <label for="email">Email Address</label>
              <input id="email" type="text" placeholder="you@corp.test" data-testid="email-box" value="init@test" />
              <input id="agree" type="checkbox" checked />
              <img src="logo.png" alt="Brand Emblem" title="Home Logo" />
              <button id="go" style="color: red" title="Submit Order">Pay Now</button>
            </main>
            <script>fetch('/api/items');</script>
            </body></html>"#
                .to_string(),
        ),
    })
    .await
}

#[tokio::test]
async fn network_route_list_and_unroute() {
    let mut daemon = shared_daemon("parity-net").await;
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(req(
            IpcCommand::Net {
                op: NetOp::Mock {
                    url_pattern: "*/api/mocked".into(),
                    status: 201,
                    body: r#"{"ok":1}"#.into(),
                },
            },
            opts.clone(),
        ))
        .await;
    let IpcResponse::Json { value: rl } = daemon
        .handle_request(req(IpcCommand::Net { op: NetOp::RouteList }, opts.clone()))
        .await
    else {
        panic!("expected RouteList Json");
    };
    assert_eq!(rl["count"], 1);
    let IpcResponse::Json { value: un } = daemon
        .handle_request(req(
            IpcCommand::Net { op: NetOp::Unroute { url_pattern: Some("*/api/mocked".into()) } },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Unroute Json");
    };
    assert_eq!((&un["removed"], &un["remaining"]), (&serde_json::json!(1), &serde_json::json!(0)));
}

#[tokio::test]
async fn network_wait_and_inspect_parity() {
    let mut daemon = shared_daemon("parity-net").await;
    let opts = RequestOptions::default();
    let base = spawn_checkout_server().await;

    assert!(matches!(
        daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone())).await,
        IpcResponse::Map(_)
    ));
    let _ = daemon.handle_request(req(IpcCommand::Eval { expression: "setTimeout(() => fetch('/api/items'), 80); 'ok'".into() }, opts.clone())).await;
    let IpcResponse::Json { value: waited } = daemon
        .handle_request(req(
            IpcCommand::Wait(WaitSpec {
                request_url: Some("*/api/items".into()),
                response_url: Some("*/api/items".into()),
                response_status: Some(200),
                timeout_ms: 2000,
                ..WaitSpec::default()
            }),
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Wait Json");
    };
    assert_eq!(waited["satisfied"], true);
    let IpcResponse::Json { value: insp } = daemon
        .handle_request(req(IpcCommand::Net { op: NetOp::Inspect { request_id: 1 } }, opts))
        .await
    else {
        panic!("expected Net Inspect Json");
    };
    assert_eq!(insp["status"], 200);
}

#[tokio::test]
async fn storage_delete_and_emulate_media_throttle_parity() {
    let mut daemon = shared_daemon("parity-storage-emu").await;
    let opts = RequestOptions::default();
    let base = spawn_checkout_server().await;
    let _ = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone())).await;

    let _ = daemon.handle_request(req(IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Set { key: "k1".into(), value: "v1".into() } }, opts.clone())).await;
    let _ = daemon.handle_request(req(IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Delete { key: "k1".into() } }, opts.clone())).await;
    let IpcResponse::Json { value: after_del } = daemon
        .handle_request(req(IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Get { key: "k1".into() } }, opts.clone()))
        .await
    else {
        panic!("expected Storage Get");
    };
    assert!(after_del["value"].is_null());

    let IpcResponse::Json { value: emulated } = daemon
        .handle_request(req(
            IpcCommand::Emulate(EmulateConfig {
                media: Some("print".into()),
                cpu_throttle: Some(4.0),
                clear_permissions: true,
                ..EmulateConfig::default()
            }),
            opts.clone(),
        ))
        .await else { panic!("expected emulation success"); };
    assert_eq!(eval_text(&mut daemon, &opts, "window.matchMedia('print').matches").await, "true");
    assert_eq!(emulated["emulated"], true);
}

#[tokio::test]
async fn semantic_locators_get_is_and_assertions_parity() {
    let mut daemon = shared_daemon("parity-locators-assert").await;
    let opts = RequestOptions::default();
    let base = spawn_checkout_server().await;
    let _ = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone())).await;

    let IpcResponse::Json { value: by_tid } = daemon
        .handle_request(req(IpcCommand::Find(FindQuery { testid: Some("email-box".into()), ..FindQuery::default() }), opts.clone()))
        .await
    else { panic!("expected Find by testid"); };
    let email_ref: SnapshotRef = by_tid["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    let IpcResponse::Json { value: by_title } = daemon
        .handle_request(req(IpcCommand::Find(FindQuery { title: Some("Submit Order".into()), ..FindQuery::default() }), opts.clone()))
        .await
    else { panic!("expected Find by title"); };
    let btn_ref: SnapshotRef = by_title["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    let IpcResponse::Json { value: g_val } = daemon
        .handle_request(req(IpcCommand::Get { prop: GetProp::Value, target: Some(email_ref) }, opts.clone()))
        .await
    else { panic!("expected Get Value"); };
    assert_eq!(g_val["value"], "init@test");

    let IpcResponse::Json { value: is_vis } = daemon
        .handle_request(req(IpcCommand::Is { state: IsState::Visible, target: btn_ref }, opts.clone()))
        .await
    else { panic!("expected Is Visible"); };
    assert_eq!(is_vis["value"], true);

    for op in [
        AssertOp::Title { pattern: "*Checkout*".into() },
        AssertOp::Value { target: email_ref, expected: "init@test".into() },
        AssertOp::Attr { target: email_ref, name: "data-testid".into(), expected: Some("email-box".into()) },
        AssertOp::Css { target: btn_ref, property: "color".into(), expected: "rgb(255, 0, 0)".into() },
        AssertOp::Enabled { target: btn_ref },
        AssertOp::Not { inner: Box::new(AssertOp::Title { pattern: "*404*".into() }) },
    ] {
        let IpcResponse::Json { value: res } = daemon.handle_request(req(IpcCommand::Assert { op, timeout_ms: None }, opts.clone())).await else {
            panic!("expected Assert Json");
        };
        assert_eq!(res["passed"], true, "assertion failed: {res}");
    }
}

#[tokio::test]
async fn mouse_scroll_inject_shot_pdf_and_coverage() {
    let sb = TestSandbox::new("parity-media-lifecycle");
    let mut daemon = shared_daemon("parity-media").await;
    let opts = RequestOptions::default();
    let base = spawn_checkout_server().await;
    let _ = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone())).await;

    let IpcResponse::Json { value: by_title } = daemon
        .handle_request(req(IpcCommand::Find(FindQuery { title: Some("Submit Order".into()), ..FindQuery::default() }), opts.clone()))
        .await
    else { panic!("expected Find by title"); };
    let btn_ref: SnapshotRef = by_title["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    for cmd in [
        IpcCommand::Mouse { op: MouseOp::Move { x: 10.0, y: 12.0 } },
        IpcCommand::ScrollPage { dx: 0, dy: 200, target: None },
        IpcCommand::ScrollIntoView { target: btn_ref },
        IpcCommand::Frame { op: FrameOp::Current },
        IpcCommand::Highlight { target: btn_ref },
        IpcCommand::AddStyleTag { content: Some("body{background:#fff}".into()), path: None },
        IpcCommand::AddScriptTag { content: Some("globalThis.__injected=7;".into()), path: None },
    ] {
        assert!(matches!(daemon.handle_request(req(cmd, opts.clone())).await, IpcResponse::Json { .. }));
    }
    assert_eq!(eval_text(&mut daemon, &opts, "globalThis.__injected").await, "7");

    let IpcResponse::Json { value: shot } = daemon
        .handle_request(req(IpcCommand::Shot(ShotOptions { mask: vec![btn_ref], disable_animations: true, ..ShotOptions::default() }), opts.clone()))
        .await
    else { panic!("expected Shot Json"); };
    assert!(shot["bytes"].as_u64().unwrap_or(0) > 100);

    let pdf_path = sb.file("a4-land.pdf");
    let mut pdf_opts = PdfOptions::from_path(pdf_path.display().to_string());
    pdf_opts.format = Some("A4".into());
    pdf_opts.landscape = true;
    pdf_opts.margin = Some("12mm".into());
    assert!(matches!(daemon.handle_request(req(IpcCommand::Pdf(pdf_opts), opts.clone())).await, IpcResponse::Json { .. }));
    assert!(std::fs::read(&pdf_path).expect("pdf").starts_with(b"%PDF-1.4"));

    let _ = daemon.handle_request(req(IpcCommand::Coverage { op: CoverageOp::Start { js: true, css: true } }, opts.clone())).await;
    let IpcResponse::Json { value: cov } = daemon.handle_request(req(IpcCommand::Coverage { op: CoverageOp::Stop }, opts.clone())).await else {
        panic!("expected Coverage Stop");
    };
    assert_eq!(cov["engine"], "chrome");

    assert!(matches!(daemon.handle_request(req(IpcCommand::SetContent { html: "<!doctype html><html><body><h1>Replaced</h1></body></html>".into() }, opts.clone())).await, IpcResponse::Map(_)));
}

#[tokio::test]
async fn session_list_and_close_all_report_daemon_lifecycle() {
    let sandbox = TestSandbox::new("parity-session-lifecycle");
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions::default();
    let base = spawn_checkout_server().await;
    assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await, IpcResponse::Map(_)));
    let IpcResponse::Json { value: sl } = daemon.handle_request(req(IpcCommand::SessionList { owner: None }, opts.clone())).await else { panic!("expected SessionList"); };
    assert_eq!(sl["count"], 1);
    let IpcResponse::Json { value: ca } = daemon.handle_request(req(IpcCommand::SessionCloseAll, opts)).await else { panic!("expected SessionCloseAll"); };
    assert_eq!((&ca["closed"], &ca["active_sessions"]), (&serde_json::json!(1), &serde_json::json!(0)));
    daemon.shutdown().await;
}


#[tokio::test]
async fn set_content_creates_a_real_chrome_tab_in_a_fresh_session() {
    let mut daemon = shared_daemon("fresh-content").await;
    let opts = RequestOptions::default();
    let response = daemon.handle_request(req(IpcCommand::SetContent {
        html: "<html><head><title>Fresh</title></head><body><main><button>Ready</button></main></body></html>".into(),
    }, opts.clone())).await;
    let IpcResponse::Map(map) = response else { panic!("set content: {response:?}"); };
    assert_eq!(map.title, "Fresh");
    let IpcResponse::Json { value } = daemon.handle_request(req(IpcCommand::Perf, opts)).await
        else { panic!("expected real tab perf"); };
    assert_eq!(value["engine"], "chrome");
}

#[tokio::test]
async fn keyboard_a11y_reports_tab_order_unreachable_controls_and_dialogs() {
    let mut daemon = shared_daemon("keyboard-a11y").await;
    let opts = RequestOptions::default();
    let html = r#"<html><head><title>Keyboard checks</title></head><body><main><div tabindex="5">Skip</div><div role="button">Press</div><dialog open></dialog></main></body></html>"#;
    let _ = daemon
        .handle_request(req(
            IpcCommand::SetContent { html: html.into() },
            opts.clone(),
        ))
        .await;
    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::A11y(A11yOptions {
                check_keyboard: true,
                ..A11yOptions::default()
            }),
            opts,
        ))
        .await
    else {
        panic!("expected keyboard a11y Json");
    };
    let rules: Vec<_> = value["violations"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|item| item["rule"].as_str())
        .collect();
    for expected in ["tabindex-positive", "keyboard-unreachable", "dialog-focus-trap"] {
        assert!(rules.contains(&expected), "missing {expected} in {rules:?}");
    }
    assert_eq!(value["violation_count"], rules.len());
}
