//! Consolidated `farsite-net` transport, policy, public static asset cache, and corpus server tests.

use farsite_net::corpus_server::CorpusServer;
use farsite_net::{MockRule, NetClient, NetError, PublicAssetCache};
use farsite_proto::HttpPolicy;
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[derive(Debug, Deserialize)]
struct Manifest {
    count: usize,
    pages: Vec<PageEntry>,
}

#[derive(Debug, Deserialize)]
struct PageEntry {
    id: String,
    file: String,
    category: String,
    title: String,
}

async fn spawn_cache_and_echo_server() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_bg = Arc::clone(&hits);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            let h = Arc::clone(&hits_bg);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else { return };
                let req = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/");
                h.fetch_add(1, Ordering::SeqCst);
                let resp = match path {
                    "/static/app.abc123.js" => {
                        let b = "console.log('bundle');";
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nCache-Control: public, max-age=31536000, immutable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())
                    }
                    "/private/user.js" => {
                        let b = "window.secret = 1;";
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nCache-Control: private, max-age=3600\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())
                    }
                    "/cookie/asset.js" => {
                        let b = "window.sid = 2;";
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/javascript\r\nCache-Control: public, max-age=3600\r\nSet-Cookie: sid=xyz; Path=/\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())
                    }
                    "/ping" => format!("HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{req}", req.len()),
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://{addr}"), hits)
}

#[tokio::test]
async fn public_static_asset_cache_hits_across_sessions_and_never_caches_private_or_auth() {
    let cache = Arc::new(PublicAssetCache::new());
    let (base, hits) = spawn_cache_and_echo_server().await;
    let s1 = NetClient::new().unwrap().with_asset_cache(Arc::clone(&cache));
    let s2 = NetClient::new().unwrap().with_asset_cache(Arc::clone(&cache));

    let r1 = s1.get(&format!("{base}/static/app.abc123.js")).await.unwrap();
    let r2 = s2.get(&format!("{base}/static/app.abc123.js")).await.unwrap();
    assert_eq!((r1.http_version.as_str(), r2.http_version.as_str(), hits.load(Ordering::SeqCst)), ("HTTP/1.1", "CACHE", 1));
    assert_eq!(r2.text(), "console.log('bundle');");

    let r_auth = s2.fetch("GET", &format!("{base}/static/app.abc123.js"), &[("Authorization".into(), "Bearer tok".into())], None).await.unwrap();
    assert_eq!((r_auth.http_version.as_str(), hits.load(Ordering::SeqCst)), ("HTTP/1.1", 2));

    let _ = s1.get(&format!("{base}/private/user.js")).await.unwrap();
    let p2 = s2.get(&format!("{base}/private/user.js")).await.unwrap();
    assert_eq!((p2.http_version.as_str(), hits.load(Ordering::SeqCst)), ("HTTP/1.1", 4));

    let _ = s1.get(&format!("{base}/cookie/asset.js")).await.unwrap();
    let c2 = s2.get(&format!("{base}/cookie/asset.js")).await.unwrap();
    assert_eq!((c2.http_version.as_str(), hits.load(Ordering::SeqCst)), ("HTTP/1.1", 6));
}

#[tokio::test]
async fn http_policy_enforces_read_only_and_origin_rules() {
    let client = NetClient::new().unwrap();
    client.add_mock(MockRule::new("/api/*", 200, "application/json", b"{\"ok\":true}".to_vec()));
    client.set_policy(HttpPolicy { read_only_http: true, ..HttpPolicy::default() });
    assert_eq!(client.get("https://app.example.com/api/items").await.unwrap().status, 200);

    let post_err = client.fetch("POST", "https://app.example.com/api/items", &[], Some(b"{}".to_vec())).await.unwrap_err();
    assert!(matches!(post_err, NetError::PolicyBlocked(_)));
    assert_eq!(client.failed_requests()[0].http_version, "BLOCKED");

    client.set_policy(HttpPolicy {
        allow_origins: vec!["*.example.com".into()],
        block_origins: vec!["evil.example.com".into()],
        read_only_http: false,
        gate_mutations: true,
    });
    assert!(client.get("https://app.example.com/api/items").await.is_ok());
    assert!(matches!(client.get("https://evil.example.com/api/items").await, Err(NetError::PolicyBlocked(_))));
    assert!(matches!(client.get("https://other.org/api/items").await, Err(NetError::PolicyBlocked(_))));
    assert!(matches!(client.fetch("DELETE", "https://app.example.com/api/items/1", &[], None).await, Err(NetError::PolicyBlocked(_))));
}

