//! Protect download ownership, binary response fidelity, and intercepted-request outcomes.

use farsite_net::MockRule;
use farsite_proto::{HttpPolicy, InterceptAction, InterceptStage};
use serde_json::{Value, json};
use super::session_mock::{MockCdp, event, request};

fn paused(id: &str, response: bool) -> Value {
    let mut params = json!({"requestId": id, "request": {"method": "POST", "url": "https://example.test/", "postData": "GetUser"}});
    if response {
        params["responseStatusCode"] = json!(200);
    }
    event("main", "Fetch.requestPaused", params)
}

#[tokio::test]
async fn completed_downloads_are_tab_scoped_and_drained() {
    let mut mock = MockCdp::new(None).await;
    let tab = mock.open(None).await;
    let config = mock.calls("Browser.setDownloadBehavior").await;
    let params = &config[0]["params"];
    assert_eq!(params["behavior"], "allowAndName");
    assert_eq!(params["browserContextId"], "owned-context");
    assert_eq!(params["eventsEnabled"], true);
    let dir = std::path::PathBuf::from(params["downloadPath"].as_str().unwrap());
    mock.emit_and_sync(vec![
        json!({"method":"Browser.downloadWillBegin","params":{"frameId":"target","guid":"one","url":"https://example.test/a","suggestedFilename":"a.bin"}}),
        json!({"method":"Browser.downloadWillBegin","params":{"frameId":"foreign","guid":"other","url":"https://example.test/b","suggestedFilename":"b.bin"}}),
        json!({"method":"Browser.downloadProgress","params":{"guid":"other","state":"completed","totalBytes":1,"receivedBytes":1}}),
        json!({"method":"Browser.downloadProgress","params":{"guid":"one","state":"completed","totalBytes":9,"receivedBytes":9}}),
        json!({"method":"Browser.downloadWillBegin","params":{"frameId":"target","guid":"canceled","suggestedFilename":"c.bin"}}),
        json!({"method":"Browser.downloadProgress","params":{"guid":"canceled","state":"canceled","totalBytes":9,"receivedBytes":2}}),
    ]).await;
    let downloads = tab.list_downloads().await;
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0].suggested_filename, "a.bin");
    assert_eq!(downloads[0].received_bytes, 9);
    assert_eq!(downloads[0].path, dir.join("one"));
    assert_eq!(tab.drain_downloads().await.len(), 1);
    assert!(tab.list_downloads().await.is_empty());
    tab.close().await;
    assert!(!dir.exists());
}

#[tokio::test]
async fn response_stage_aborts_without_fetching_body() {
    let mut mock = MockCdp::new(None).await;
    let rule = MockRule::new("*", 200, "", vec![])
        .with_action(InterceptAction::Abort)
        .with_stage(InterceptStage::Response);
    let tab = mock
        .attach("", HttpPolicy::default(), vec![rule])
        .await
        .unwrap();
    mock.emit(vec![paused("response", true)]).await;
    let call = mock.wait_for("Fetch.failRequest", "main").await;
    assert_eq!(
        call["params"],
        json!({"requestId":"response","errorReason":"Aborted"})
    );
    assert!(mock.calls("Fetch.getResponseBody").await.is_empty());
    tab.close().await;
}

#[tokio::test]
async fn response_stage_continue_preserves_body_and_overrides_headers_and_status() {
    let mut mock = MockCdp::new(None).await;
    let rule = MockRule::new("*", 201, "", vec![])
        .with_action(InterceptAction::Continue)
        .with_stage(InterceptStage::Response)
        .with_extra_headers(vec![("x-route".into(), "yes".into())]);
    let tab = mock
        .attach("", HttpPolicy::default(), vec![rule])
        .await
        .unwrap();
    mock.emit(vec![paused("response", true)]).await;
    let call = mock.wait_for("Fetch.continueResponse", "main").await;
    assert_eq!(call["params"]["responseCode"], 201);
    assert_eq!(
        call["params"]["responseHeaders"],
        json!([{"name":"x-route","value":"yes"}])
    );
    assert!(mock.calls("Fetch.getResponseBody").await.is_empty());
    assert!(mock.calls("Fetch.fulfillRequest").await.is_empty());
    tab.close().await;
}

#[tokio::test]
async fn binary_fulfill_respects_body_filter_fallback_and_times() {
    let mut mock = MockCdp::new(None).await;
    let mut rule =
        MockRule::new("*", 200, "application/octet-stream", vec![0, 255, 128]).with_method("POST");
    rule.status_override = Some(201);
    rule.times = Some(1);
    rule.body_contains = Some("GetUser".into());
    rule.strict_unmatched_abort = true;
    let mut fallback = rule.clone();
    fallback.fallback = true;
    let tab = mock
        .attach("", HttpPolicy::default(), vec![rule, fallback])
        .await
        .unwrap();
    mock.emit(vec![paused("first", false)]).await;
    let call = mock.wait_for("Fetch.fulfillRequest", "main").await;
    assert_eq!(call["params"]["body"], "AP+A");
    assert_eq!(call["params"]["responseCode"], 201);
    mock.emit(vec![paused("second", false)]).await;
    let call = mock.wait_for("Fetch.failRequest", "main").await;
    assert_eq!(call["params"]["errorReason"], "BlockedByClient");
    assert_eq!(tab.route_hits(None).await["*"], 2);
    assert!(
        mock.calls("Network.emulateNetworkConditions")
            .await
            .is_empty()
    );
    tab.close().await;
}

