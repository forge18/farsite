//! Protect worker session isolation, raw CDP forwarding, and origin-scoped browser state.

mod session_mock;

use farsite_cdp::ChromeStorageState;
use farsite_proto::HttpPolicy;
use serde_json::json;
use session_mock::{MockCdp, event};

#[tokio::test]
async fn worker_attach_eval_logs_and_detach() {
    let mut mock = MockCdp::new(None).await;
    let tab = mock
        .attach("", HttpPolicy::default(), vec![])
        .await
        .unwrap();
    mock.emit_and_sync(vec![
        event("main", "Target.attachedToTarget", json!({"sessionId":"worker","targetInfo":{"targetId":"w1","type":"shared_worker","url":"https://example.test/worker.js"}})),
        event("worker","Runtime.consoleAPICalled",json!({"type":"log","args":[{"value":"from worker"}]})),
        event("worker","Runtime.exceptionThrown",json!({"exceptionDetails":{"text":"worker error"}})),
    ]).await;
    let workers = tab.list_workers().await;
    assert_eq!(workers.len(), 1);
    assert_eq!(workers[0].kind, "shared_worker");
    assert_eq!(
        tab.eval_in_worker("w1", "1 + 1").await.unwrap(),
        "worker-result"
    );
    assert_eq!(mock.calls("Runtime.enable").await[0]["sessionId"], "worker");
    let diag = tab.diagnostics().await;
    assert_eq!(diag["console"][0]["message"], "from worker");
    assert_eq!(diag["js_errors"][0], "worker error");
    mock.emit_and_sync(vec![event(
        "main",
        "Target.detachedFromTarget",
        json!({"sessionId":"worker"}),
    )])
    .await;
    assert!(tab.list_workers().await.is_empty());
    assert!(tab.eval_in_worker("w1", "1").await.is_err());
    tab.close().await;
}

#[tokio::test]
async fn raw_cdp_forwards_method_params_and_tab_session() {
    let mock = MockCdp::new(None).await;
    let tab = mock.open(None).await;
    let params = json!({"custom": [42, "value"]});
    assert_eq!(
        tab.raw_cdp("Test.raw", params.clone()).await.unwrap(),
        json!({"ok": params})
    );
    let calls = mock.calls("Test.raw").await;
    assert_eq!(calls[0]["sessionId"], "main");
    assert_eq!(calls[0]["params"], params);
    tab.close().await;
}

#[tokio::test]
async fn partitioned_cookie_rejection_and_url_scoped_http_only_cookies() {
    let mock = MockCdp::new(None).await;
    let tab = mock.open(None).await;
    assert!(
        tab.set_partitioned_cookie("key", "value", "https://example.test", true)
            .await
            .is_err()
    );
    let calls = mock.calls("Network.setCookie").await;
    assert_eq!(
        calls[0]["params"]["partitionKey"]["hasCrossSiteAncestor"],
        true
    );
    assert_eq!(
        tab.cookies_for_url("https://example.test/api")
            .await
            .unwrap(),
        vec![("synthetic".to_owned(), "value".to_owned())]
    );
    assert_eq!(
        mock.calls("Network.getCookies").await[0]["params"]["urls"],
        json!(["https://example.test/api"])
    );
    tab.close().await;
}

#[tokio::test]
async fn multi_origin_scripts_survive_until_their_origin_is_visited() {
    let mock = MockCdp::new(None).await;
    let state: ChromeStorageState = serde_json::from_value(json!({
        "origins":[
            {"origin":"https://example.test","local_storage":{"a":"1"}},
            {"origin":"https://second.test","indexed_db":[{"name":"db","version":1,"stores":[]}]}
        ]
    }))
    .unwrap();
    let mut tab = mock.open(Some(&state)).await;
    let scripts = mock.calls("Page.addScriptToEvaluateOnNewDocument").await;
    assert!(
        scripts[2]["params"]["source"]
            .as_str()
            .unwrap()
            .contains("window.__farsiteRestoreIndexedDb")
    );
    assert_eq!(
        mock.calls("Page.removeScriptToEvaluateOnNewDocument")
            .await
            .len(),
        1
    );
    tab.navigate(
        "https://second.test/",
        std::time::Duration::from_secs(5),
        farsite_semantic::SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        mock.calls("Page.removeScriptToEvaluateOnNewDocument")
            .await
            .len(),
        2
    );
    let saved = tab.save_storage_state().await.unwrap();
    assert_eq!(saved.origins.len(), 2);
    tab.close().await;
}
