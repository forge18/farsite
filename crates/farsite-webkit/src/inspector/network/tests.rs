//! Prevent route misses, incorrect hit counts and corrupted binary mock responses.
use super::*;

#[test]
fn rewritten_request_is_binary_safe_and_scopes_credentials() {
    let req = json!({"url":"https://a.test/old","method":"POST","headers":{"Authorization":"secret","X-Private":"private","Content-Length":"3"},"postData":"b2xk"});
    let mut rule = MockRule::new("*", 200, "text/plain", vec![]);
    rule.rewrite_url = Some("https://b.test/new".into());
    rule.rewrite_method = Some("PUT".into());
    rule.rewrite_post_data = Some("new".into());
    rule.extra_headers = vec![("X-Added".into(), "yes".into())];
    let (effective, params) = rewritten_request(
        &req,
        Some(&rule),
        &HttpPolicy::default(),
        Some(("https://a.test", "secret")),
    )
    .unwrap();
    assert_eq!(effective["url"], "https://b.test/new");
    assert_eq!(effective["method"], "PUT");
    assert_eq!(params["postData"], "bmV3");
    assert_eq!(request_body(&effective).as_deref(), Some(b"new".as_slice()));
    assert_eq!(effective["headers"], json!({"X-Added":"yes"}));
}

#[test]
fn response_matching_consumes_fallback_and_times_with_body() {
    let mut older =
        MockRule::new("*/api", 200, "text/plain", vec![]).with_stage(InterceptStage::Response);
    older.body_contains = Some("query".into());
    older.method = Some("POST".into());
    older.status_override = Some(200);
    older.times = Some(1);
    let mut fallback = older.clone();
    fallback.fallback = true;
    let mut routes = RouteInterceptor::from_rules(vec![older, fallback]);
    let req = json!({"method":"POST","postData":"cXVlcnk="});
    let rule = select_response(
        &mut routes,
        &req,
        "https://x.test/redirect",
        "https://x.test/api",
    )
    .unwrap();
    assert_eq!(mutate_response(&rule, 404, vec![], vec![]).status, 200);
    assert!(select_response(&mut routes, &req, "https://x.test/api", "").is_none());
    assert_eq!(routes.route_hits(None)["*/api"], 2);
}

#[test]
fn response_fulfillment_preserves_binary_and_status() {
    let mut rule = MockRule::new("*", 200, "application/octet-stream", vec![0, 255]);
    rule.status_override = None;
    let response = mutate_response(&rule, 404, vec![], vec![]);
    let body = fulfillment(
        response.status,
        &rule.content_type,
        &response.headers,
        &response.body,
    );
    assert_eq!(body["status"], 404);
    assert_eq!(body["content"], "AP8=");
    assert_eq!(body["base64Encoded"], true);
    assert_eq!(
        response_bytes(&json!({"body":body["content"],"base64Encoded":true})).unwrap(),
        vec![0, 255]
    );
}

#[tokio::test]
async fn strict_request_matching_preserves_mock_and_exhaustion() {
    let mut mock = MockRule::new("*/graphql", 200, "application/octet-stream", vec![0, 255])
        .with_method("POST");
    mock.body_contains = Some("GetUser".into());
    mock.times = Some(1);
    mock.strict_unmatched_abort = true;
    let page = super::super::test_support::test_page(RouteInterceptor::from_rules(vec![mock]));
    let rid = json!("request");
    let req = json!({"url":"https://a.test/graphql","method":"POST","postData":"R2V0VXNlcg=="});
    let (command, body) = page.request_command("target", &rid, &req).await;
    assert_eq!(command, "Network.interceptRequestWithResponse");
    assert_eq!(body["content"], "AP8=");
    assert_eq!(
        page.request_command("target", &rid, &req).await.0,
        "Network.interceptRequestWithError"
    );
    assert_eq!(
        page.state.lock().unwrap().settings.routes.route_hits(None)["*/graphql"],
        1
    );
}

#[test]
fn inspector_decodes_base64_post_data_into_request_history() {
    let page = super::super::test_support::test_page(RouteInterceptor::default());
    let gql = r#"{"operationName":"GetProfile","query":"query GetProfile { me }","variables":{"id":1}}"#;
    let b64 = base64::engine::general_purpose::STANDARD.encode(gql);
    page.network_event(
        "target",
        "Network.requestWillBeSent",
        &json!({"requestId":"r1","request":{"url":"https://x.test/graphql","method":"POST","postData":b64}}),
    );
    let state = page.state.lock().unwrap();
    assert_eq!(state.requests.get(&1).unwrap().request_body.as_deref(), Some(gql));
}

