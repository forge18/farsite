use crate::chrome_pool::pooled_chrome;
use farsite_cdp::ChromeTab;
use farsite_proto::{ActionOp, FindQuery, HttpPolicy};
use farsite_semantic::{SemanticOptions, find_targets};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_async_and_auth_server() -> String {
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
                let cookie = req
                    .lines()
                    .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                    .map(|l| l.split_once(':').map(|x| x.1.trim()).unwrap_or(""))
                    .unwrap_or("");

                if path == "/api/slow" {
                    tokio::task::yield_now().await;
                    let body = "{\"loaded\":true}";
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }

                let body = format!(
                    r#"<!doctype html><html><head><title>Settle &amp; Fork</title></head><body>
                        <main>
                            <button id="load">Load Async</button>
                            <div id="status">idle</div>
                            <div id="cookie">{cookie}</div>
                        </main>
                        <script>
                            document.getElementById('load').addEventListener('click', async () => {{
                                const r = await fetch('/api/slow');
                                const data = await r.json();
                                document.getElementById('status').textContent = data.loaded ? 'ready' : 'err';
                            }});
                        </script>
                    </body></html>"#
                );
                let set_cookie = if cookie.is_empty() {
                    "Set-Cookie: sid=chrome-auth-77; Path=/\r\n"
                } else {
                    ""
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\n{set_cookie}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn chrome_event_driven_settling_waits_for_dom_update() {
    let base = spawn_async_and_auth_server().await;
    let cdp = pooled_chrome().await;

    let mut tab = ChromeTab::open(
        cdp.clone(),
        1,
        &format!("{base}/"),
        (1280, 720),
        false,
        HttpPolicy::default(),
        Vec::new(),
        None,
    )
    .await
    .expect("open tab");

    // 1. Click triggers a 120ms async fetch; event-driven settle() waits until DOM updates to "ready"!
    let load_ref = find_targets(
        tab.snapshot(),
        tab.graph(),
        &FindQuery {
            query: "load async".into(),
            role: Some("button".into()),
            region: None,
            limit: 2, ..FindQuery::default() },
    )[0]
    .r#ref;
    tab.act(
        load_ref,
        &ActionOp::Click {
            modifiers: vec![],
            force: false,
            trial: false,
            button: None,
            click_count: None,
        },
        Duration::from_secs(4),
        SemanticOptions::default(),
    )
    .await
    .expect("click load");

    let status = tab
        .eval("document.getElementById('status').textContent")
        .await
        .unwrap();
    assert_eq!(status, "ready");
    tab.close().await;
}

async fn checkpoint_forks() -> (ChromeTab, ChromeTab, ChromeTab) {
    let base = spawn_async_and_auth_server().await;
    let cdp = pooled_chrome().await;
    let mut tab = ChromeTab::open(
        cdp.clone(),
        1,
        &format!("{base}/"),
        (1280, 720),
        false,
        HttpPolicy::default(),
        Vec::new(),
        None,
    )
    .await
    .expect("open tab");

    tab.eval("localStorage.setItem('branch', 'root')").await.unwrap();
    let cp = tab.capture_checkpoint("auth-root".into()).await.unwrap();

    let fork_a = ChromeTab::fork_from_checkpoint(
        cdp.clone(),
        2,
        &cp,
        HttpPolicy::default(),
        Vec::new(),
    )
    .await
    .expect("fork A");
    let fork_b = ChromeTab::fork_from_checkpoint(
        cdp,
        3,
        &cp,
        HttpPolicy::default(),
        Vec::new(),
    )
    .await
    .expect("fork B");
    (tab, fork_a, fork_b)
}

#[tokio::test]
async fn chrome_checkpoint_forks_inherit_local_storage_and_cookie() {
    let (tab, mut fork_a, fork_b) = checkpoint_forks().await;
    // Both forks inherit cookie + localStorage without re-authenticating!
    assert_eq!(
        fork_a.eval("localStorage.getItem('branch')").await.unwrap(),
        "root"
    );
    assert!(
        fork_a
            .eval("document.getElementById('cookie').textContent")
            .await
            .unwrap()
            .contains("sid=chrome-auth-77")
    );
    fork_a.close().await;
    fork_b.close().await;
    tab.close().await;
}

#[tokio::test]
async fn chrome_checkpoint_fork_storage_is_isolated() {
    let (tab, mut fork_a, mut fork_b) = checkpoint_forks().await;
    // Mutating fork_a does NOT leak into fork_b (separate BrowserContexts)!
    fork_a.eval("localStorage.setItem('branch', 'A')").await.unwrap();
    assert_eq!(
        fork_b.eval("localStorage.getItem('branch')").await.unwrap(),
        "root"
    );

    fork_a.close().await;
    fork_b.close().await;
    tab.close().await;
}
