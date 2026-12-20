//! Regression tests for target ownership, request policy, storage, and session configuration.
//! A mock CDP transport proves the effects without touching a real browser or credentials.

use farsite_cdp::{ChromeStorageState, redact_headers};
use farsite_net::MockRule;
use farsite_proto::{EmulateConfig, HttpPolicy, InterceptStage};
use serde_json::json;
use super::session_mock::{MockCdp, event, request};

#[tokio::test]
async fn borrowed_target_is_only_detached() {
    let mock = MockCdp::new(None).await;
    let tab = mock
        .attach("", HttpPolicy::default(), vec![])
        .await
        .unwrap();
    tab.close().await;
    assert_eq!(
        mock.calls("Target.detachFromTarget").await[0]["params"],
        json!({"sessionId": "main"})
    );
    assert!(mock.calls("Target.closeTarget").await.is_empty());
    assert!(mock.calls("Target.disposeBrowserContext").await.is_empty());
}

#[tokio::test]
async fn popup_closes_without_disposing_the_shared_context() {
    let mock = MockCdp::new(None).await;
    let tab = mock
        .attach("opener-context", HttpPolicy::default(), vec![])
        .await
        .unwrap();
    tab.close().await;
    assert_eq!(
        mock.calls("Target.closeTarget").await[0]["params"],
        json!({"targetId": "target"})
    );
    assert!(mock.calls("Target.disposeBrowserContext").await.is_empty());
    assert!(mock.calls("Target.detachFromTarget").await.is_empty());
}

#[tokio::test]
async fn created_target_disposes_its_owned_context() {
    let mock = MockCdp::new(None).await;
    mock.open(None).await.close().await;
    assert_eq!(mock.calls("Target.closeTarget").await.len(), 1);
    assert_eq!(
        mock.calls("Target.disposeBrowserContext").await[0]["params"],
        json!({"browserContextId": "owned-context"})
    );
}

#[tokio::test]
async fn attached_target_requires_fetch_when_policy_is_set() {
    let mock = MockCdp::new(Some("Fetch.enable")).await;
    let policy = HttpPolicy {
        read_only_http: true,
        ..Default::default()
    };
    assert!(mock.attach("", policy, vec![]).await.is_err());
    assert_eq!(mock.calls("Fetch.enable").await.len(), 1);
    assert_eq!(mock.calls("Target.detachFromTarget").await.len(), 1);
    assert!(mock.calls("Target.closeTarget").await.is_empty());
}

#[tokio::test]
async fn attached_oopif_enables_network_and_both_fetch_stages() {
    let mut mock = MockCdp::new(None).await;
    let policy = HttpPolicy {
        read_only_http: true,
        ..Default::default()
    };
    let rule = MockRule::new("*", 200, "text/plain", b"body".to_vec())
        .with_stage(InterceptStage::Response);
    let tab = mock.attach("", policy, vec![rule]).await.unwrap();
    let auto_attach = mock.calls("Target.setAutoAttach").await;
    assert_eq!(
        auto_attach[0]["params"],
        json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true})
    );
    let main_fetch = mock.calls("Fetch.enable").await;
    assert_eq!(
        main_fetch[0]["params"]["patterns"][1]["requestStage"],
        "Response"
    );
    mock.emit(vec![event(
        "main",
        "Target.attachedToTarget",
        json!({
            "sessionId": "child", "targetInfo": {"type": "iframe", "url": "https://child.test/"}
        }),
    )])
    .await;
    mock.wait_for("Network.enable", "child").await;
    let fetch = mock.wait_for("Fetch.enable", "child").await;
    assert_eq!(fetch["params"]["handleAuthRequests"], true);
    mock.wait_for("Page.addScriptToEvaluateOnNewDocument", "child").await;
    mock.wait_for("Runtime.runIfWaitingForDebugger", "child").await;
    assert_eq!(
        fetch["params"]["patterns"],
        main_fetch[0]["params"]["patterns"]
    );
    mock.emit(vec![event(
        "child",
        "Fetch.requestPaused",
        json!({
            "requestId": "paused", "request": {"method": "POST", "url": "https://child.test/"}
        }),
    )])
    .await;
    let blocked = mock.wait_for("Fetch.failRequest", "child").await;
    assert_eq!(
        blocked["params"],
        json!({"requestId": "paused", "errorReason": "BlockedByClient"})
    );
    tab.close().await;
}

