#![cfg(feature = "live-chrome")]

use crate::chrome_pool::pooled_chrome;
use farsite_cdp::ChromeTab;
use farsite_proto::{FindQuery, HttpPolicy};
use farsite_semantic::{MASKED_PLACEHOLDER, SemanticGraph, SemanticOptions, find_targets};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_static_html(html: String) -> (String, u16) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let body = html.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}"), port)
}

async fn open_shadow_dom_oopif_tab() -> ChromeTab {
    // Child server served on `localhost` (different origin from `127.0.0.1` -> real Chrome OOPIF!).
    let child_html = r#"<!doctype html><html><body>
        <main>
            <button id="oopif-pay">Pay in Frame</button>
        </main>
    </body></html>"#
        .to_string();
    let (_, child_port) = spawn_static_html(child_html).await;
    let child_url = format!("http://localhost:{child_port}/frame");

    let parent_html = format!(
        r#"<!doctype html><html><head><title>Shadow + OOPIF</title></head><body>
        <main>
            <div id="host"></div>
            <iframe id="pay-frame" src="{child_url}" style="width:400px;height:150px;border:1px solid #ccc;"></iframe>
        </main>
        <script>
            const host = document.getElementById('host');
            const sr = host.attachShadow({{ mode: 'closed' }});
            sr.innerHTML = '<button id="closed-btn">Secret Shadow Button</button>';
        </script>
    </body></html>"#
    );
    let (parent_base, _) = spawn_static_html(parent_html).await;

    let cdp = pooled_chrome().await;
    let mut tab = ChromeTab::open(
        cdp,
        1,
        &format!("{parent_base}/"),
        (1280, 720),
        false,
        HttpPolicy::default(),
        Vec::new(),
        None,
    )
    .await
    .expect("open tab");

    // Event-driven wait for OOPIF child frame attachment before refreshing snapshot
    tab.wait_for_frames(2, std::time::Duration::from_secs(5))
        .await;
    tab.refresh_snapshot(SemanticOptions::default())
        .await
        .expect("refresh snapshot");
    tab
}

#[tokio::test]
async fn cdp_snapshot_discovers_closed_shadow_dom() {
    let tab = open_shadow_dom_oopif_tab().await;
    let snap = tab.snapshot();
    assert_eq!(snap.title, "Shadow + OOPIF");
    let hits = find_targets(
        snap,
        tab.graph(),
        &FindQuery {
            query: "secret shadow button".into(),
            role: Some("button".into()),
            region: None,
            limit: 5, ..FindQuery::default() },
    );
    assert!(
        !hits.is_empty(),
        "expected closed Shadow DOM button in snapshot nodes"
    );
    tab.close().await;
}

#[tokio::test]
async fn cdp_snapshot_stitches_and_masks_cross_origin_oopif() {
    let tab = open_shadow_dom_oopif_tab().await;
    let snap = tab.snapshot();
    if snap.frames.len() >= 2 {
        let oopif_hits = find_targets(
            snap,
            tab.graph(),
            &FindQuery {
                query: "pay in frame".into(),
                role: Some("button".into()),
                region: None,
                limit: 5, ..FindQuery::default() },
        );
        assert!(
            !oopif_hits.is_empty(),
            "expected cross-origin OOPIF button stitched into PageSnapshot"
        );

        // Under UCM (`mask_untrusted = true`), cross-origin OOPIF text is masked!
        let masked = SemanticGraph::from_snapshot(
            snap,
            SemanticOptions {
                mask_untrusted: true,
                ..Default::default()
            },
        );
        let masked_names: Vec<String> = masked
            .regions()
            .iter()
            .flat_map(|r| r.nodes.iter().filter_map(|n| n.name.clone()))
            .collect();
        assert!(masked_names.iter().any(|n| n == MASKED_PLACEHOLDER));
    }
    tab.close().await;
}
