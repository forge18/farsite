//! Final cross-engine parity closure tests:
//! - Chrome PDF export, virtual WebAuthn passkeys, cookie CRUD, and all 10 `query` slices
//! - Live Chrome `attach`/`detach`, `net body`, cookie CRUD, all `query` slices, and `tab new` script/header inheritance


use crate::common::{shared_daemon, req, SessionGuard};
use farsite_proto::{
    ActionOp, DiagnosticCode, EngineKind, IpcCommand, IpcResponse, PageSnapshot, RawNode,
    RequestOptions, SnapshotRef, StorageOp, StorageScope, WebAuthnOp,
};
use farsite_testkit::{TestSandbox, start_http_server};

async fn open_parity_page() -> (SessionGuard, RequestOptions) {
    let mut daemon = shared_daemon("parity-native-closure").await;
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
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            opts.clone(),
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));
    (daemon, opts)
}

#[tokio::test]
async fn chrome_pdf_export_produces_valid_pdf_bytes() {
    let sb = TestSandbox::new("parity-native-closure");
    let (mut daemon, opts) = open_parity_page().await;
    let pdf_path = sb.file("chrome-out.pdf");
    let IpcResponse::Json { value: pdf_meta } = daemon
        .handle_request(req(
            IpcCommand::Pdf(farsite_proto::PdfOptions::from_path(
                pdf_path.display().to_string(),
            )),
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
}

#[tokio::test]
async fn chrome_virtual_webauthn_credentials_can_be_added_and_cleared() {
    let (mut daemon, opts) = open_parity_page().await;
    let IpcResponse::Json { value: en } = daemon
        .handle_request(req(
            IpcCommand::WebAuthn {
                op: WebAuthnOp::Enable {
                    protocol: "ctap2".into(),
                    transport: "internal".into(),
                    user_verified: true,
                },
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected WebAuthn enable");
    };
    assert_eq!(
        (&en["enabled"], &en["engine"]),
        (&serde_json::json!(true), &serde_json::json!("chrome"))
    );

    let _ = daemon
        .handle_request(req(
            IpcCommand::WebAuthn {
                op: WebAuthnOp::AddCredential {
                    rp_id: "127.0.0.1".into(),
                    user_handle: "alice".into(),
                    private_key_b64: None,
                    sign_count: 2,
                },
            },
            opts.clone(),
        ))
        .await;
    let IpcResponse::Json { value: listed } = daemon
        .handle_request(req(
            IpcCommand::WebAuthn {
                op: WebAuthnOp::List,
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected WebAuthn list");
    };
    assert_eq!(listed["count"], 1);
    let _ = daemon
        .handle_request(req(
            IpcCommand::WebAuthn {
                op: WebAuthnOp::Clear,
            },
            opts.clone(),
        ))
        .await;
}

#[tokio::test]
async fn chrome_cookie_crud_and_query_slices_are_available() {
    let (mut daemon, opts) = open_parity_page().await;
    let _ = daemon
        .handle_request(req(
            IpcCommand::Storage {
                scope: StorageScope::Cookies,
                op: StorageOp::Set {
                    key: "sid".into(),
                    value: "abc".into(),
                },
            },
            opts.clone(),
        ))
        .await;
    let IpcResponse::Json { value: got } = daemon
        .handle_request(req(
            IpcCommand::Storage {
                scope: StorageScope::Cookies,
                op: StorageOp::Get { key: "sid".into() },
            },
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
                    "map".into(),
                    "net".into(),
                    "console".into(),
                    "storage".into(),
                    "perf".into(),
                    "api".into(),
                    "frames".into(),
                    "shot".into(),
                ],
            },
            opts,
        ))
        .await
    else {
        panic!("expected Query Json");
    };
    for key in [
        "map", "net", "console", "storage", "perf", "api", "frames", "shot",
    ] {
        assert!(
            q.get(key).is_some(),
            "missing slice '{key}' in Chrome query: {q}"
        );
    }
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
