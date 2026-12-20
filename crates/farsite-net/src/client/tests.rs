use super::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_cookie_and_redirect_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let cookie_hdr = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                    .map(|l| l.split_once(':').map(|x| x.1.trim()).unwrap_or(""))
                    .unwrap_or("");

                let resp = match path {
                    "/set-cookie" => "HTTP/1.1 200 OK\r\nSet-Cookie: sid=alpha; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string(),
                    "/echo-cookie" => format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        cookie_hdr.len(),
                        cookie_hdr
                    ),
                    "/old" => "HTTP/1.1 302 Found\r\nLocation: /new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                    "/new" => "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 7\r\nConnection: close\r\n\r\narrived".to_string(),
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nmiss".to_string(),
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn isolated_cookie_jars_and_redirect_tracking() {
    let base = spawn_cookie_and_redirect_server().await;
    let session_a = NetClient::new().unwrap();
    let session_b = NetClient::new().unwrap();

    session_a.get(&format!("{base}/set-cookie")).await.unwrap();
    let a_cookie = session_a
        .get(&format!("{base}/echo-cookie"))
        .await
        .unwrap()
        .text();
    let b_cookie = session_b
        .get(&format!("{base}/echo-cookie"))
        .await
        .unwrap()
        .text();
    assert!(a_cookie.contains("sid=alpha"));
    assert!(
        b_cookie.is_empty(),
        "session B must not inherit session A cookies"
    );

    let redir = session_a.get(&format!("{base}/old")).await.unwrap();
    assert_eq!(redir.status, 200);
    assert_eq!(redir.final_url, format!("{base}/new"));
    assert_eq!(redir.text(), "arrived");
    let history = session_a.history();
    assert_eq!(history.len(), 4);
    assert_eq!(history[2].status, 302);
    assert_eq!(history[2].url, format!("{base}/old"));
    assert!(
        history[2]
            .headers
            .iter()
            .any(|(k, v)| k == "location" && v == "/new")
    );
    assert_eq!(history[3].id, redir.id);
}

#[tokio::test]
async fn single_hop_fetch_returns_redirect_without_following_it() {
    let base = spawn_cookie_and_redirect_server().await;
    let client = NetClient::new().unwrap();
    let response = client
        .fetch_single_hop("GET", &format!("{base}/old"), &[], None)
        .await
        .unwrap();

    assert_eq!(response.status, 302);
    assert!(response.headers.iter().any(|(name, value)| {
        name.eq_ignore_ascii_case("location") && value == "/new"
    }));
    assert_eq!(response.final_url, format!("{base}/old"));
    assert_eq!(client.history().len(), 1);
}

async fn assert_digest_retry(proxy: bool) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (status, challenge, header) = if proxy {
            (
                "407 Proxy Authentication Required",
                "Proxy-Authenticate",
                "proxy-authorization",
            )
        } else {
            ("401 Unauthorized", "WWW-Authenticate", "authorization")
        };
        for attempt in 0..2 {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            while !req.ends_with(b"\r\n\r\n") {
                req.push(stream.read_u8().await.unwrap());
            }
            let req = String::from_utf8(req).unwrap().to_ascii_lowercase();
            assert!(req.contains(&format!(
                "{header}: {}",
                if attempt == 0 { "basic" } else { "digest" }
            )));
            let resp = if attempt == 0 {
                format!(
                    "HTTP/1.1 {status}\r\n{challenge}: Digest realm=\"test\", nonce=\"123\", qop=\"auth\", algorithm=SHA-256\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
            } else {
                "HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into()
            };
            stream.write_all(resp.as_bytes()).await.unwrap();
        }
    });
    let config = if proxy {
        NetTransportConfig {
            proxy: Some(format!("http://example:example@{addr}")),
            ..Default::default()
        }
    } else {
        NetTransportConfig {
            http_auth: Some("example:example".into()),
            ..Default::default()
        }
    };
    let url = if proxy {
        "http://proxy.test/path".into()
    } else {
        format!("http://{addr}/path")
    };
    assert_eq!(
        NetClient::with_config(config)
            .unwrap()
            .get(&url)
            .await
            .unwrap()
            .status,
        200
    );
    server.await.unwrap();
}

#[tokio::test]
async fn digest_challenges_retry_origin_and_http_proxy_requests() {
    assert_digest_retry(false).await;
    assert_digest_retry(true).await;
}

#[tokio::test]
async fn preserved_post_redirect_checks_current_http_policy() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/start", listener.local_addr().unwrap());
    let client = NetClient::new().unwrap();
    let server_client = client.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = [0; 4096];
        let n = stream.read(&mut bytes).await.unwrap();
        assert!(String::from_utf8_lossy(&bytes[..n]).starts_with("POST "));
        server_client.set_policy(HttpPolicy {
            read_only_http: true,
            ..Default::default()
        });
        stream.write_all(b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /target\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
    });
    let result = client
        .fetch("POST", &url, &[], Some(b"data".to_vec()))
        .await;
    server.await.unwrap();
    assert!(
        matches!(result, Err(NetError::PolicyBlocked(reason)) if reason.contains("POST") && reason.contains("/target"))
    );
}

#[tokio::test]
async fn mock_interception_and_failed_request_tracking() {
    let client = NetClient::new().unwrap();
    client.add_mock(MockRule::new(
        "/api/items*",
        200,
        "application/json",
        b"{\"items\":[1,2,3]}".to_vec(),
    ));
    client.add_mock(MockRule::new(
        "/api/boom",
        500,
        "application/json",
        b"{\"err\":\"boom\"}".to_vec(),
    ));

    let ok = client
        .get("https://example.test/api/items?p=1")
        .await
        .unwrap();
    assert!(ok.mocked);
    assert_eq!(ok.status, 200);
    assert_eq!(ok.text(), "{\"items\":[1,2,3]}");

    let fail = client.get("https://example.test/api/boom").await.unwrap();
    assert_eq!(fail.status, 500);
    assert_eq!(client.failed_requests().len(), 1);
    let exchange = client.get_exchange(fail.id).unwrap();
    assert_eq!(exchange.status, 500);
    assert!(exchange.failed && !exchange.transport_failed);
}

// A partial body must still leave a diagnosable exchange with upstream headers.
async fn one_response(response: &'static [u8]) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            request.push(stream.read_u8().await.unwrap());
        }
        stream.write_all(response).await.unwrap();
    });
    format!("http://{addr}")
}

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
