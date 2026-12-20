//! Protect against credential resurrection and cross-origin storage restoration.

use crate::chrome_pool::pooled_chrome;
use farsite_cdp::{ChromeStorageState, ChromeTab};
use farsite_proto::HttpPolicy;
use farsite_semantic::SemanticOptions;
use farsite_testkit::start_html_server;
use std::time::Duration;

#[tokio::test]
async fn storage_restore_runs_once_on_its_own_origin() {
    let origin = start_html_server("<html><body>Original</body></html>").await;
    let other_origin = start_html_server("<html><body>Other</body></html>").await;
    let cdp = pooled_chrome().await;
    let state = ChromeStorageState {
        origin: origin.clone(),
        local_storage: [("key".into(), "saved".into())].into(),
        session_storage: [("key".into(), "saved".into())].into(),
        ..Default::default()
    };
    let mut tab = ChromeTab::open(
        cdp,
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
}

async fn save_two_origin_storage_state() -> (String, String, ChromeStorageState) {
    let first = start_html_server("<html><body>First</body></html>").await;
    let second = start_html_server("<html><body>Second</body></html>").await;
    let cdp = pooled_chrome().await;
    let mut tab = ChromeTab::open(
        cdp.clone(),
        1,
        &first,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        None,
    )
    .await
    .unwrap();
    tab.eval("localStorage.setItem('first','one'); sessionStorage.setItem('first','session')")
        .await
        .unwrap();
    tab.navigate(&second, Duration::from_secs(5), SemanticOptions::default())
        .await
        .unwrap();
    tab.eval("localStorage.setItem('second','two')")
        .await
        .unwrap();
    let state = tab.save_storage_state().await.unwrap();
    assert_eq!(state.origins.len(), 2);
    tab.close().await;
    (first, second, state)
}

#[tokio::test]
async fn two_visited_origins_restore_local_and_session_storage() {
    let (first, _second, state) = save_two_origin_storage_state().await;
    let cdp = pooled_chrome().await;
    let mut restored = ChromeTab::open(
        cdp,
        2,
        &first,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        Some(&state),
    )
    .await
    .unwrap();
    assert_eq!(
        restored
            .eval("localStorage.getItem('first')")
            .await
            .unwrap(),
        "one"
    );
    assert_eq!(
        restored
            .eval("sessionStorage.getItem('first')")
            .await
            .unwrap(),
        "session"
    );
    restored.close().await;
}

#[tokio::test]
async fn second_visited_origin_restores_local_storage() {
    let (first, second, state) = save_two_origin_storage_state().await;
    let mut restored = ChromeTab::open(
        pooled_chrome().await,
        2,
        &first,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        Some(&state),
    )
    .await
    .unwrap();
    restored
        .navigate(&second, Duration::from_secs(5), SemanticOptions::default())
        .await
        .unwrap();
    assert_eq!(
        restored
            .eval("localStorage.getItem('second')")
            .await
            .unwrap(),
        "two"
    );
    restored.close().await;
}

#[tokio::test]
async fn indexed_db_storage_state_roundtrips() {
    let origin = start_html_server("<html><body>IndexedDB</body></html>").await;
    let cdp = pooled_chrome().await;
    let mut tab = ChromeTab::open(
        cdp.clone(),
        1,
        &origin,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        None,
    )
    .await
    .unwrap();
    tab.eval(r#"window.__farsiteRestoreIndexedDb([{name:"db",version:1,stores:[{name:"store",key_path:null,auto_increment:false,entries:[{key:"k",value:"stored"}]}]}])"#).await.unwrap();
    let state = tab.save_storage_state().await.unwrap();
    let mut restored = ChromeTab::open(
        cdp,
        2,
        &origin,
        (800, 600),
        false,
        HttpPolicy::default(),
        vec![],
        Some(&state),
    )
    .await
    .unwrap();
    assert_eq!(
        restored
            .eval("window.__farsiteDumpIndexedDb().then(d => d[0].stores[0].entries[0].value)")
            .await
            .unwrap(),
        "stored"
    );
    restored.close().await;
    tab.close().await;
}
