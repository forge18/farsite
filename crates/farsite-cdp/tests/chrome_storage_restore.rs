//! Protect against credential resurrection and cross-origin storage restoration.
#![cfg(feature = "live-chrome")]

use farsite_cdp::{
    ChromeLaunchOptions, ChromeProcess, ChromeStorageState, ChromeTab, find_chrome_binary,
};
use farsite_proto::HttpPolicy;
use farsite_semantic::SemanticOptions;
use farsite_testkit::{TestSandbox, start_html_server};
use std::time::Duration;

#[tokio::test]
async fn storage_restore_runs_once_on_its_own_origin() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome requires Chrome"
    );
    let sandbox = TestSandbox::new("chrome-storage-restore");
    let origin = start_html_server("<html><body>Original</body></html>").await;
    let other_origin = start_html_server("<html><body>Other</body></html>").await;
    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        profile_dir: Some(sandbox.dir("profile")),
        ..Default::default()
    })
    .await
    .unwrap();
    let state = ChromeStorageState {
        origin: origin.clone(),
        local_storage: [("key".into(), "saved".into())].into(),
        session_storage: [("key".into(), "saved".into())].into(),
        ..Default::default()
    };
    let mut tab = ChromeTab::open(
        chrome.cdp().clone(),
        1,
        &origin,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        Some(&state),
    )
    .await
    .unwrap();
    let read = "JSON.stringify([localStorage.getItem('key'), sessionStorage.getItem('key')])";
    assert_eq!(tab.eval(read).await.unwrap(), r#"["saved","saved"]"#);
    tab.eval("localStorage.clear(); sessionStorage.clear();")
        .await
        .unwrap();
    tab.navigate(
        &other_origin,
        Duration::from_secs(5),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(tab.eval(read).await.unwrap(), "[null,null]");
    tab.navigate(&origin, Duration::from_secs(5), SemanticOptions::default())
        .await
        .unwrap();
    assert_eq!(tab.eval(read).await.unwrap(), "[null,null]");
    tab.close().await;
    chrome.close().await;
}
