//! Security regressions: origin substitution, unintended clicks/writes, screenshot and
//! network credential disclosure, and lost expectation failure status.

mod common;

use common::{eval_text, find_first_ref, isolated_daemon, req};
use farsite_daemon::middleware::resolve_target_frame_url;
use farsite_daemon::vault::{VaultResolveError, vault_resolve_secret_for_origin, vault_set_with_origin};
use farsite_proto::{
    ActionOp, DiagnosticCode, FrameInfo, HttpPolicy, InlineCaptureOptions, IpcCommand,
    IpcResponse, NetOp, PageSnapshot, RawNode, RequestOptions, ShotOptions, SnapshotRef, TabOp,
};
use farsite_testkit::{RouteResponse, TestSandbox, start_html_server, start_route_server};
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

const PAGE: &str = r#"<!DOCTYPE html><button onclick="window.clicked=1">Target</button>
<div role="dialog" aria-modal="true"><button onclick="window.dismissed=1;this.parentNode.remove()">Close</button></div>"#;

async fn open(state: &mut farsite_daemon::DaemonState, url: &str, options: RequestOptions) {
    let response = state.handle_request(req(IpcCommand::Open {
        url: url.into(), headed: false,
    }, options)).await;
    assert!(matches!(response, IpcResponse::Map(_)), "{response:?}");
}

fn click(target: SnapshotRef) -> IpcCommand {
    IpcCommand::Act { target, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }
}

fn assert_guardrail(response: IpcResponse) {
    let IpcResponse::Error { diagnostic } = response else {
        panic!("expected a guardrail error, got {response:?}");
    };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
}

fn node(id: u64, frame_id: u64) -> RawNode {
    RawNode {
        id, parent_id: None, frame_id, tag: "input".into(), role: "textbox".into(),
        name: None, value: None, attrs: vec![], text: String::new(), states: vec![],
        rect: None, occluded_by: None, listeners: vec![], opacity: 1.0,
        offscreen: false, untrusted_content: false,
            aria_level: None, aria_controls: None, aria_owns: None, aria_activedescendant: None,
            aria_describedby: None, aria_errormessage: None, is_modal_top_layer: false,
            is_popover_open: false, is_content_editable: false,
    }
}

#[test]
fn vault_cannot_substitute_trusted_frame_for_main_target() {
    let sandbox = TestSandbox::new("vault-frame");
    let path = sandbox.file("vault.json");
    let trusted = "https://trusted.example/login";
    vault_set_with_origin(&path, "secret", "test-value", Some(trusted)).unwrap();
    let child = farsite_runtime::FRAME_ID_STRIDE + 2;
    let snap = PageSnapshot {
        url: "https://untrusted.example/".into(), title: "Login".into(), generation: 1, tab_id: 0, doc_epoch: 0,
        engine: Default::default(), viewport: (800, 600),
        frames: vec![FrameInfo {
            frame_id: 1, parent_frame_id: Some(0), url: trusted.into(),
            offset_x: 0.0, offset_y: 0.0,
        }],
        nodes: vec![node(2, 0), node(child, 1)], dirty_ids: vec![], removed_refs: vec![],
        active_dialog: None,
    };
    let spoofed = resolve_target_frame_url(&snap, SnapshotRef::new(1, 2), Some(1));
    assert!(matches!(vault_resolve_secret_for_origin(&path, "secret", spoofed.as_deref()),
        Err(VaultResolveError::OriginMismatch(_))));
    let actual = resolve_target_frame_url(&snap, SnapshotRef::new(1, child), Some(1));
    assert_eq!(vault_resolve_secret_for_origin(&path, "secret", actual.as_deref()).unwrap(), "test-value");
}

#[tokio::test]
async fn dry_run_does_not_dismiss_overlays_or_click_target() {
    let sandbox = TestSandbox::new("dry-overlay");
    let mut state = isolated_daemon(&sandbox);
    let base = start_html_server(PAGE).await;
    let opts = RequestOptions::default();
    open(&mut state, &base, opts.clone()).await;
    let target = find_first_ref(&mut state, &opts, "Target").await;
    let dry = RequestOptions { dry_run: true, clear_overlays: true, ..opts.clone() };
    assert_guardrail(state.handle_request(req(click(target), dry)).await);
    assert_eq!(eval_text(&mut state, &opts, "String(window.dismissed||0) + ':' + String(window.clicked||0)").await, "0:0");
    state.shutdown().await;
}

fn http_req(method: &str, url: &str) -> IpcCommand {
    IpcCommand::Req { method: method.into(), url: url.into(), headers: vec![],
        data: None, assertions: vec![] }
}

#[tokio::test]
async fn confirm_writes_sets_http_gate_without_explicit_http_policy() {
    let sandbox = TestSandbox::new("confirm-http");
    let mut state = isolated_daemon(&sandbox);
    let written = Arc::new(AtomicUsize::new(0));
    let count = written.clone();
    let base = start_route_server(move |_, raw| {
        if raw.starts_with("POST ") { count.fetch_add(1, Ordering::SeqCst); }
        RouteResponse::text("200 OK", "ok")
    }).await;
    let options = RequestOptions { confirm_writes: true, ..Default::default() };
    // A unified read command must still install the gate in the session HTTP client.
    assert!(matches!(state.handle_request(req(IpcCommand::Net { op: NetOp::List }, options)).await,
        IpcResponse::Json { .. }));
    assert_guardrail(state.handle_request(req(http_req("POST", &base), Default::default())).await);
    assert_eq!(written.load(Ordering::SeqCst), 0);
    assert!(matches!(state.handle_request(req(http_req("GET", &base), Default::default())).await, IpcResponse::Json { .. }));
}

