#![cfg(feature = "live-chrome")]

use farsite_cdp::{ChromeLaunchOptions, ChromeProcess, ChromeTab, find_chrome_binary};
use farsite_proto::HttpPolicy;
use farsite_testkit::TestSandbox;

#[tokio::test]
async fn chrome_launches_with_disk_cache_dir_and_unpacked_extension_options() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome feature enabled but no Chrome binary found"
    );

    let sandbox = TestSandbox::new("cdp-ext");
    let ext_dir = sandbox.dir("ext");
    let cache_dir = sandbox.dir("disk-cache");

    // Minimal valid MV3 extension with a content script
    std::fs::write(
        ext_dir.join("manifest.json"),
        r#"{
            "manifest_version": 3,
            "name": "Farsite Test Ext",
            "version": "1.0",
            "content_scripts": [{
                "matches": ["<all_urls>"],
                "js": ["content.js"]
            }]
        }"#,
    )
    .unwrap();
    std::fs::write(
        ext_dir.join("content.js"),
        "document.documentElement.setAttribute('data-farsite-ext', 'loaded');",
    )
    .unwrap();

    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        extensions: vec![ext_dir.clone()],
        disk_cache_dir: Some(cache_dir.clone()),
        ..ChromeLaunchOptions::default()
    })
    .await
    .expect("launch Chrome with extension & disk cache dir");

    assert!(cache_dir.is_dir(), "expected warm disk cache dir created");

    let tab = ChromeTab::open(
        chrome.cdp().clone(),
        1,
        "about:blank",
        (800, 600),
        false,
        HttpPolicy::default(),
        Vec::new(),
        None,
    )
    .await
    .expect("open tab");

    let _targets = chrome.extension_targets().await;
    tab.close().await;
    chrome.close().await;
}
