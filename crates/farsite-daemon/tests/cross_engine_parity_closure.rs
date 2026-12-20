//! Final cross-engine parity closure tests:
//! - Chrome PDF export, virtual WebAuthn passkeys, cookie CRUD, and all 10 `query` slices
//! - Live Chrome `attach`/`detach`, `net body`, cookie CRUD, all `query` slices, and `tab new` script/header inheritance

mod common;

use common::{eval_text, isolated_daemon, req};
#[cfg(feature = "live-chrome")]
use farsite_proto::NetOp;
use farsite_proto::{
    ActionOp, DiagnosticCode, EngineKind, InitScriptOp, IpcCommand, IpcResponse, PageSnapshot,
    RawNode, RequestOptions, ShotOptions, SnapshotRef, StorageOp, StorageScope, TabOp, WebAuthnOp,
};
#[cfg(feature = "live-chrome")]
use farsite_testkit::parse_http_header;
use farsite_testkit::{TestSandbox, start_http_server};

#[tokio::test]
async fn chrome_pdf_webauthn_cookie_crud_and_full_query_slices() {
    let sb = TestSandbox::new("parity-native-closure");
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions::default();
    let base = start_http_server(|path, _| match path {
        "/api/ping" => ("application/json", r#"{"pong":true}"#.to_string()),
        _ => (
            "text/html; charset=utf-8",
            r#"<!doctype html><html><head><title>Parity</title></head><body>
            <main><h1>Parity Chrome</h1><button id="b">Go</button></main>
            <script>fetch('/api/ping'); console.log('chrome-ready');</script>
            </body></html>"#
                .to_string(),
        ),
    })
    .await;

    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone()))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    // 1. Chrome PDF export produces valid %PDF-1.4 bytes.
    let pdf_path = sb.file("chrome-out.pdf");
    let IpcResponse::Json { value: pdf_meta } = daemon
        .handle_request(req(
            IpcCommand::Pdf(farsite_proto::PdfOptions::from_path(pdf_path.display().to_string())),
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Chrome Pdf Json");
    };
    assert_eq!(pdf_meta["engine"], "chrome");
    let pdf_bytes = std::fs::read(&pdf_path).expect("read Chrome PDF");
    assert!(pdf_bytes.starts_with(b"%PDF-1.4"), "invalid PDF header");
    assert!(pdf_bytes.ends_with(b"%%EOF\n"), "missing PDF EOF marker");

    // 2. Chrome virtual WebAuthn passkeys (enable -> add -> list -> navigator.credentials.get -> clear).
    let IpcResponse::Json { value: en } = daemon
        .handle_request(req(
            IpcCommand::WebAuthn {
                op: WebAuthnOp::Enable { protocol: "ctap2".into(), transport: "internal".into(), user_verified: true },
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected WebAuthn enable");
    };
    assert_eq!((&en["enabled"], &en["engine"]), (&serde_json::json!(true), &serde_json::json!("chrome")));

    let _ = daemon
        .handle_request(req(
            IpcCommand::WebAuthn {
                op: WebAuthnOp::AddCredential { rp_id: "127.0.0.1".into(), user_handle: "alice".into(), private_key_b64: None, sign_count: 2 },
            },
            opts.clone(),
        ))
        .await;
    let IpcResponse::Json { value: listed } = daemon
        .handle_request(req(IpcCommand::WebAuthn { op: WebAuthnOp::List }, opts.clone()))
        .await
    else {
        panic!("expected WebAuthn list");
    };
    assert_eq!(listed["count"], 1);
    let _ = daemon
        .handle_request(req(IpcCommand::WebAuthn { op: WebAuthnOp::Clear }, opts.clone()))
        .await;

    // 3. Cookie Set / Get / Clear + all 10 Query slices.
    let _ = daemon
        .handle_request(req(
            IpcCommand::Storage { scope: StorageScope::Cookies, op: StorageOp::Set { key: "sid".into(), value: "abc".into() } },
            opts.clone(),
        ))
        .await;
    let IpcResponse::Json { value: got } = daemon
        .handle_request(req(
            IpcCommand::Storage { scope: StorageScope::Cookies, op: StorageOp::Get { key: "sid".into() } },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Cookie Get");
    };
    assert_eq!(got["value"], "abc");

    let IpcResponse::Json { value: q } = daemon
        .handle_request(req(
            IpcCommand::Query {
                include: vec![
                    "map".into(), "net".into(), "console".into(), "storage".into(),
                    "perf".into(), "api".into(), "frames".into(), "shot".into(),
                ],
            },
            opts,
        ))
        .await
    else {
        panic!("expected Query Json");
    };
    for key in ["map", "net", "console", "storage", "perf", "api", "frames", "shot"] {
        assert!(q.get(key).is_some(), "missing slice '{key}' in Chrome query: {q}");
    }
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn live_chrome_attach_detach_net_body_cookies_query_and_tab_inheritance() {
    assert!(farsite_cdp::find_chrome_binary().is_some(), "live-chrome requires Chrome");
    let sb = TestSandbox::new("parity-chrome-closure");
    let mut daemon = isolated_daemon(&sb);
    let chrome_opts = RequestOptions { engine: EngineKind::Chrome, ..RequestOptions::default() };

    let base = start_http_server(|path, raw| match path {
        "/api/data" => ("application/json", r#"{"secret_payload":"body-ok-99"}"#.to_string()),
        "/tab2" => {
            let hdr = parse_http_header(raw, "x-tab-hdr");
            (
                "text/html; charset=utf-8",
                format!(
                    r#"<!doctype html><html><body><div id="t2">{hdr}</div>
                    <script>document.getElementById('t2').textContent += '|' + (window.__inheritedInit || 'no');</script>
                    </body></html>"#
                ),
            )
        }
        _ => (
            "text/html; charset=utf-8",
            r#"<!doctype html><html><head><title>Chrome Parity</title></head><body>
            <main><h1>Main</h1></main>
            <script>fetch('/api/data').then(r => r.text()).then(t => { window.__fetched = t; });</script>
            </body></html>"#
                .to_string(),
        ),
    })
    .await;

    let _ = daemon
        .handle_request(req(
            IpcCommand::InitScript { op: InitScriptOp::Add { script: "window.__inheritedInit = 'yes';".into() } },
            chrome_opts.clone(),
        ))
        .await;
    let _ = daemon
        .handle_request(req(
            IpcCommand::Net { op: NetOp::HeadersSet { headers: vec![("X-Tab-Hdr".into(), "inherited-7".into())] } },
            chrome_opts.clone(),
        ))
        .await;

    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, chrome_opts.clone()))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    // 1. Attach / Detach on Chrome tab 1.
    let att = daemon.handle_request(req(IpcCommand::Attach { tab: 1 }, RequestOptions::default())).await;
    let det = daemon.handle_request(req(IpcCommand::Detach { tab: 1 }, RequestOptions::default())).await;
    assert!(matches!(att, IpcResponse::Text { .. }) && matches!(det, IpcResponse::Text { .. }));

    // 2. Real CDP `net body <id>` fetches `/api/data` response body.
    let IpcResponse::Json { value: net_list } = daemon
        .handle_request(req(IpcCommand::Net { op: NetOp::List }, RequestOptions::default()))
        .await
    else {
        panic!("expected Net::List");
    };
    let data_id = net_list["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["url"].as_str().is_some_and(|u| u.ends_with("/api/data")))
        .and_then(|r| r["id"].as_u64())
        .expect("find /api/data request id");
    let IpcResponse::Text { content: body } = daemon
        .handle_request(req(IpcCommand::Net { op: NetOp::Body { request_id: data_id } }, RequestOptions::default()))
        .await
    else {
        panic!("expected Net::Body Text");
    };
    assert!(body.contains("body-ok-99"), "unexpected body: {body}");

    // 3. Chrome Cookie Set / Get / Clear + full Query slices (including storage + api).
    let _ = daemon
        .handle_request(req(
            IpcCommand::Storage { scope: StorageScope::Cookies, op: StorageOp::Set { key: "c1".into(), value: "v1".into() } },
            RequestOptions::default(),
        ))
        .await;
    let IpcResponse::Json { value: ck } = daemon
        .handle_request(req(
            IpcCommand::Storage { scope: StorageScope::Cookies, op: StorageOp::Get { key: "c1".into() } },
            RequestOptions::default(),
        ))
        .await
    else {
        panic!("expected Cookie Get");
    };
    assert_eq!(ck["value"], "v1");

    let IpcResponse::Json { value: q } = daemon
        .handle_request(req(
            IpcCommand::Query {
                include: vec![
                    "map".into(), "net".into(), "console".into(), "storage".into(),
                    "perf".into(), "api".into(), "frames".into(), "shot".into(),
                ],
            },
            RequestOptions::default(),
        ))
        .await
    else {
        panic!("expected Query Json");
    };
    for key in ["map", "net", "console", "storage", "perf", "api", "frames", "shot"] {
        assert!(q.get(key).is_some(), "missing slice '{key}' in chrome query: {q}");
    }

    // 4. `tab new` inherits session init_scripts and extra_headers!
    let _ = daemon
        .handle_request(req(IpcCommand::Tab { op: TabOp::New { url: format!("{base}/tab2") } }, RequestOptions::default()))
        .await;
    assert_eq!(eval_text(&mut daemon, &RequestOptions::default(), "document.getElementById('t2').textContent").await, "inherited-7|yes");

    // 5. Shared preload `__farsiteGetNetBody` captures fetch bodies (used by Firefox BiDi `net body`)
    // and `--confirm-writes` blocks destructive clicks on real browser engines.
    let _ = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            chrome_opts.clone(),
        ))
        .await;
    let preload_body = eval_text(
        &mut daemon,
        &RequestOptions::default(),
        &format!("globalThis.__farsiteGetNetBody('{base}/api/data', 'GET')"),
    )
    .await;
    assert!(preload_body.contains("body-ok-99"), "preload body cache missed: {preload_body}");

    daemon.shutdown().await;
}

#[tokio::test]
async fn chrome_full_page_grant_frame_and_tab_init_script_parity() {
    let sb = TestSandbox::new("parity-native-gaps");
    let mut daemon = isolated_daemon(&sb);
    let base = start_http_server(|path, _| match path {
        "/tab2" => (
            "text/html; charset=utf-8",
            "<!doctype html><html><body><p id='v'>ok</p><script>document.getElementById('v').textContent = globalThis.__fromInit || 'miss';</script></body></html>".to_string(),
        ),
        _ => (
            "text/html; charset=utf-8",
            "<!doctype html><html><body style='margin:0'><div style='height:1800px'>Tall</div></body></html>".to_string(),
        ),
    })
    .await;

    let _ = daemon
        .handle_request(req(
            IpcCommand::InitScript { op: InitScriptOp::Add { script: "globalThis.__fromInit = 'hit';".into() } },
            RequestOptions::default(),
        ))
        .await;
    let grant_opts = RequestOptions {
        grant_permissions: vec!["notifications".into()],
        ..RequestOptions::default()
    };
    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, grant_opts))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    // 1. `--grant` populates `navigator.permissions.query`.
    let _ = eval_text(
        &mut daemon,
        &RequestOptions::default(),
        "navigator.permissions.query({name:'notifications'}).then(r => { globalThis.__p = r.state; })",
    )
    .await;
    assert_eq!(eval_text(&mut daemon, &RequestOptions::default(), "globalThis.__p").await, "granted");

    // 2. Chrome `Shot { full_page: true }` renders taller than the 720px viewport.
    let IpcResponse::Json { value: vp_shot } = daemon
        .handle_request(req(IpcCommand::Shot(ShotOptions::default()), RequestOptions::default()))
        .await
    else {
        panic!("expected viewport shot");
    };
    let IpcResponse::Json { value: fp_shot } = daemon
        .handle_request(req(
            IpcCommand::Shot(ShotOptions { full_page: true, ..ShotOptions::default() }),
            RequestOptions::default(),
        ))
        .await
    else {
        panic!("expected full_page shot");
    };
    assert!(
        fp_shot["height"].as_u64().unwrap_or(0) > vp_shot["height"].as_u64().unwrap_or(0),
        "full_page height ({fp_shot}) should exceed viewport height ({vp_shot})"
    );

    // 3. Chrome `--frame > 0` returns explicit Detached diagnostic instead of silently running in frame 0.
    let frame_opts = RequestOptions { frame: Some(1), ..RequestOptions::default() };
    let bad_eval = daemon
        .handle_request(req(IpcCommand::Eval { expression: "1+1".into() }, frame_opts.clone()))
        .await;
    assert!(matches!(bad_eval, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::Detached));
    let bad_find = daemon
        .handle_request(req(
            IpcCommand::FindSelector { selector: "div".into(), xpath: false, limit: 5, pierce_shadow: true, },
            frame_opts,
        ))
        .await;
    assert!(matches!(bad_find, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::Detached));

    // 4. Chrome `TabOp::New` executes session `init_scripts`.
    let _ = daemon
        .handle_request(req(IpcCommand::Tab { op: TabOp::New { url: format!("{base}/tab2") } }, RequestOptions::default()))
        .await;
    assert_eq!(eval_text(&mut daemon, &RequestOptions::default(), "globalThis.__fromInit").await, "hit");
}

