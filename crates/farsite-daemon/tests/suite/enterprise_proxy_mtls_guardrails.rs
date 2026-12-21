//! Regression coverage for browser mTLS and HTTP policy boundaries.

use farsite_daemon::mtls_proxy::{connect_target_matches_cert, origin_matches_cert, start_browser_mtls_proxy};
use farsite_proto::{ClientCertificate, HttpPolicy};
use crate::common::{req, standalone_daemon};
use farsite_proto::{DiagnosticCode, EngineKind, IpcCommand, IpcResponse, RequestOptions};
use farsite_testkit::{TestSandbox, start_route_server, RouteResponse};

fn certificate(origin: &str) -> ClientCertificate {
    ClientCertificate { origin: origin.into(), ..ClientCertificate::default() }
}

#[test]
fn client_certificate_is_pinned_to_https_origin_and_port() {
    let cert = certificate("https://api.example.test:8443");
    assert!(origin_matches_cert("https://API.example.test:8443/path", &cert));
    assert!(connect_target_matches_cert("api.example.test:8443", &cert));
    assert!(!origin_matches_cert("http://api.example.test:8443/", &cert));
    assert!(!connect_target_matches_cert("api.example.test:443", &cert));
    assert!(!connect_target_matches_cert("user@api.example.test:8443", &cert));
}

#[tokio::test]
async fn browser_mtls_rejects_an_explicit_proxy_before_starting_transport() {
    let cert = certificate("https://api.example.test");
    let result = start_browser_mtls_proxy(
        Some("http://proxy.example.test:8080"),
        &[cert],
        false,
        &HttpPolicy::default(),
    ).await;
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("explicit and certificate proxies cannot be combined"),
    };
    assert_eq!(error.code, farsite_proto::DiagnosticCode::InvalidQuery);
    assert!(error.message.contains("cannot currently combine"));
}

#[test]
fn http_policy_allows_listed_origin_and_blocks_other_origins_and_writes() {
    let policy = HttpPolicy {
        allow_origins: vec!["https://allowed.example.test".into()],
        gate_mutations: true,
        ..HttpPolicy::default()
    };
    assert!(policy.check("GET", "https://allowed.example.test/read").is_ok());
    assert!(policy.check("GET", "https://other.example.test/read").is_err());
    assert!(policy.check("POST", "https://allowed.example.test/write").is_err());
}

#[tokio::test]
async fn mtls_connect_conflict_and_loopback_ssrf_blocked() {
    let cert = certificate("https://api.example.test");
    let conflict = match start_browser_mtls_proxy(
        Some("http://127.0.0.1:8080"), std::slice::from_ref(&cert), false, &HttpPolicy::default(),
    ).await {
        Err(error) => error,
        Ok(_) => panic!("mTLS and explicit proxy must conflict"),
    };
    assert_eq!(conflict.code, DiagnosticCode::InvalidQuery);

    let sandbox = TestSandbox::new("mtls-connect-guard");
    let mut daemon = standalone_daemon(&sandbox);
    let response = daemon.handle_request(req(
        IpcCommand::Open { url: "https://api.example.test".into(), headed: false },
        RequestOptions { connect: Some("http://127.0.0.1:9222".into()), client_certificates: vec![cert], ..Default::default() },
    )).await;
    assert!(matches!(response, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::InvalidQuery));
    daemon.shutdown().await;

    let denied = HttpPolicy { allow_origins: vec!["https://api.example.test".into()], ..Default::default() };
    assert!(denied.check("GET", "https://127.0.0.1:443/").is_err());
    let allowed = HttpPolicy { allow_origins: vec!["https://127.0.0.1".into()], ..Default::default() };
    assert!(allowed.check("GET", "https://127.0.0.1:443/").is_ok());
}

#[tokio::test]
async fn read_only_http_and_origin_policy_reject_disallowed_navigation_in_browser() {
    let blocked = start_route_server(|_, _| RouteResponse::html("200 OK", "<p>blocked target</p>")).await;
    let sandbox = TestSandbox::new("browser-origin-policy");
    let mut daemon = standalone_daemon(&sandbox);
    let response = daemon.handle_request(req(
        IpcCommand::Open { url: blocked, headed: false },
        RequestOptions {
            engine: EngineKind::Chrome,
            http_policy: HttpPolicy { allow_origins: vec!["https://allowed.example.test".into()], ..Default::default() },
            ..Default::default()
        },
    )).await;
    assert!(matches!(response, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::BlockedByGuardrail));
    daemon.shutdown().await;
}

