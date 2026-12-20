//! Protect binary response bytes, routing and browser events from loss at the BiDi boundary.

use farsite_net::MockRule;
use farsite_proto::{HttpPolicy, InterceptAction, InterceptStage};
use serde_json::{Value, json};
use super::support::{self, MockBrowser, URL, request};

#[tokio::test]
async fn binary_fulfillment_uses_base64_bytes_and_har() {
    let mock = MockBrowser::new(false).await;
    let rule = MockRule::new("/bytes", 200, "application/octet-stream", vec![0, 255]);
    let tab = mock.open(HttpPolicy::default(), vec![rule], None, &[]).await;
    mock.emit(vec![request("root", "bin", "GET", &format!("{URL}bytes"))]).await;
    let provided = mock.wait_for_request_action("network.provideResponse", "bin").await;
    assert_eq!(provided["body"], json!({"type":"base64","value":"AP8="}));
    mock.emit(vec![event("network.responseCompleted", json!({
        "context":"root", "request":{"request":"bin"}, "response":{
            "status":200, "mimeType":"application/octet-stream", "protocol":"http/2",
            "headers":[{"name":"Content-Type","value":{"type":"string","value":"application/octet-stream"}}]
        }
    })), request("root", "barrier", "GET", URL)]).await;
    mock.wait_for_request_action("network.continueRequest", "barrier").await;
    assert!(mock.params("network.getData").await.iter().any(|p| p["request"] == "bin" && p["dataType"] == "response"));
    let har = tab.export_har().await;
    let response = &har["log"]["entries"][0]["response"];
    assert_eq!(response["content"]["text"], "AP8=");
    assert_eq!(response["content"]["encoding"], "base64");
    assert_eq!(response["headers"][0]["value"], "application/octet-stream");
    tab.close().await;
}

#[tokio::test]
async fn native_console_and_javascript_errors_are_recorded() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(support::read_only(), vec![], None, &[]).await;
    mock.emit(vec![
        event("log.entryAdded", json!({"type":"console","source":{"context":"root"},"level":"warn","text":"browser warning"})),
        event("log.entryAdded", json!({"type":"javascript","source":{"context":"root"},"level":"error","text":"uncaught error"})),
        event("log.entryAdded", json!({"type":"console","source":{"context":"other"},"level":"error","text":"foreign"})),
        request("root", "barrier", "GET", URL)
    ]).await;
    mock.wait_for_request_action("network.continueRequest", "barrier").await;
    let logs = tab.diagnostics().await;
    assert_eq!(logs["console"].as_array().unwrap().len(), 2);
    assert_eq!(logs["console"][0]["message"], "browser warning");
    assert_eq!(logs["js_errors"], json!(["uncaught error"]));
    tab.close().await;
}

#[tokio::test]
async fn worker_realms_are_tracked_evaluated_and_removed() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(support::read_only(), vec![], None, &[]).await;
    mock.emit(vec![
        event("script.realmCreated", json!({"type":"window","context":"root","realm":"window"})),
        event("script.realmCreated", json!({"type":"dedicated-worker","owners":["window"],"realm":"worker","origin":URL})),
        event("script.realmCreated", json!({"type":"shared-worker","context":"root","realm":"shared"})),
        event("script.realmCreated", json!({"type":"dedicated-worker","owners":["foreign"],"realm":"foreign"})),
        event("log.entryAdded", json!({"type":"console","source":{"realm":"worker"},"level":"info","text":"worker log"})),
        request("root", "barrier", "GET", URL)
    ]).await;
    mock.wait_for_request_action("network.continueRequest", "barrier").await;
    assert_eq!(tab.list_workers().await.len(), 2);
    assert_eq!(tab.eval_in_worker("worker", "self.name").await.unwrap(), "ok");
    assert_eq!(mock.params("script.evaluate").await.last().unwrap()["target"], json!({"realm":"worker"}));
    assert_eq!(tab.diagnostics().await["console"][0]["message"], "worker log");
    mock.emit(vec![event("script.realmDestroyed", json!({"realm":"worker"})), request("root", "gone", "GET", URL)]).await;
    mock.wait_for_request_action("network.continueRequest", "gone").await;
    assert_eq!(tab.list_workers().await.len(), 1);
    assert!(tab.eval_in_worker("worker", "self.name").await.is_err());
    tab.close().await;
}