#[tokio::test]
async fn storage_restore_is_origin_scoped_and_removed_after_navigation() {
    let mock = MockCdp::new(None).await;
    let state = ChromeStorageState {
        origin: "https://IDENTITY.test:443".into(),
        local_storage: [("key".into(), "synthetic-value".into())].into(),
        session_storage: [("session".into(), "synthetic-session".into())].into(),
        ..Default::default()
    };
    let mut tab = mock.open(Some(&state)).await;
    assert!(
        mock.calls("Page.removeScriptToEvaluateOnNewDocument")
            .await
            .is_empty()
    );
    tab.navigate(
        "https://identity.test/",
        std::time::Duration::from_secs(5),
        farsite_semantic::SemanticOptions::default(),
    )
    .await
    .unwrap();
    let scripts = mock.calls("Page.addScriptToEvaluateOnNewDocument").await;
    let restore = &scripts[1];
    let source = restore["params"]["source"].as_str().unwrap();
    assert!(source.contains(
        "location.origin === \"https://identity.test\" && !globalThis.__farsiteStorageRestored"
    ));
    assert!(source.contains("globalThis.__farsiteStorageRestored = true"));
    let removal = mock.calls("Page.removeScriptToEvaluateOnNewDocument").await;
    let navigate = mock.calls("Page.navigate").await;
    assert_eq!(
        removal[0]["params"]["identifier"],
        format!("script-{}", restore["id"])
    );
    assert!(removal[0]["id"].as_u64().unwrap() > navigate[1]["id"].as_u64().unwrap());
    tab.close().await;
}

#[tokio::test]
async fn legacy_storage_without_origin_is_bound_to_initial_url() {
    let mock = MockCdp::new(None).await;
    let state = ChromeStorageState {
        local_storage: [("key".into(), "saved".into())].into(),
        ..Default::default()
    };
    mock.open(Some(&state)).await.close().await;
    let scripts = mock.calls("Page.addScriptToEvaluateOnNewDocument").await;
    let source = scripts[1]["params"]["source"].as_str().unwrap();
    assert!(source.contains("location.origin === \"https://example.test\""));
    assert_eq!(
        mock.calls("Page.removeScriptToEvaluateOnNewDocument")
            .await
            .len(),
        1
    );
}

#[tokio::test]
async fn clearing_user_scripts_removes_each_identifier_once() {
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.add_init_script("window.first = true").await.unwrap();
    tab.add_init_script("window.second = true").await.unwrap();
    tab.clear_init_scripts().await.unwrap();
    tab.clear_init_scripts().await.unwrap();
    let added = mock.calls("Page.addScriptToEvaluateOnNewDocument").await;
    let removed = mock.calls("Page.removeScriptToEvaluateOnNewDocument").await;
    assert_eq!(removed.len(), 2);
    for script in &added[1..] {
        let id = format!("script-{}", script["id"]);
        assert!(removed.iter().any(|req| req["params"]["identifier"] == id));
    }
    tab.close().await;
}

#[tokio::test]
async fn redirect_and_unmatched_completion_do_not_corrupt_in_flight_count() {
    let mut mock = MockCdp::new(None).await;
    let tab = mock
        .attach("", HttpPolicy::default(), vec![])
        .await
        .unwrap();
    mock.emit_and_sync(vec![
        request("redirect"),
        request("redirect"),
        request("other"),
        event(
            "main",
            "Network.loadingFinished",
            json!({"requestId": "unseen"}),
        ),
    ])
    .await;
    assert_eq!(tab.in_flight_count(), 2);
    mock.emit_and_sync(vec![
        event(
            "main",
            "Network.loadingFinished",
            json!({"requestId": "redirect"}),
        ),
        event(
            "main",
            "Network.loadingFailed",
            json!({"requestId": "other"}),
        ),
    ])
    .await;
    assert_eq!(tab.in_flight_count(), 0);
    tab.close().await;
}