#[tokio::test]
async fn authenticated_http_proxy_forwards_without_leaking_credentials_and_honors_bypass() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tp = target.local_addr().unwrap().port();
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move { while let Ok((mut s, _)) = target.accept().await { let mut b = [0; 4096]; let n = s.read(&mut b).await.unwrap_or(0); let request = String::from_utf8_lossy(&b[..n]).to_lowercase(); if !request.is_empty() && !request.starts_with("get /favicon.ico") { let _ = tx.send(request); } let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok").await; } });
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pp = proxy.local_addr().unwrap().port();
    tokio::spawn(async move { while let Ok((mut s, _)) = proxy.accept().await { let mut b = [0; 4096]; let n = s.read(&mut b).await.unwrap_or(0); let request = String::from_utf8_lossy(&b[..n]).to_lowercase(); if !request.contains("proxy-authorization: basic dxnlcjpwyxnz") { let _ = s.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await; } else if request.contains("/favicon.ico") { let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await; } else if let Ok(mut upstream) = tokio::net::TcpStream::connect(("127.0.0.1", tp)).await { let _ = upstream.write_all(format!("GET / HTTP/1.1\r\nHost: proxy-target.test:{tp}\r\nConnection: close\r\n\r\n").as_bytes()).await; let _ = tokio::io::copy(&mut upstream, &mut s).await; } } });
    let sandbox = TestSandbox::new("proxy-auth-bypass");
    let mut daemon = standalone_daemon(&sandbox);
    let options = RequestOptions { proxy: Some(format!("http://user:pass@127.0.0.1:{pp}")), proxy_bypass: vec!["127.0.0.1".into()], ..Default::default() };
    let open = |url: String| req(IpcCommand::Open { url, headed: false }, options.clone());
    assert!(matches!(daemon.handle_request(open(format!("http://proxy-target.test:{tp}/"))).await, IpcResponse::Map(_)));
    assert!(matches!(daemon.handle_request(open(format!("http://127.0.0.1:{tp}/"))).await, IpcResponse::Map(_)));
    assert!(!rx.recv().await.unwrap().contains("proxy-authorization:"));
    assert!(!rx.recv().await.unwrap().contains("proxy-authorization:"));
    daemon.shutdown().await;
}

async fn start_socks5_proxy(target_port: u16) -> (u16, tokio::sync::mpsc::UnboundedReceiver<String>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move { while let Ok((mut stream, _)) = listener.accept().await {
        let tx = tx.clone();
        tokio::spawn(async move {
            let mut head = [0; 2]; if stream.read_exact(&mut head).await.is_err() { return; }
            let mut methods = vec![0; head[1] as usize]; if stream.read_exact(&mut methods).await.is_err() { return; }
            if stream.write_all(&[5, 0]).await.is_err() { return; }
            let mut request = [0; 4]; if stream.read_exact(&mut request).await.is_err() { return; }
            let host = match request[3] {
                1 => { let mut ip = [0; 4]; if stream.read_exact(&mut ip).await.is_err() { return; } std::net::Ipv4Addr::from(ip).to_string() }
                3 => { let mut len = [0]; if stream.read_exact(&mut len).await.is_err() { return; } let mut name = vec![0; len[0] as usize]; if stream.read_exact(&mut name).await.is_err() { return; } String::from_utf8_lossy(&name).into_owned() }
                _ => return,
            };
            let mut dest = [0; 2]; if stream.read_exact(&mut dest).await.is_err() { return; }
            let dest_port = u16::from_be_bytes(dest);
            if host != "socks-target.test" && host != "127.0.0.1" {
                let _ = stream.write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0]).await;
                return;
            }
            let _ = tx.send(format!("{host}:{dest_port}"));
            let Ok(mut upstream) = tokio::net::TcpStream::connect(("127.0.0.1", target_port)).await else { return; };
            if stream.write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0]).await.is_ok() { let _ = tokio::io::copy_bidirectional(&mut stream, &mut upstream).await; }
        });
    }});
    (port, rx)
}