#[tokio::test]
async fn raw_bidi_passes_method_parameters_and_result_through() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    let params = json!({"expression":"1+1","target":{"context":"root"},"awaitPromise":false});
    let result = tab.raw_bidi("script.evaluate", params.clone()).await.unwrap();
    assert_eq!(mock.params("script.evaluate").await.last(), Some(&params));
    assert_eq!(result["result"]["value"], "ok");
    tab.close().await;
}

#[tokio::test]
async fn request_rule_combines_body_method_limit_rewrite_fallback_and_strict_abort() {
    let mock = MockBrowser::new(false).await;
    let mut rule = MockRule::new("/graphql", 200, "", vec![]).with_method("POST").with_action(InterceptAction::Continue);
    rule.body_contains = Some("GetUser".into());
    rule.rewrite_url = Some("/rewritten".into());
    rule.rewrite_method = Some("PUT".into());
    rule.rewrite_post_data = Some("changed".into());
    rule.times = Some(1);
    rule.strict_unmatched_abort = true;
    let mut fallback = MockRule::new("*", 200, "", vec![]);
    fallback.fallback = true;
    let tab = mock.open(HttpPolicy::default(), vec![rule, fallback], None, &[]).await;
    let mut hit = request("root", "hit", "POST", &format!("{URL}graphql"));
    hit["params"]["request"]["bodySize"] = json!(7);
    let mut exhausted = hit.clone();
    exhausted["params"]["request"]["request"] = json!("exhausted");
    exhausted["params"]["request"]["body"] = json!({"type":"string","value":"GetUser"});
    mock.emit(vec![hit, exhausted]).await;
    let continued = mock.wait_for_request_action("network.continueRequest", "hit").await;
    assert_eq!(continued["url"], format!("{URL}rewritten"));
    assert_eq!(continued["method"], "PUT");
    assert_eq!(continued["body"]["value"], "changed");
    mock.wait_for_request_action("network.failRequest", "exhausted").await;
    assert_eq!(tab.route_hits(None).await["*"], 2);
    assert_eq!(tab.route_hits(None).await["/graphql"], 1);
    tab.close().await;
}

#[tokio::test]
async fn response_rules_install_native_intercept_and_apply_status_override() {
    let mock = MockBrowser::new(false).await;
    let mut rule = MockRule::new("/api", 200, "", vec![]).with_stage(InterceptStage::Response);
    rule.status_override = Some(200);
    rule.times = Some(1);
    let tab = mock.open(HttpPolicy::default(), vec![rule], None, &[]).await;
    assert!(mock.params("network.addIntercept").await.iter().any(|p| p["phases"] == json!(["responseStarted"])));
    let response = |id: &str| event("network.responseStarted", json!({
        "context":"root", "isBlocked":true, "intercepts":["intercept-response"], "request":{"request":id,"method":"GET","url":format!("{URL}api")},
        "response":{"status":404,"headers":[]}
    }));
    mock.emit(vec![response("first"), response("second")]).await;
    assert_eq!(mock.wait_for_request_action("network.continueResponse", "first").await["statusCode"], 200);
    assert!(mock.wait_for_request_action("network.continueResponse", "second").await.get("statusCode").is_none());
    tab.close().await;
}

fn event(method: &str, params: Value) -> Value {
    json!({"type":"event","method":method,"params":params})
}

#[tokio::test]
async fn download_end_updates_the_record_and_drain_is_incremental() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(support::read_only(), vec![], None, &[]).await;
    mock.emit(vec![
        event("browsingContext.downloadWillBegin", json!({"context":"root","download":"dl","url":URL,"suggestedFilename":"sample.txt"})),
        event("browsingContext.downloadEnd", json!({"context":"root","download":"dl","status":"complete","filepath":"sample.txt"})),
        request("root", "barrier", "GET", URL)
    ]).await;
    mock.wait_for_request_action("network.continueRequest", "barrier").await;
    let downloads = tab.drain_downloads().await;
    assert_eq!(downloads.len(), 1);
    assert_eq!(downloads[0]["status"], "complete");
    assert_eq!(downloads[0]["suggestedFilename"], "sample.txt");
    assert!(tab.drain_downloads().await.is_empty());
    assert_eq!(tab.list_downloads().await, downloads);
    tab.close().await;
}

