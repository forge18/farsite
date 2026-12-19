#![cfg(feature = "live-chrome")]

use farsite_cdp::{ChromeLaunchOptions, ChromeProcess, find_chrome_binary};
use farsite_testkit::TestSandbox;
use serde_json::json;

#[tokio::test]
async fn cdp_launches_stealth_chrome_without_runtime_enable_leak() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome feature enabled but no Chrome binary found"
    );
    let sandbox = TestSandbox::new("cdp-launch");
    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..ChromeLaunchOptions::default()
    })
    .await
    .expect("launch Chrome");
    let cdp = chrome.cdp();

    // 1. Browser version over multiplexed CDP WebSocket
    let ver = cdp
        .send(None, "Browser.getVersion", json!({}))
        .await
        .expect("Browser.getVersion");
    let product = ver["product"].as_str().unwrap_or("");
    assert!(
        product.contains("Chrome") || product.contains("Headless"),
        "unexpected product: {product}"
    );

    // 2. Isolated BrowserContext + target attach
    let ctx = cdp
        .send(None, "Target.createBrowserContext", json!({}))
        .await
        .expect("createBrowserContext");
    let ctx_id = ctx["browserContextId"].as_str().expect("browserContextId");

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
    let sid = attached["sessionId"].as_str().expect("sessionId");

    // 3. Evaluate in an isolated world WITHOUT calling Runtime.enable; verify navigator.webdriver === false!
    cdp.send(Some(sid), "Page.enable", json!({}))
        .await
        .expect("Page.enable");
    let tree = cdp
        .send(Some(sid), "Page.getFrameTree", json!({}))
        .await
        .expect("Page.getFrameTree");
    let frame_id = tree["frameTree"]["frame"]["id"].as_str().expect("frameId");

    let world = cdp
        .send(
            Some(sid),
            "Page.createIsolatedWorld",
            json!({ "frameId": frame_id, "worldName": "farsite_isolated" }),
        )
        .await
        .expect("createIsolatedWorld");
    let exec_ctx = world["executionContextId"]
        .as_i64()
        .expect("executionContextId");

    let eval = cdp
        .send(
            Some(sid),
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
    chrome.close().await;
}