#[test]
fn binary_har_bodies_are_stored_with_real_response_headers() {
    let page = super::super::test_support::test_page(RouteInterceptor::default());
    page.network_event("target", "Network.requestWillBeSent", &json!({"requestId":"req","request":{"url":"https://x.test/file","method":"GET","headers":{"Accept":"*/*"}}}));
    page.network_event("target", "Network.responseReceived", &json!({"requestId":"req","response":{"status":200,"mimeType":"application/octet-stream","headers":{"X-Replay":"yes"}}}));
    let mut state = page.state.lock().unwrap();
    let entry = state.requests.get_mut(&1).unwrap();
    store_response_body(entry, &json!({"body":"AP8=","base64Encoded":true})).unwrap();
    let har = farsite_runtime::build_har_json("test", &[entry.clone().into_har_entry()]);
    let response = &har["log"]["entries"][0]["response"];
    assert_eq!(
        response["headers"],
        json!([{"name":"X-Replay","value":"yes"}])
    );
    assert_eq!(response["content"]["text"], "AP8=");
    assert_eq!(response["content"]["encoding"], "base64");
    assert_eq!(response["content"]["size"], 2);
}

#[tokio::test]
async fn loading_metrics_record_protocol_and_truncated_body_is_not_exported() {
    let page = super::super::test_support::test_page(RouteInterceptor::default());
    page.network_event(
        "target",
        "Network.requestWillBeSent",
        &json!({"requestId":"req","request":{"url":"https://x.test"}}),
    );
    {
        let mut state = page.state.lock().unwrap();
        let entry = state.requests.get_mut(&1).unwrap();
        assert_eq!(entry.http_version, "unknown");
        store_response_body(entry, &json!({"body":"partial","truncated":true})).unwrap();
    }
    page.network_event(
        "target",
        "Network.loadingFinished",
        &json!({"requestId":"req","metrics":{"protocol":"h2"}}),
    );
    let entry = page.state.lock().unwrap().requests[&1].clone();
    assert_eq!(entry.http_version, "h2");
    assert!(entry.truncated);
    assert!(entry.into_har_entry().body_text.is_none());
}

#[test]
fn json_patch_preserves_invalid_utf8_response_bytes() {
    let mut rule = MockRule::new("*", 200, "application/octet-stream", vec![]);
    rule.patch_json = Some(r#"{"new":true}"#.into());
    let original = vec![b'{', b'"', b'x', b'"', b':', b'"', 255, b'"', b'}'];
    let result = mutate_response(&rule, 201, vec![], original.clone());
    assert_eq!(result.body, original);
    assert_eq!(result.status, 201);
}

#[test]
fn repeated_redirect_and_failed_events_do_not_leak_in_flight_requests() {
    let page = super::super::test_support::test_page(RouteInterceptor::default());
    let req = json!({"requestId":"req","request":{"url":"https://x.test","method":"GET"}});
    page.network_event("target", "Network.requestWillBeSent", &req);
    page.network_event("target", "Network.requestWillBeSent", &req);
    assert_eq!(page.state.lock().unwrap().in_flight.len(), 1);
    page.network_event("target", "Network.loadingFailed", &req);
    page.network_event("target", "Network.loadingFailed", &req);
    assert!(page.state.lock().unwrap().in_flight.is_empty());
}

#[test]
fn body_dependent_response_routes_fetch_once_until_exhausted() {
    let mut rule = MockRule::new("*/final", 200, "text/plain", vec![])
        .with_stage(InterceptStage::Response)
        .with_action(InterceptAction::Continue);
    rule.times = Some(1);
    rule.status_override = Some(200);
    rule.extra_headers = vec![("X-Modified".into(), "yes".into())];
    let mut routes = RouteInterceptor::from_rules(vec![rule]);
    assert!(requires_upstream(&routes));
    let req = json!({"method":"GET"});
    let matched = select_response(
        &mut routes,
        &req,
        "https://x.test/final",
        "https://x.test/start",
    )
    .unwrap();
    let modified = mutate_response(
        &matched,
        404,
        vec![("X-Original".into(), "yes".into())],
        vec![0, 255],
    );
    assert_eq!(modified.status, 200);
    assert_eq!(modified.body, vec![0, 255]);
    assert_eq!(modified.headers.len(), 2);
    assert!(!requires_upstream(&routes));
}
