//! Live Chrome regression for browser-managed blob downloads and worker sessions.
#![cfg(feature = "live-chrome")]

use farsite_cdp::{ChromeLaunchOptions, ChromeProcess, ChromeTab, find_chrome_binary};
use farsite_proto::HttpPolicy;
use farsite_testkit::{TestSandbox, start_html_server};
use std::time::Duration;

#[tokio::test]
async fn chrome_blob_download_has_real_bytes() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome requires Chrome"
    );
    let sandbox = TestSandbox::new("chrome-download");
    let url = start_html_server("<html><body>Download</body></html>").await;
    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        profile_dir: Some(sandbox.dir("profile")),
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..Default::default()
    })
    .await
    .unwrap();
    let mut tab = ChromeTab::open(
        chrome.cdp().clone(),
        1,
        &url,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        None,
    )
    .await
    .unwrap();
    tab.eval("const a = document.createElement('a'); a.href = URL.createObjectURL(new Blob([new Uint8Array([0,255,128])])); a.download = 'binary.bin'; a.click(); true").await.unwrap();
    let download = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(d) = tab.list_downloads().await.into_iter().next() {
                break d;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(download.suggested_filename, "binary.bin");
    assert_eq!(std::fs::read(&download.path).unwrap(), [0, 255, 128]);
    let path = download.path;
    tab.close().await;
    assert!(!path.exists());
    chrome.close().await;
}

#[tokio::test]
async fn chrome_worker_can_be_evaluated_in_its_own_session() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome requires Chrome"
    );
    let sandbox = TestSandbox::new("chrome-worker");
    let url = farsite_testkit::start_http_server(|path, _| {
        if path.ends_with(".js") {
            ("text/javascript", "globalThis.answer = 42; if (typeof SharedWorkerGlobalScope !== 'undefined' && self instanceof SharedWorkerGlobalScope) self.onconnect = e => e.ports[0].postMessage(answer); else self.postMessage(answer);".to_owned())
        } else {
            ("text/html", "<html><body>Worker</body></html>".to_owned())
        }
    }).await;
    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        profile_dir: Some(sandbox.dir("profile")),
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..Default::default()
    })
    .await
    .unwrap();
    let mut tab = ChromeTab::open(
        chrome.cdp().clone(),
        1,
        &url,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        None,
    )
    .await
    .unwrap();
    tab.eval("Promise.all([new Promise(r => { window.worker = new Worker('/worker.js'); worker.onmessage = r; }), new Promise(r => { window.sharedWorker = new SharedWorker('/shared.js'); sharedWorker.port.onmessage = r; })]).then(() => true)").await.unwrap();
    let workers = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let workers = tab.list_workers().await;
            if workers.len() == 2 {
                break workers;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for worker in workers {
        assert_eq!(
            tab.eval_in_worker(&worker.worker_id, "globalThis.answer")
                .await
                .unwrap(),
            "42"
        );
    }
    tab.close().await;
    chrome.close().await;
}
