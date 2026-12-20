//! Phase 11 tests: WCAG a11y + pixel contrast, zero-LLM schema extraction, assertions/ARIA snapshot, trace digest, and live-Chrome WebAuthn.

mod common;

use common::{isolated_daemon, req};
#[cfg(feature = "live-chrome")]
use farsite_proto::{EngineKind, WebAuthnOp};
use farsite_proto::{
    A11yOptions, AssertOp, ExtractFormat, IpcCommand, IpcResponse, RegionId, RegionKind,
    RequestOptions, TraceOp, WcagLevel,
};
use farsite_testkit::{TestSandbox, start_html_server};

const P11_HTML: &str = r#"<!doctype html>
<html>
<head><title>Phase 11 Audit</title></head>
<body style="background:#ffffff;color:#111111;">
  <main>
    <h1>Pro Plan</h1>
    <p>Price: $29.50</p>
    <ul><li>Unlimited runs</li><li>Zero MCP</li></ul>
    <button id="buy" style="border:none;padding:8px 16px;font-size:18px;background:#eeeeee;color:#b8b8b8;">Buy Plan</button>
    <img src="/logo.png" />
  </main>
</body>
</html>"#;

#[tokio::test]
async fn chrome_a11y_and_zero_llm_schema_extraction() {
    let sb = TestSandbox::new("phase11_a11y_schema");
    let base = start_html_server(P11_HTML).await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions::default();

    let IpcResponse::Map(map) = daemon
        .handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone()))
        .await
    else {
        panic!("expected Map");
    };
    let main_id = map.regions.iter().find(|r| r.kind == RegionKind::Main).map(|r| r.id).unwrap_or(RegionId(0));

    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::A11y(A11yOptions { wcag: WcagLevel::Aa, check_pixels: true, diff: false }),
            opts.clone(),
        ))
        .await
    else {
        panic!("expected a11y Json");
    };
    assert!(value["violation_count"].as_u64().unwrap() >= 1);

    let schema = r#"{"type":"object","properties":{"title":{"type":"string"},"price":{"type":"number"},"perks":{"type":"array"},"coupon":{"type":"string"}},"required":["title","price","coupon"]}"#;
    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::Extract { region: main_id, format: ExtractFormat::Json, schema: Some(schema.into()) },
            opts,
        ))
        .await
    else {
        panic!("expected extract --schema Json");
    };
    assert_eq!((&value["data"]["title"], &value["data"]["price"]), (&serde_json::json!("Pro Plan"), &serde_json::json!(29.5)));
    assert_eq!(value["missing_fields"], serde_json::json!(["coupon"]));
}

#[tokio::test]
async fn chrome_assertions_aria_snapshot_and_compact_trace_digest() {
    let sb = TestSandbox::new("phase11_assert_trace");
    let base = start_html_server(P11_HTML).await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions::default();

    let IpcResponse::Json { value } = daemon.handle_request(req(IpcCommand::Trace { op: TraceOp::Start }, opts.clone())).await else {
        panic!("expected trace start Json");
    };
    assert_eq!(value["tracing"], true);

    let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await else {
        panic!("expected Map");
    };
    let main_id = map.regions.iter().find(|r| r.kind == RegionKind::Main).map(|r| r.id).unwrap_or(RegionId(0));

    let IpcResponse::Json { value: pass } = daemon.handle_request(req(IpcCommand::Assert { op: AssertOp::Text { needle: "Pro Plan".into() }, timeout_ms: None }, opts.clone())).await else { panic!("pass") };
    let IpcResponse::Json { value: fail } = daemon.handle_request(req(IpcCommand::Assert { op: AssertOp::Text { needle: "Nonexistent Banner".into() }, timeout_ms: None }, opts.clone())).await else { panic!("fail") };
    assert_eq!((&pass["passed"], &fail["passed"]), (&serde_json::json!(true), &serde_json::json!(false)));

    let baseline = sb.file("main.aria.yml").to_string_lossy().into_owned();
    let IpcResponse::Json { value: upd } = daemon.handle_request(req(IpcCommand::Assert { op: AssertOp::Snapshot { region: main_id, baseline: baseline.clone(), update: true }, timeout_ms: None }, opts.clone())).await else { panic!("upd") };
    let IpcResponse::Json { value: ver } = daemon.handle_request(req(IpcCommand::Assert { op: AssertOp::Snapshot { region: main_id, baseline, update: false }, timeout_ms: None }, opts.clone())).await else { panic!("ver") };
    assert_eq!((&upd["updated"], &ver["passed"]), (&serde_json::json!(true), &serde_json::json!(true)));

    let trace_file = sb.file("trace.json").to_string_lossy().into_owned();
    let IpcResponse::Json { value: stopped } = daemon.handle_request(req(IpcCommand::Trace { op: TraceOp::Stop { out: trace_file.clone() } }, opts.clone())).await else { panic!("stop") };
    assert!(stopped["steps"].as_u64().unwrap() >= 4);

    let IpcResponse::Json { value: inspected } = daemon.handle_request(req(IpcCommand::Trace { op: TraceOp::Inspect { path: trace_file, failures_only: true } }, opts)).await else { panic!("inspect") };
    assert_eq!(inspected["failed_steps"], 1);
    let digest = inspected["digest"].as_str().unwrap();
    assert!(digest.contains("Nonexistent Banner") && digest.len() < 1600);
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn chrome_webauthn_virtual_authenticator_and_pixel_a11y() {
    assert!(farsite_cdp::find_chrome_binary().is_some(), "live-chrome requires Chrome");
    let sb = TestSandbox::new("phase11_live_chrome");
    let base = start_html_server(P11_HTML).await;
    let mut daemon = isolated_daemon(&sb);
    let opts = RequestOptions { engine: EngineKind::Chrome, session: Some("chrome-p11".into()), ..RequestOptions::default() };

    let _ = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await;

    let IpcResponse::Json { value: en } = daemon.handle_request(req(IpcCommand::WebAuthn { op: WebAuthnOp::Enable { protocol: "ctap2".into(), transport: "internal".into(), user_verified: true } }, opts.clone())).await else { panic!("enable") };
    let IpcResponse::Json { value: added } = daemon.handle_request(req(IpcCommand::WebAuthn { op: WebAuthnOp::AddCredential { rp_id: "localhost".into(), user_handle: "alice".into(), private_key_b64: None, sign_count: 1 } }, opts.clone())).await else { panic!("add") };
    let IpcResponse::Json { value: listed } = daemon.handle_request(req(IpcCommand::WebAuthn { op: WebAuthnOp::List }, opts.clone())).await else { panic!("list") };
    let IpcResponse::Json { value: cleared } = daemon.handle_request(req(IpcCommand::WebAuthn { op: WebAuthnOp::Clear }, opts.clone())).await else { panic!("clear") };
    assert_eq!((&en["enabled"], &added["rp_id"], &listed["count"], &cleared["cleared"]), (&serde_json::json!(true), &serde_json::json!("localhost"), &serde_json::json!(1), &serde_json::json!(true)));

    let IpcResponse::Json { value } = daemon
        .handle_request(req(IpcCommand::A11y(A11yOptions { wcag: WcagLevel::Aa, check_pixels: true, diff: false }), opts))
        .await
    else {
        panic!("expected Chrome pixel a11y Json");
    };
    let rules: Vec<&str> = value["violations"].as_array().unwrap().iter().filter_map(|v| v["rule"].as_str()).collect();
    assert!(rules.contains(&"image-alt") && rules.contains(&"color-contrast"), "rules: {rules:?}");
    daemon.shutdown().await;
}