#[tokio::test]
async fn incremental_device_metrics_preserve_mobile_and_dpr() {
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.emulate(&EmulateConfig {
        dpr: Some(2.5),
        is_mobile: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    tab.emulate(&EmulateConfig {
        viewport: Some((420, 800)),
        ..Default::default()
    })
    .await
    .unwrap();
    let calls = mock.calls("Emulation.setDeviceMetricsOverride").await;
    let params = &calls.last().unwrap()["params"];
    assert_eq!(params["deviceScaleFactor"], 2.5);
    assert_eq!(params["mobile"], true);
    assert_eq!(params["width"], 420);
    assert_eq!(params["height"], 800);
    tab.close().await;
}

#[tokio::test]
async fn incremental_network_emulation_preserves_offline_and_throttle() {
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.emulate(&EmulateConfig {
        offline: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    tab.emulate(&EmulateConfig {
        throttle: Some("slow-3g".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    tab.emulate(&EmulateConfig {
        offline: Some(false),
        ..Default::default()
    })
    .await
    .unwrap();
    let calls = mock.calls("Network.emulateNetworkConditions").await;
    assert_eq!(calls[1]["params"]["offline"], true);
    assert_eq!(calls[2]["params"]["offline"], false);
    assert_eq!(calls[2]["params"]["latency"], calls[1]["params"]["latency"]);
    assert_eq!(
        calls[2]["params"]["downloadThroughput"],
        calls[1]["params"]["downloadThroughput"]
    );
    tab.close().await;
}

#[tokio::test]
async fn history_and_har_redact_sensitive_headers() {
    let mut mock = MockCdp::new(None).await;
    let tab = mock
        .attach("", HttpPolicy::default(), vec![])
        .await
        .unwrap();
    mock.emit_and_sync(vec![event("main", "Network.requestWillBeSent", json!({"requestId": "r", "request": {
        "method": "GET", "url": "https://example.test/", "headers": {"Authorization": "synthetic-secret", "Accept": "text/plain"}
    }})), event("main", "Network.responseReceived", json!({"requestId": "r", "response": {
        "status": 200, "headers": {"sEt-CoOkIe": "synthetic-secret"}
    }}))]).await;
    for serialized in [json!(tab.network_history().await), tab.har_json().await] {
        let encoded = serialized.to_string();
        assert!(!encoded.contains("synthetic-secret"));
        assert!(encoded.contains("[REDACTED]"));
        assert!(encoded.contains("text/plain"));
    }
    tab.close().await;
}

#[test]
fn redaction_covers_all_sensitive_header_names_case_insensitively() {
    let headers: Vec<_> = [
        "AUTHORIZATION",
        "Cookie",
        "set-cookie",
        "Proxy-Authorization",
        "X-API-KEY",
        "Accept",
    ]
    .into_iter()
    .map(|name| (name.to_string(), "value".to_string()))
    .collect();
    let redacted = redact_headers(&headers);
    assert!(redacted[..5].iter().all(|(_, value)| value == "[REDACTED]"));
    assert_eq!(redacted[5], headers[5]);
}


#[tokio::test]
async fn media_and_ua_overrides_preserve_incremental_settings() {
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.emulate(&EmulateConfig {
        color_scheme:Some("dark".into()), locale:Some("fr-FR".into()),
        user_agent:Some("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/123.0.0.0".into()),
        ..Default::default()
    }).await.unwrap();
    tab.emulate(&EmulateConfig {
        prefers_contrast:Some("more".into()), media:Some("print".into()), ..Default::default()
    }).await.unwrap();
    let media = mock.calls("Emulation.setEmulatedMedia").await;
    assert_eq!(media[1]["params"],json!({"features":[
        {"name":"prefers-color-scheme","value":"dark"},{"name":"prefers-contrast","value":"more"}
    ],"media":"print"}));
    let ua = mock.calls("Emulation.setUserAgentOverride").await;
    assert_eq!(ua[0]["params"]["acceptLanguage"],"fr-FR");
    assert_eq!(ua[0]["params"]["platform"],"Win32");
    assert_eq!(ua[0]["params"]["userAgentMetadata"]["platform"],"Windows");
    tab.close().await;
}

#[tokio::test]
async fn emulation_rejection_is_reported_and_other_settings_apply() {
    let mock = MockCdp::new(Some("Emulation.setEmulatedMedia")).await;
    let mut tab = mock.open(None).await;
    let error = tab.emulate(&EmulateConfig {
        color_scheme: Some("dark".into()), timezone: Some("UTC".into()), ..Default::default()
    }).await.unwrap_err();
    assert!(error.to_string().contains("Emulation.setEmulatedMedia"));
    assert_eq!(mock.calls("Emulation.setTimezoneOverride").await[0]["params"]["timezoneId"], "UTC");
    tab.close().await;
}