#[tokio::test]
async fn default_headers_http_version_and_offline_mode() {
    let (base, _) = spawn_cache_and_echo_server().await;
    let client = NetClient::new().unwrap();
    client.set_default_headers(vec![
        ("User-Agent".into(), "SimProfile/Chrome".into()),
        ("Sec-CH-UA".into(), "\"Chromium\";v=\"131\"".into()),
    ]);

    let resp = client.fetch("GET", &format!("{base}/ping"), &[("X-CSRF-Token".into(), "tok123".into())], None).await.unwrap();
    assert_eq!((resp.status, resp.http_version.as_str()), (200, "HTTP/1.1"));
    let body = resp.text();
    assert!(body.contains("SimProfile/Chrome") && body.contains("tok123"));
    let ex = client.get_exchange(resp.id).unwrap();
    assert!(ex.request_headers.iter().any(|(k, v)| k.eq_ignore_ascii_case("x-csrf-token") && v == "tok123"));

    client.set_offline(true);
    assert!(matches!(client.get(&format!("{base}/ping")).await, Err(NetError::Offline(_))));
}

#[tokio::test]
async fn corpus_server_serves_all_25_pages() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..").join("fixtures/corpus");
    let server = CorpusServer::start(&root).await.expect("start corpus server");
    let client = reqwest::Client::new();

    let manifest_text = client.get(format!("{}/manifest.json", server.base_url())).send().await.unwrap().error_for_status().unwrap().text().await.unwrap();
    let manifest: Manifest = serde_json::from_str(&manifest_text).expect("parse manifest");
    assert_eq!((manifest.count, manifest.pages.len()), (25, 25));

    for page in &manifest.pages {
        let resp = client.get(format!("{}/{}", server.base_url(), page.file)).send().await.unwrap();
        assert_eq!(resp.status(), 200, "expected 200 for {}", page.file);
        let html = resp.text().await.unwrap();
        assert!(html.contains(&format!("<title>{}</title>", page.title)), "missing title in {} ({}/{})", page.file, page.id, page.category);
    }
    assert_eq!(client.get(format!("{}/api/fail-500", server.base_url())).send().await.unwrap().status(), 500);
    assert_eq!(client.get(format!("{}/does-not-exist.html", server.base_url())).send().await.unwrap().status(), 404);
}


#[tokio::test]
async fn corpus_server_consumes_large_headers_and_complete_bodies() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/corpus");
    let server = CorpusServer::start(root).await.unwrap();
    let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
    let request = format!("POST /api/login HTTP/1.1\r\nHost: local\r\nX-Large: {}\r\nContent-Length: 10\r\n\r\nshort", "a".repeat(8192));
    stream.write_all(request.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
    let mut response = String::new();
    stream.read_to_string(&mut response).await.unwrap();
    assert!(response.starts_with("HTTP/1.1 400"), "{response}");

    let client = reqwest::Client::new();
    let url = format!("{}/api/login", server.base_url());
    let response = client.post(&url).body("a".repeat(8192)).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(client.put(&url).send().await.unwrap().status(), 405);
    let head = client.head(&url).send().await.unwrap();
    assert_eq!(head.status(), 200);
    assert!(head.bytes().await.unwrap().is_empty());
}
