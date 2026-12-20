//! Regression tests for target ownership, request policy, storage, and session configuration.
//! A mock CDP transport proves the effects without touching a real browser or credentials.

mod session_mock;

use farsite_cdp::{ChromeStorageState, redact_headers};
use farsite_net::MockRule;
use farsite_proto::{EmulateConfig, HttpPolicy, InterceptStage};
use serde_json::json;
use session_mock::{MockCdp, event, request};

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
        json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true})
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
    let tab = mock.open(Some(&state)).await;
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
    assert_eq!(
        removal[0]["id"].as_u64().unwrap(),
        navigate[0]["id"].as_u64().unwrap() + 1
    );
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
async fn pinch_dispatches_two_continuous_contacts() {
    use farsite_proto::TouchOp;
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.touch(&TouchOp::Pinch {
        x: 100.0,
        y: 80.0,
        start_distance: 20.0,
        end_distance: 60.0,
        steps: 2,
        angle_deg: 0.0,
    })
    .await
    .unwrap();
    let calls = mock.calls("Input.dispatchTouchEvent").await;
    assert_eq!(calls.len(), 6);
    for (i, call) in calls[..5].iter().enumerate() {
        let params = &call["params"];
        assert_eq!(
            params["type"],
            if i == 0 { "touchStart" } else { "touchMove" }
        );
        let points = params["touchPoints"].as_array().unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0]["id"], 1);
        assert_eq!(points[1]["id"], 2);
        assert_eq!(points[0]["x"], 90.0 - 5.0 * i as f64);
        assert_eq!(points[1]["x"], 110.0 + 5.0 * i as f64);
        assert_eq!(points[0]["y"], 80.0);
    }
    assert_eq!(
        calls[5]["params"],
        json!({"type":"touchEnd", "touchPoints":[]})
    );
    tab.close().await;
}

#[tokio::test]
async fn raw_mouse_tracks_position() {
    use farsite_proto::MouseOp;
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.mouse(&MouseOp::Move { x: 123.0, y: 456.0 })
        .await
        .unwrap();
    tab.mouse(&MouseOp::Down {
        button: "left".into(),
    })
    .await
    .unwrap();
    tab.mouse(&MouseOp::Wheel { dx: 0, dy: 20 }).await.unwrap();
    tab.mouse(&MouseOp::Up {
        button: "left".into(),
    })
    .await
    .unwrap();
    let calls = mock.calls("Input.dispatchMouseEvent").await;
    for call in calls {
        assert_eq!(call["params"]["x"], 123.0);
        assert_eq!(call["params"]["y"], 456.0);
    }
    tab.close().await;
}

#[tokio::test]
async fn raw_click_dispatches_button_count_and_modifiers() {
    use farsite_proto::MouseOp;
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.mouse(&MouseOp::Click {
        x: 45.0,
        y: 67.0,
        button: "right".into(),
        click_count: 2,
        modifiers: vec![
            "Alt".into(),
            "Control".into(),
            "Meta".into(),
            "Shift".into(),
        ],
    })
    .await
    .unwrap();
    let calls = mock.calls("Input.dispatchMouseEvent").await;
    let last = &calls.last().unwrap()["params"];
    assert_eq!(last["button"], "right");
    assert_eq!(last["modifiers"], 15);
    assert_eq!(last["clickCount"], 2);
    tab.close().await;
}

#[tokio::test]
async fn missing_frame_never_evaluates_in_main_document() {
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    let before = mock.calls("Runtime.evaluate").await.len();
    let err = tab.eval_in_frame(99, "document.title").await.unwrap_err();
    assert!(err.to_string().contains("Detached frame 99"));
    assert_eq!(mock.calls("Runtime.evaluate").await.len(), before);
    tab.close().await;
}

#[tokio::test]
async fn armed_file_chooser_uploads_to_the_opened_backend_node() {
    use farsite_proto::FileChooserOp;
    let mut mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Set {
            paths: vec!["fixture.txt".into()]
        })
        .await
        .unwrap()["armed"],
        true
    );
    mock.emit_and_sync(vec![event(
        "main",
        "Page.fileChooserOpened",
        json!({"backendNodeId":23}),
    )])
    .await;
    assert_eq!(
        mock.calls("DOM.setFileInputFiles").await[0]["params"],
        json!({"backendNodeId":23,"files":["fixture.txt"]})
    );
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Clear).await.unwrap()["armed"],
        false
    );
    let calls = mock.calls("Page.setInterceptFileChooserDialog").await;
    assert_eq!(calls[0]["params"]["enabled"], true);
    assert_eq!(calls[1]["params"]["enabled"], false);
    tab.close().await;
}