#[tokio::test]
async fn socks5_proxy_routes_browser_traffic_and_honors_bypass() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tp = target.local_addr().unwrap().port();
    tokio::spawn(async move { while let Ok((mut stream, _)) = target.accept().await { let mut buf = [0u8; 1024]; let _ = stream.read(&mut buf).await; let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 24\r\nConnection: close\r\nContent-Type: text/html\r\n\r\n<title>socks5-ok</title>").await; } });
    let (sp, mut proxy_requests) = start_socks5_proxy(tp).await;
    let sandbox = TestSandbox::new("socks5-browser");
    let mut daemon = standalone_daemon(&sandbox);
    let options = RequestOptions { proxy: Some(format!("socks5://127.0.0.1:{sp}")), proxy_bypass: vec!["127.0.0.1".into()], ..Default::default() };
    let open = |url: String| req(IpcCommand::Open { url, headed: false }, options.clone());
    assert!(matches!(daemon.handle_request(open(format!("http://socks-target.test:{tp}/"))).await, IpcResponse::Map(_)));
    assert_eq!(proxy_requests.recv().await.unwrap(), format!("socks-target.test:{tp}"));
    assert!(matches!(daemon.handle_request(open(format!("http://127.0.0.1:{tp}/"))).await, IpcResponse::Map(_)));
    while let Ok(dest) = proxy_requests.try_recv() {
        assert!(!dest.starts_with("127.0.0.1:"), "bypassed loopback should not hit SOCKS5: {dest}");
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn http_connect_tunnel_proxy_routes_requests_and_rejects_bad_auth() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let target = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let tp = target.local_addr().unwrap().port();
    let (target_tx, mut target_rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move { while let Ok((mut s, _)) = target.accept().await { let _ = target_tx.send(()); let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 25\r\nConnection: close\r\n\r\n<title>connect-ok</title>").await; } });
    let proxy = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pp = proxy.local_addr().unwrap().port();
    tokio::spawn(async move { while let Ok((mut s, _)) = proxy.accept().await { let mut b = [0; 4096]; let n = s.read(&mut b).await.unwrap_or(0); let request = String::from_utf8_lossy(&b[..n]).to_lowercase(); if !request.contains("proxy-authorization: basic dxnlcjpwyxnz") { let _ = s.write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nProxy-Authenticate: Basic realm=\"test\"\r\nConnection: close\r\nContent-Length: 0\r\n\r\n").await; } else if let Ok(mut upstream) = tokio::net::TcpStream::connect(("127.0.0.1", tp)).await { let _ = s.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await; let _ = tokio::io::copy_bidirectional(&mut s, &mut upstream).await; } } });
    let sandbox = TestSandbox::new("http-connect-browser");
    let mut daemon = standalone_daemon(&sandbox);
    let rejected = RequestOptions { proxy: Some(format!("http://127.0.0.1:{pp}")), ..Default::default() };
    assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: format!("http://connect-target.test:{tp}/"), headed: false }, rejected)).await, IpcResponse::Map(_)));
    assert!(target_rx.try_recv().is_err());
    let accepted = RequestOptions { proxy: Some(format!("http://user:pass@127.0.0.1:{pp}")), ..Default::default() };
    assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: format!("http://connect-target.test:{tp}/"), headed: false }, accepted)).await, IpcResponse::Map(_)));
    target_rx.recv().await.unwrap();
    daemon.shutdown().await;
}

#[tokio::test]
async fn confirm_writes_blocks_image_input_external_form_formmethod_post_and_collect() {
    use farsite_proto::{ActionOp, RegionKind};
    let url = start_route_server(|_, _| RouteResponse::html("200 OK", "<main><form method='POST'><input type='image' alt='ImgSubmit'></form><form id='ext' method='POST'></form><button form='ext'>ExtBtn</button><button form='missing'>MissingFormBtn</button><form method='GET'><button formmethod='POST'>PostOverrideBtn</button></form><ul id='list'><li>Alpha</li><li>Beta</li><li>Gamma</li></ul><button id='next'>Next</button></main>")).await;
    let mut daemon = crate::common::shared_daemon("confirm-write-forms").await;
    let options = RequestOptions { confirm_writes: true, ..Default::default() };
    let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Open { url, headed: false }, RequestOptions::default())).await else { panic!("map") };
    for name in ["ImgSubmit", "ExtBtn", "MissingFormBtn", "PostOverrideBtn"] {
        let IpcResponse::Json { value } = daemon.handle_request(req(IpcCommand::Find(farsite_proto::FindQuery { query: name.into(), limit: 1, ..Default::default() }), RequestOptions::default())).await else { panic!("find {name}") };
        let target: farsite_proto::SnapshotRef = value["hits"][0]["ref"].as_str().expect(name).parse().unwrap();
        let blocked = daemon.handle_request(req(IpcCommand::Act { target, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, options.clone())).await;
        assert!(matches!(blocked, IpcResponse::Error { ref diagnostic } if diagnostic.code == DiagnosticCode::BlockedByGuardrail), "{name}: {blocked:?}");
    }
    let list = map.regions.iter().find(|r| r.kind == RegionKind::List).unwrap().id;
    assert!(matches!(daemon.handle_request(req(IpcCommand::Collect { list, limit: Some(10), out: None, format: None, schema: None, scroll_all: true, next_ref: None, max_pages: None }, options)).await, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::BlockedByGuardrail));
}