#[tokio::test]
async fn policies_merge_and_sync_to_inactive_tabs_before_unified_dispatch() {
    let sandbox = TestSandbox::new("policy-sync");
    let mut state = isolated_daemon(&sandbox);
    let writes = Arc::new(AtomicUsize::new(0));
    let count = writes.clone();
    let base = start_route_server(move |_, raw| {
        if raw.starts_with("POST ") { count.fetch_add(1, Ordering::SeqCst); }
        RouteResponse::html("200 OK", "<button>OK</button>")
    }).await;
    let other = start_html_server("<p>Other</p>").await;
    let opts = RequestOptions::default();
    open(&mut state, &base, opts.clone()).await;
    open(&mut state, &base, opts.clone()).await;
    let allow = RequestOptions { http_policy: HttpPolicy {
        allow_origins: vec![base.clone()], ..Default::default()
    }, ..opts.clone() };
    assert!(matches!(state.handle_request(req(IpcCommand::Map, allow)).await, IpcResponse::Map(_)));
    let block = RequestOptions { http_policy: HttpPolicy {
        block_origins: vec![other.clone()], read_only_http: true, ..Default::default()
    }, ..opts.clone() };
    assert!(matches!(state.handle_request(req(IpcCommand::Map, block)).await, IpcResponse::Map(_)));
    assert_guardrail(state.handle_request(req(http_req("GET", "https://unlisted.invalid/"), opts.clone())).await);
    assert_guardrail(state.handle_request(req(http_req("GET", &other), opts.clone())).await);
    assert!(matches!(state.handle_request(req(IpcCommand::Tab { op: TabOp::Switch { tab: 1 } }, opts.clone())).await, IpcResponse::Json { .. }));
    let result = eval_text(&mut state, &opts, "(async()=>{try{await fetch('/write',{method:'POST'});return 'sent'}catch(e){return 'blocked'}})()").await;
    assert_eq!(result, "blocked");
    assert_eq!(writes.load(Ordering::SeqCst), 0);
    state.shutdown().await;
}

#[tokio::test]
async fn shot_rejects_unresolved_and_stale_masks_before_writing() {
    let sandbox = TestSandbox::new("mask-closed");
    let mut state = isolated_daemon(&sandbox);
    let base = start_html_server("<button>Secret</button>").await;
    let opts = RequestOptions::default();
    open(&mut state, &base, opts.clone()).await;
    let target = find_first_ref(&mut state, &opts, "Secret").await;
    let output = sandbox.file("sensitive.png");
    for missing in [
        SnapshotRef::new(target.generation, u64::MAX),
        SnapshotRef::new(target.generation + 1, target.node_id),
    ] {
        let response = state.handle_request(req(IpcCommand::Shot(ShotOptions {
            mask: vec![target, missing], out: Some(output.display().to_string()),
            ..Default::default()
        }), opts.clone())).await;
        assert!(matches!(response, IpcResponse::Error { .. }), "{response:?}");
        assert!(!output.exists());
    }
    state.shutdown().await;
}

#[tokio::test]
async fn net_list_redacts_captured_browser_headers() {
    let sandbox = TestSandbox::new("net-redaction");
    let mut state = isolated_daemon(&sandbox);
    let base = start_route_server(|path, _| {
        if path == "/secret" {
            RouteResponse::text("200 OK", "ok")
                .with_header("Set-Cookie", "session=cookie-secret")
        } else {
            RouteResponse::html("200 OK", "<p>Header test</p>")
        }
    }).await;
    let opts = RequestOptions::default();
    open(&mut state, &base, opts.clone()).await;
    let result = eval_text(&mut state, &opts,
        "(async()=>await (await fetch('/secret',{headers:{Authorization:'Bearer auth-secret','X-Api-Key':'api-secret'}})).text())()").await;
    assert_eq!(result, "ok");
    let IpcResponse::Json { value } = state.handle_request(req(IpcCommand::Net { op: NetOp::List }, opts)).await else {
        panic!("expected network history");
    };
    let entries = value["requests"].as_array().unwrap();
    let captured = entries.iter().find(|entry| entry["url"].as_str().is_some_and(|u| u.ends_with("/secret"))).unwrap();
    let serialized = captured.to_string();
    for secret in ["auth-secret", "api-secret", "cookie-secret"] {
        assert!(!serialized.contains(secret), "network history disclosed {secret}");
    }
    assert!(serialized.contains("[REDACTED]"));
    state.shutdown().await;
}

#[tokio::test]
async fn inline_shot_preserves_failed_expectation_in_wrapped_result() {
    let sandbox = TestSandbox::new("expect-shot");
    let mut state = isolated_daemon(&sandbox);
    let base = start_html_server("<button onclick='this.textContent=\"Changed\"'>Click</button>").await;
    let opts = RequestOptions::default();
    open(&mut state, &base, opts.clone()).await;
    let target = find_first_ref(&mut state, &opts, "Click").await;
    let with_shot = RequestOptions {
        expect: vec!["text~never-present".into()],
        capture: Some(InlineCaptureOptions { shot: true, ..Default::default() }),
        ..opts
    };
    let IpcResponse::Json { value } = state.handle_request(req(click(target), with_shot)).await else {
        panic!("expected wrapped action response");
    };
    assert_eq!(value["result"]["expectations"][0]["passed"], false);
    assert!(value["capture"]["data_uri"].is_string());
    state.shutdown().await;
}