#[tokio::test]
async fn cookies_for_url_include_live_http_only_cookies_and_respect_secure_host() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    assert_eq!(tab.cookies_for_url(URL).await.unwrap(), vec![("sid".into(), "example".into())]);
    assert!(tab.cookies_for_url("http://app.example.test/").await.unwrap().is_empty());
    assert!(tab.cookies_for_url("https://other.example.test/").await.unwrap().is_empty());
    tab.close().await;
}

#[tokio::test]
async fn response_replacement_uses_provide_response_at_native_stage() {
    let mock = MockBrowser::new(false).await;
    let rule = MockRule::new("/api", 200, "", vec![]).with_stage(InterceptStage::Response)
        .with_patch_json(Some(r#"{"b":2}"#.into()));
    let tab = mock.open(HttpPolicy::default(), vec![rule], None, &[]).await;
    mock.emit(vec![event("network.responseStarted", json!({
        "context":"root", "isBlocked":true, "intercepts":["intercept-response"], "request":{"request":"response","method":"GET","url":format!("{URL}api")},
        "response":{"status":202,"headers":[{"name":"Content-Type","value":{"type":"string","value":"application/json"}}]}
    }))]).await;
    let params = mock.wait_for_request_action("network.provideResponse", "response").await;
    assert_eq!(params["statusCode"], 202);
    let body: Value = serde_json::from_str(params["body"]["value"].as_str().unwrap()).unwrap();
    assert_eq!(body, json!({"a":1,"b":2}));
    tab.close().await;
}

#[tokio::test]
async fn failed_request_is_reported_even_without_a_before_request_event() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(support::read_only(), vec![], None, &[]).await;
    mock.emit(vec![event("network.fetchError", json!({
        "context":"root","request":{"request":"failed","method":"GET","url":URL},
        "errorText":"network abort"
    })), request("root", "barrier", "GET", URL)]).await;
    mock.wait_for_request_action("network.continueRequest", "barrier").await;
    let failures = tab.diagnostics().await["failed_requests"].clone();
    assert_eq!(failures[0]["status"], 0);
    assert_eq!(failures[0]["error"], "network abort");
    tab.close().await;
}

#[tokio::test]
async fn initial_cookie_errors_fail_open_before_navigation() {
    let mock = MockBrowser::new(false).await;
    let mut cookie = support::cookie();
    cookie["name"] = json!("reject");
    let state = farsite_bidi::FirefoxStorageState { cookies: vec![cookie], ..Default::default() };
    let result = farsite_bidi::FirefoxTab::open(
        mock.bidi.clone(), 1, URL, support::VIEWPORT, false,
        HttpPolicy::default(), vec![], Some(&state)
    ).await;
    assert!(matches!(result, Err(farsite_bidi::BidiError::Protocol { error, .. }) if error == "invalid argument"));
    assert!(mock.params("browsingContext.navigate").await.is_empty());
}

#[tokio::test]
async fn multi_origin_restore_keeps_unvisited_preload_and_records_pagehide_state() {
    let mock = MockBrowser::new(false).await;
    let state = serde_json::from_value(json!({"origins":[
        {"origin":"https://app.example.test","local_storage":{"a":"1"}},
        {"origin":"https://other.example.test","session_storage":{"b":"2"},"indexed_db":[{"name":"db","version":1,"stores":[]}]}
    ]})).unwrap();
    let tab = mock.open(support::read_only(), vec![], Some(&state), &[]).await;
    let preloads = mock.params("script.addPreloadScript").await;
    assert!(preloads.iter().any(|p| p["functionDeclaration"].as_str().unwrap_or("").contains("https://other.example.test")
        && p["functionDeclaration"].as_str().unwrap_or("").contains("__farsiteRestoreIndexedDb")));
    assert_eq!(mock.params("script.removePreloadScript").await.len(), 1);
    mock.emit(vec![
        event("script.realmCreated", json!({"type":"window","context":"root","realm":"previous","origin":"https://other.example.test"})),
        event("script.message", json!({"channel":"farsite.storage:root","source":{"context":"root","realm":"previous"},"data":{
        "type":"string","value":json!({"origin":"https://other.example.test","local_storage":{"changed":"yes"}}).to_string()
    }})),request("root","barrier","GET",URL)]).await;
    mock.wait_for_request_action("network.continueRequest", "barrier").await;
    let exported = tab.export_storage_state().await.unwrap();
    let other = exported.origins.iter().find(|o| o.origin == "https://other.example.test").unwrap();
    assert_eq!(other.local_storage["changed"], "yes");
    assert_eq!(other.indexed_db[0].name, "db");
    tab.close().await;
}

#[tokio::test]
async fn response_body_never_substitutes_current_document() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(support::read_only(), vec![], None, &[]).await;
    mock.emit(vec![request("root","missing","GET",URL)]).await;
    mock.wait_for_request_action("network.continueRequest","missing").await;
    let entry = tab.network_history().await.into_iter().find(|entry| entry.request_id == "missing").unwrap();
    assert!(tab.get_response_body(entry.id).await.is_err());
    tab.close().await;
}