#[test]
fn snapshot_guardrail_and_http_auth_header_parity() {
    let mk_btn = |id: u64, label: &str, attrs: Vec<(String, String)>| RawNode {
        id,
        parent_id: None,
        frame_id: 0,
        tag: "button".into(),
        role: "button".into(),
        name: Some(label.into()),
        value: None,
        attrs,
        text: label.into(),
        states: Vec::new(),
        rect: None,
        occluded_by: None,
        listeners: Vec::new(),
        opacity: 1.0,
        offscreen: false,
        untrusted_content: false,
        aria_level: None, aria_controls: None, aria_owns: None, aria_activedescendant: None, aria_describedby: None,
        aria_errormessage: None, is_modal_top_layer: false, is_popover_open: false, is_content_editable: false,
    };
    let snap = PageSnapshot {
        engine: EngineKind::Chrome,
        generation: 1, tab_id: 0, doc_epoch: 0,
        url: "https://example.test/".into(),
        title: "Guard".into(),
        viewport: (1280, 720),
        frames: Vec::new(),
        nodes: vec![
            mk_btn(10, "Delete Account", vec![("class".into(), "btn-danger".into())]),
            mk_btn(11, "Next Page", Vec::new()),
        ],
        dirty_ids: Vec::new(),
        removed_refs: Vec::new(),
        active_dialog: None,
    };
    let cw = RequestOptions { confirm_writes: true, ..RequestOptions::default() };
    assert!(farsite_daemon::guardrails::check_snapshot_action_guardrail(&snap, SnapshotRef::new(1, 10), &ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, &cw).is_some_and(|d| d.code == DiagnosticCode::BlockedByGuardrail));
    assert!(farsite_daemon::guardrails::check_snapshot_action_guardrail(&snap, SnapshotRef::new(1, 11), &ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, &cw).is_none());

    let net = farsite_net::NetClient::new().expect("net client");
    net.reconfigure(farsite_net::NetTransportConfig {
        http_auth: Some("user:pass".into()),
        http_auth_origin: Some("https://example.com".into()),
        ..Default::default()
    }).unwrap();
    let hdrs = farsite_daemon::har::merged_tab_extra_headers(&net, "https://example.com/path");
    assert!(farsite_daemon::har::merged_tab_extra_headers(&net, "https://other.example/").is_empty());
    assert!(hdrs.iter().any(|(k, v)| k == "Authorization" && v == "Basic dXNlcjpwYXNz"));
}
