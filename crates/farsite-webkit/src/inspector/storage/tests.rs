//! Guard against restoring an origin's credentials into a different origin.
use super::*;

#[test]
fn origin_entries_merge_legacy_and_indexed_db_and_exclude_opaque_origins() {
    let state: BrowserStorageState = serde_json::from_value(json!({
        "origin":"https://a.test/path", "local_storage":{"legacy":"1","shared":"old"},
        "origins":[{"origin":"https://a.test", "local_storage":{"shared":"new"},"indexed_db":[{"name":"db","version":1,"stores":[]}]},
        {"origin":"https://b.test", "session_storage":{"second":"2"}}, {"origin":"about:blank"}]
    })).unwrap();
    let mut entries = restore_entries(&state, "https://a.test");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries["https://a.test"].local_storage["shared"], "new");
    assert_eq!(entries["https://a.test"].local_storage["legacy"], "1");
    assert_eq!(entries["https://a.test"].indexed_db[0].name, "db");
    let script = restore_source(&entries, 7);
    assert!(script.contains("location.origin !== \"https://a.test\""));
    assert!(script.contains("__farsiteRestoreIndexedDb(entry.indexed_db)"));
    entries.remove("https://a.test");
    let next = restore_source(&entries, 7);
    assert!(!next.contains("https://a.test"));
    assert!(next.contains("https://b.test"));
}

#[tokio::test]
async fn consumed_origin_is_removed_from_future_bootstrap_scripts() {
    let page = super::super::test_support::test_page(Default::default());
    let storage: BrowserStorageState = serde_json::from_value(json!({"origins":[
        {"origin":"https://a.test","local_storage":{"token":"secret"}},
        {"origin":"https://b.test","local_storage":{"other":"value"}}]
    }))
    .unwrap();
    page.prepare_storage_restore(&storage, "https://a.test")
        .await
        .unwrap();
    let generation = page.state.lock().unwrap().restore_generation;
    assert!(page.bootstrap_source().contains("secret"));
    page.storage_consumed(&json!({"name":STORAGE_BINDING,"argument":json!({"origin":"https://a.test","generation":generation}).to_string()})).await;
    assert!(!page.bootstrap_source().contains("secret"));
    assert!(page.bootstrap_source().contains("value"));
    page.storage_consumed(&json!({"name":STORAGE_BINDING,"argument":json!({"origin":"https://b.test","generation":generation-1}).to_string()})).await;
    assert!(page.bootstrap_source().contains("value"));
}
