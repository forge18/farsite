#![cfg(feature = "live-chrome")]

use crate::chrome_pool::pooled_chrome;
use farsite_cdp::CdpConnection;
use serde_json::json;

async fn isolated_execution_context() -> (CdpConnection, String, String, i64) {
    let cdp = pooled_chrome().await;
    let ctx = cdp
        .send(None, "Target.createBrowserContext", json!({}))
        .await
        .expect("createBrowserContext");
    let ctx_id = ctx["browserContextId"].as_str().expect("browserContextId").to_owned();
    let target = cdp
        .send(
            None,
            "Target.createTarget",
            json!({ "url": "about:blank", "browserContextId": ctx_id }),
        )
        .await
        .expect("createTarget");
    let target_id = target["targetId"].as_str().expect("targetId");
    let attached = cdp
        .send(
            None,
            "Target.attachToTarget",
            json!({ "targetId": target_id, "flatten": true }),
        )
        .await
        .expect("attachToTarget");
    let sid = attached["sessionId"].as_str().expect("sessionId").to_owned();
    cdp.send(Some(&sid), "Page.enable", json!({}))
        .await
        .expect("Page.enable");
    let tree = cdp
        .send(Some(&sid), "Page.getFrameTree", json!({}))
        .await
        .expect("Page.getFrameTree");
    let frame_id = tree["frameTree"]["frame"]["id"].as_str().expect("frameId");
    let world = cdp
        .send(
            Some(&sid),
            "Page.createIsolatedWorld",
            json!({ "frameId": frame_id, "worldName": "farsite_isolated" }),
        )
        .await
        .expect("createIsolatedWorld");
    let exec_ctx = world["executionContextId"]
        .as_i64()
        .expect("executionContextId");
    (cdp, ctx_id, sid, exec_ctx)
}

#[tokio::test]
async fn cdp_reports_browser_version() {
    let cdp = pooled_chrome().await;
    let ver = cdp
        .send(None, "Browser.getVersion", json!({}))
        .await
        .expect("Browser.getVersion");
    let product = ver["product"].as_str().unwrap_or("");
    assert!(
        product.contains("Chrome") || product.contains("Headless"),
        "unexpected product: {product}"
    );
}

#[tokio::test]
async fn cdp_launches_stealth_chrome_without_runtime_enable_leak() {
    let (cdp, ctx_id, sid, exec_ctx) = isolated_execution_context().await;
    let eval = cdp
        .send(
            Some(&sid),
            "Runtime.evaluate",
            json!({
                "expression": "JSON.stringify({ webdriver: navigator.webdriver, ua: navigator.userAgent })",
                "contextId": exec_ctx,
                "returnByValue": true
            }),
        )
        .await
        .expect("Runtime.evaluate");
    let parsed: serde_json::Value =
        serde_json::from_str(eval["result"]["value"].as_str().unwrap()).unwrap();
    assert_eq!(
        parsed["webdriver"], false,
        "stealth launch must keep navigator.webdriver === false (got {parsed})"
    );

    let _ = cdp
        .send(
            None,
            "Target.disposeBrowserContext",
            json!({ "browserContextId": ctx_id }),
        )
        .await;
}
