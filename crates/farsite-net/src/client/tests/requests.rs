use super::*;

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
    assert!(
        response
            .headers
            .iter()
            .any(|(name, value)| { name.eq_ignore_ascii_case("location") && value == "/new" })
    );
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