#[tokio::test]
async fn request_continue_rewrites_url_method_and_base64_post_data() {
    let mut mock = MockCdp::new(None).await;
    let mut rule = MockRule::new("*", 200, "", vec![]).with_action(InterceptAction::Continue);
    rule.rewrite_url = Some("/new".into());
    rule.rewrite_method = Some("PUT".into());
    rule.rewrite_post_data = Some("é".into());
    let tab = mock
        .attach("", HttpPolicy::default(), vec![rule])
        .await
        .unwrap();
    mock.emit(vec![paused("rewrite", false)]).await;
    let call = mock.wait_for("Fetch.continueRequest", "main").await;
    assert_eq!(call["params"]["url"], "https://example.test/new");
    assert_eq!(call["params"]["method"], "PUT");
    assert_eq!(call["params"]["postData"], "w6k=");
    tab.close().await;
}

#[tokio::test]
async fn har_contains_real_bodies_headers_and_loading_failure_status() {
    let mut mock = MockCdp::new(None).await;
    let tab = mock.open(None).await;
    let mut binary = request("binary");
    binary["params"]["request"]["headers"] = json!({"Accept":"application/octet-stream"});
    mock.emit_and_sync(vec![
        binary,
        request("text"),
        request("failed"),
        event("main","Network.responseReceived",json!({"requestId":"binary","response":{"status":200,"headers":{"Content-Type":"application/octet-stream"}}})),
        event("main","Network.responseReceived",json!({"requestId":"failed","response":{"status":200}})),
        event("main","Network.loadingFinished",json!({"requestId":"binary"})),
        event("main","Network.loadingFinished",json!({"requestId":"text"})),
        event("main","Network.loadingFailed",json!({"requestId":"failed"})),
    ]).await;
    let har = tab.export_har().await;
    let entries = har["log"]["entries"].as_array().unwrap();
    assert_eq!(entries[0]["response"]["content"]["encoding"], "base64");
    assert_eq!(entries[0]["response"]["content"]["text"], "AP+A");
    assert_eq!(
        entries[0]["response"]["headers"][0]["value"],
        "application/octet-stream"
    );
    assert_eq!(
        entries[0]["request"]["headers"][0]["value"],
        "application/octet-stream"
    );
    assert_eq!(entries[1]["response"]["content"]["text"], "hello");
    assert_eq!(entries[2]["response"]["status"], 0);
    assert!(tab.network_history().await[2].transport_failed);
    assert_eq!(tab.get_response_body_encoded(1).await.unwrap(), json!({"body":"AP+A","base64Encoded":true}));
    assert!(tab.get_response_body(1).await.is_err());
    tab.close().await;
}

#[tokio::test]
async fn redirect_hops_remain_distinct_and_http_status_is_not_transport_failure() {
    let mut mock = MockCdp::new(None).await;
    let tab = mock.open(None).await;
    let mut redirect = request("same");
    redirect["params"]["redirectResponse"] = json!({"status":302,"headers":{"Location":"/next"}});
    redirect["params"]["request"]["url"] = json!("https://example.test/next");
    mock.emit_and_sync(vec![
        request("same"), redirect,
        event("main","Network.responseReceived",json!({"requestId":"same","response":{"status":404}})),
        event("main","Network.loadingFinished",json!({"requestId":"same"})),
        event("main","Network.webSocketCreated",json!({"requestId":"ws","url":"wss://example.test/"})),
        event("main","Network.webSocketFrameReceived",json!({"requestId":"ws","response":{"opcode":1,"payloadData":"hello"}})),
    ]).await;
    let entries = tab.network_history().await;
    assert_eq!(entries.len(), 2);
    assert_ne!(entries[0].id, entries[1].id);
    assert_eq!(entries[0].status, 302);
    assert!(entries[0].redirected);
    assert!(tab.get_response_body(entries[0].id).await.is_err());
    assert_eq!(entries[1].status, 404);
    assert!(!entries[1].transport_failed);
    assert_eq!(tab.diagnostics().await["websocket_events"][1]["params"]["response"]["payloadData"], "hello");
    tab.close().await;
}

#[tokio::test]
async fn failed_fetch_resolution_falls_back_to_abort() {
    let mut mock = MockCdp::new(Some("Fetch.continueResponse")).await;
    let rule = MockRule::new("*", 200, "", vec![])
        .with_stage(InterceptStage::Response).with_action(InterceptAction::Continue);
    let tab = mock.attach("", HttpPolicy::default(), vec![rule]).await.unwrap();
    mock.emit(vec![paused("response", true)]).await;
    let call = mock.wait_for("Fetch.failRequest", "main").await;
    assert_eq!(call["params"]["requestId"], "response");
    assert!(tab.diagnostics().await["network_errors"].to_string().contains("Fetch.continueResponse"));
    tab.close().await;
}

#[tokio::test]
async fn basic_auth_is_origin_scoped_and_retries_are_canceled() {
    let mut mock = MockCdp::new(None).await;
    let tab = mock.open(None).await;
    tab.set_extra_headers(&[("Authorization".into(), "Basic dTpw".into())]).await.unwrap();
    let challenge = |origin: &str, id: &str| event("main", "Fetch.authRequired", json!({
        "requestId":id,"request":{"url":origin},
        "authChallenge":{"source":"Server","origin":origin,"scheme":"basic"}
    }));
    mock.emit(vec![challenge("https://example.test","one"),challenge("https://example.test","one"),
        challenge("https://foreign.test","two")]).await;
    let first = mock.wait_for("Fetch.continueWithAuth","main").await;
    assert_eq!(first["params"]["authChallengeResponse"],json!({"response":"ProvideCredentials","username":"u","password":"p"}));
    let retry = mock.wait_for("Fetch.continueWithAuth","main").await;
    assert_eq!(retry["params"]["authChallengeResponse"]["response"],"CancelAuth");
    let foreign = mock.wait_for("Fetch.continueWithAuth","main").await;
    assert_eq!(foreign["params"]["authChallengeResponse"],json!({"response":"Default"}));
    tab.close().await;
}
