use super::*;

#[test]
fn url_globs_are_anchored_and_single_stars_stay_within_segments() {
    let url = "https://x.test/api/a/b";
    assert!(!wildcard_url_match("https://x.test/api/*", url));
    assert!(wildcard_url_match("https://x.test/api/**", url));
    assert!(!wildcard_url_match("x.test/api/**", url));
    assert!(!wildcard_url_match("https://x.test/api/**/c", url));
    assert!(wildcard_url_match("https://x.test/*/a/*", url));
    assert!(MockRule::new("*/api/*", 200, "", vec![]).matches("https://x.test/api/a"));
    assert!(!MockRule::new("/api/*", 200, "", vec![]).matches(url));
    assert!(MockRule::new("*", 200, "", vec![]).matches(url));
}

#[tokio::test]
async fn fallback_rewrites_are_visible_to_later_rules_and_capture() {
    let client = NetClient::new().unwrap();
    let mut terminal = MockRule::new("/target", 201, "text/plain", b"matched").with_method("POST");
    terminal.body_contains = Some("rewritten".into());
    let mut first = MockRule::new("/start", 200, "", vec![]);
    first.fallback = true;
    first.rewrite_method = Some("POST".into());
    first.rewrite_post_data = Some("rewritten".into());
    first.rewrite_url = Some("/target".into());
    first.extra_headers = vec![("X-Route".into(), "first".into())];
    client.add_mock(terminal);
    client.add_mock(first);
    let response = client.get("https://x.test/start").await.unwrap();
    assert_eq!(response.status, 201);
    assert_eq!(response.final_url, "https://x.test/target");
    let exchange = client.get_exchange(response.id).unwrap();
    assert_eq!(exchange.method, "POST");
    assert_eq!(exchange.request_body.as_deref(), Some("rewritten"));
    assert_eq!(
        exchange.request_headers,
        vec![("X-Route".into(), "first".into())]
    );
    assert!(!response.headers.iter().any(|(k, _)| k == "X-Route"));
    assert_eq!(client.route_hits(None)["/start"], 1);
    assert_eq!(client.route_hits(None)["/target"], 1);
}

#[tokio::test]
async fn mocked_cookies_and_explicit_mime_are_applied() {
    let base = spawn_cookie_and_redirect_server().await;
    let client = NetClient::new().unwrap();
    client.add_mock(
        MockRule::new("/mock", 200, "text/plain", b"ok").with_extra_headers(vec![
            ("Content-Type".into(), "application/json".into()),
            ("Set-Cookie".into(), "first=one; Path=/".into()),
            ("set-cookie".into(), "second=two; Path=/".into()),
        ]),
    );
    let mocked = client.get(&format!("{base}/mock")).await.unwrap();
    assert_eq!(mocked.content_type.as_deref(), Some("application/json"));
    assert_eq!(
        mocked
            .headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            .count(),
        1
    );
    assert_eq!(
        client.get_exchange(mocked.id).unwrap().content_type,
        mocked.content_type
    );
    let cookies = client
        .get(&format!("{base}/echo-cookie"))
        .await
        .unwrap()
        .text();
    assert!(cookies.contains("first=one") && cookies.contains("second=two"));
}

#[tokio::test]
async fn response_stage_continue_rewrites_mime_and_status() {
    let url = one_response(b"HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 3\r\nConnection: close\r\n\r\nold").await;
    let client = NetClient::new().unwrap();
    let mut rule = MockRule::new("*", 200, "", vec![])
        .with_stage(InterceptStage::Response)
        .with_action(InterceptAction::Continue)
        .with_replace_body(Some("new".into()))
        .with_extra_headers(vec![("CONTENT-TYPE".into(), "application/json".into())]);
    rule.status_override = Some(200);
    client.add_mock(rule);
    let result = client.get(&url).await.unwrap();
    assert_eq!((result.status, result.text().as_str()), (200, "new"));
    assert_eq!(result.content_type.as_deref(), Some("application/json"));
    let exchange = client.get_exchange(result.id).unwrap();
    assert!(!exchange.failed && !exchange.transport_failed);
    assert_eq!(exchange.content_type, result.content_type);
}

#[tokio::test]
async fn response_stage_fulfill_replaces_upstream_headers_and_body() {
    let url = one_response(b"HTTP/1.1 404 Not Found\r\nX-Upstream: old\r\nContent-Length: 3\r\nConnection: close\r\n\r\nold").await;
    let client = NetClient::new().unwrap();
    client.add_mock(
        MockRule::new("*", 202, "text/plain", b"replacement").with_stage(InterceptStage::Response),
    );
    let result = client.get(&url).await.unwrap();
    assert!(result.mocked);
    assert_eq!(
        (result.status, result.text().as_str()),
        (202, "replacement")
    );
    assert!(!result.headers.iter().any(|(k, _)| k == "x-upstream"));
}

#[tokio::test]
async fn response_stage_abort_records_transport_failure() {
    let url =
        one_response(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    let client = NetClient::new().unwrap();
    client.add_mock(
        MockRule::new("*", 0, "", vec![])
            .with_stage(InterceptStage::Response)
            .with_action(InterceptAction::Abort),
    );
    assert!(matches!(client.get(&url).await, Err(NetError::Offline(_))));
    let exchange = client.failed_requests().pop().unwrap();
    assert_eq!(exchange.status, 0);
    assert!(exchange.failed && exchange.transport_failed);
}

#[tokio::test]
async fn body_read_failure_keeps_received_status_and_headers() {
    let url = one_response(b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 120\r\nConnection: close\r\n\r\nshort").await;
    let client = NetClient::new().unwrap();
    assert!(matches!(
        client.get(&url).await,
        Err(NetError::Transport(_))
    ));
    let exchange = client.failed_requests().pop().unwrap();
    assert_eq!(exchange.status, 200);
    assert_eq!(exchange.content_type.as_deref(), Some("text/plain"));
    assert!(exchange.failed && exchange.transport_failed);
    assert_eq!(client.in_flight_count(), 0);
}

#[tokio::test]
async fn history_reports_eviction_and_preserves_legacy_deserialization() {
    let client = NetClient::new().unwrap();
    client.add_mock(MockRule::new("*", 200, "", vec![]));
    for _ in 0..MAX_HISTORY_ENTRIES + 2 {
        client.get("https://x.test/").await.unwrap();
    }
    assert_eq!(
        client.history_stats(),
        (MAX_HISTORY_ENTRIES, MAX_HISTORY_ENTRIES, 2)
    );
    assert!(client.get_exchange(1).is_none());
    let exchange = client.get_exchange(3).unwrap();
    let mut json = serde_json::to_value(exchange).unwrap();
    json.as_object_mut().unwrap().remove("transport_failed");
    assert!(
        !serde_json::from_value::<CapturedExchange>(json)
            .unwrap()
            .transport_failed
    );
}

#[tokio::test]
async fn response_stage_invalid_patch_is_reported_to_the_caller() {
    let url =
        one_response(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
    let client = NetClient::new().unwrap();
    client.add_mock(
        MockRule::new("*", 200, "", vec![])
            .with_stage(InterceptStage::Response)
            .with_action(InterceptAction::Continue)
            .with_patch_json(Some("invalid json".into())),
    );
    assert!(
        matches!(client.get(&url).await, Err(NetError::Interception(reason)) if reason.contains("invalid patch JSON"))
    );
    assert!(client.failed_requests()[0].transport_failed);
}