#[tokio::test]
async fn owned_worker_realm_requests_are_recorded_and_foreign_realms_are_ignored() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(support::read_only(), vec![], None, &[]).await;
    mock.emit(vec![
        event("script.realmCreated",json!({"realm":"window","type":"window","context":"root","origin":URL})),
        event("script.realmCreated",json!({"realm":"worker","type":"dedicated-worker","owners":["window"],"origin":URL})),
        event("network.beforeRequestSent",json!({"context":null,"realm":"worker","request":{"request":"owned","url":URL}})),
        event("network.beforeRequestSent",json!({"context":null,"realm":"foreign","request":{"request":"foreign","url":URL}})),
        request("root","barrier","GET",URL)
    ]).await;
    mock.wait_for_request_action("network.continueRequest","barrier").await;
    let history = tab.network_history().await;
    assert!(history.iter().any(|entry| entry.request_id == "owned"));
    assert!(!history.iter().any(|entry| entry.request_id == "foreign"));
    tab.close().await;
}

#[tokio::test]
async fn auth_intercept_scopes_credentials_and_cancels_repeated_challenges() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    tab.set_extra_headers(&[("Authorization".into(),"Basic dTpw".into())]).await.unwrap();
    assert!(mock.params("network.addIntercept").await.iter().any(|p| p["phases"] == json!(["authRequired"])));
    let challenge = |id: &str, url: &str| event("network.authRequired",json!({
        "context":"root","isBlocked":true,"request":{"request":id,"url":url},"response":{"status":401}
    }));
    mock.emit(vec![challenge("one",URL),challenge("one",URL),challenge("two","https://foreign.test/"),
        request("root","barrier","GET",URL)]).await;
    mock.wait_for_request_action("network.continueRequest","barrier").await;
    let calls = mock.params("network.continueWithAuth").await;
    assert_eq!(calls[0]["credentials"],json!({"type":"password","username":"u","password":"p"}));
    assert_eq!(calls[1]["action"],"cancel");
    assert_eq!(calls[2]["action"],"default");
    assert!(calls[2].get("credentials").is_none());
    tab.close().await;
}

#[tokio::test]
async fn unavailable_request_bytes_are_visible_in_history_diagnostics() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(support::read_only(), vec![], None, &[]).await;
    let mut large = request("root","large","POST",URL);
    large["params"]["request"]["bodySize"] = json!(400000);
    mock.emit(vec![large]).await;
    mock.wait_for_request_action("network.failRequest","large").await;
    let entries = tab.network_history().await;
    assert!(entries[0].request_body.is_none());
    assert!(entries[0].request_body_error.as_deref().unwrap().contains("truncated"));
    assert!(tab.diagnostics().await["network_errors"].to_string().contains("400000"));
    tab.close().await;
}
