//! Browser-owned downloads must complete with the real response bytes and a filename.

use super::inspector_pool::isolated_client;
use farsite_proto::{ActionOp, HttpPolicy};
use farsite_semantic::SemanticOptions;
use farsite_testkit::{RouteResponse, start_route_server};
use farsite_webkit::WebKitTab;
use std::time::Duration;

#[tokio::test]
async fn inspector_download_records_finished_file() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let origin = start_route_server(|path, _| match path {
        "/download" => RouteResponse::text("200 OK", "download payload")
            .with_header("Content-Disposition", "attachment; filename=report.txt"),
        _ => RouteResponse::html("200 OK", r#"<a href="/download">Download report</a>"#),
    })
    .await;
    let mut tab = WebKitTab::open_with_options(
        client.clone(),
        1,
        &origin,
        (640, 480),
        false,
        false,
        None,
        HttpPolicy::default(),
        vec![],
        None,
        &[],
        &[],
    )
    .await
    .unwrap();
    let node = tab.snapshot().nodes.iter().find(|n| n.tag == "a").unwrap();
    tab.act(
        tab.snapshot().node_ref(node.id),
        &ActionOp::Click {
            modifiers: vec![],
            force: false,
            trial: false,
            button: None,
            click_count: None,
        },
        Duration::from_secs(3),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    let artifact = finished_download(&tab).await;
    assert_eq!(artifact["suggestedFilename"], "report.txt");
    assert!(artifact["error"].is_null() || artifact["error"] == "");
    assert_eq!(
        std::fs::read(artifact["path"].as_str().unwrap()).unwrap(),
        b"download payload"
    );
    tab.close().await;
    client.close_context().await.unwrap();
}

async fn finished_download(tab: &WebKitTab) -> serde_json::Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(download) = tab
                .downloads()
                .await
                .into_iter()
                .find(|d| d["finished"] == true)
            {
                break download;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("download completion")
}
