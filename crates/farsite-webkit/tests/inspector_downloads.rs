//! Browser-owned downloads must complete with the real response bytes and a filename.

use farsite_proto::{ActionOp, HttpPolicy};
use farsite_semantic::SemanticOptions;
use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};
use farsite_webkit::{
    WebDriverClient, WebKitLaunchOptions, WebKitProcess, WebKitTab, find_webkit_binary,
};
use std::time::Duration;

#[tokio::test]
async fn inspector_download_records_finished_file() {
    if find_webkit_binary(false).is_none() {
        eprintln!("No Playwright WebKit installed; download test requires farsite install webkit");
        return;
    }
    let sandbox = TestSandbox::new("webkit-download");
    let origin = start_route_server(|path, _| match path {
        "/download" => RouteResponse::text("200 OK", "download payload")
            .with_header("Content-Disposition", "attachment; filename=report.txt"),
        _ => RouteResponse::html("200 OK", r#"<a href="/download">Download report</a>"#),
    })
    .await;
    let browser = WebKitProcess::launch_with_download_dir(
        WebKitLaunchOptions::default(),
        sandbox.dir("downloads"),
    )
    .await
    .unwrap();
    let client = WebDriverClient::new(browser.base_url()).unwrap();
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
    let artifact = tokio::time::timeout(Duration::from_secs(5), async {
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
    .expect("download completion");
    assert_eq!(artifact["suggestedFilename"], "report.txt");
    assert!(artifact["error"].is_null() || artifact["error"] == "");
    assert_eq!(
        std::fs::read(artifact["path"].as_str().unwrap()).unwrap(),
        b"download payload"
    );
    tab.close().await;
    client.close_context().await.unwrap();
}
