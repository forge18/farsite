//! Live pipe regression coverage: a lost target, missing bootstrap, or a bypassed
//! browser interception can silently break automation or violate the HTTP policy.

use super::inspector_pool::isolated_client;
use farsite_net::MockRule;
use farsite_proto::{DialogAction, HttpPolicy, InterceptStage};
use farsite_semantic::SemanticOptions;
use farsite_testkit::{RouteResponse, start_route_server};
use farsite_webkit::{WebDriverClient, WebKitStorageState, WebKitTab};
use serde_json::json;
use std::time::Duration;

mod input;

async fn open(
    client: WebDriverClient,
    id: u64,
    url: &str,
    scripts: &[String],
    storage: Option<&WebKitStorageState>,
) -> WebKitTab {
    WebKitTab::open_with_options(
        client,
        id,
        url,
        (640, 480),
        false,
        false,
        None,
        HttpPolicy::default(),
        vec![MockRule::new(
            "*/mock",
            201,
            "text/plain",
            b"intercepted".to_vec(),
        )],
        storage,
        scripts,
        &[],
    )
    .await
    .expect("open inspector page")
}

async fn inspector_server() -> String {
    start_route_server(|path,request| match path {
        "/frame"=>RouteResponse::html("200 OK","<title>Child frame</title><p>Frame text</p>"),
        "/mock"=>RouteResponse::text("200 OK","original"),
        "/response"=>RouteResponse::text("200 OK","before"),
        "/json"=>RouteResponse::json("200 OK",json!({"keep":1,"change":0,
            "cookie":request.lines().any(|line|line.to_ascii_lowercase().starts_with("cookie:") && line.contains("sid=one"))}).to_string()),
        _=>RouteResponse::html("200 OK",r#"<!doctype html><title>Inspector</title>
        <script>window.early=window.initMarker;window.restoredEarly=localStorage.getItem('startup');window.shadow=document.createElement('div').attachShadow({mode:'closed'});</script>
        <button id="button" onclick="window.clicked=true">Click</button>
        <input id="input"><input id="upload" type="file"><div id="edit" contenteditable>old</div><div style="height:1400px"></div>
        <iframe src="/frame"></iframe>"#),
    }).await
}

#[tokio::test]
async fn inspector_bootstrap_navigation_and_frames() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let scripts = vec!["window.initMarker = 'before-document'".to_string()];
    let mut tab = open(client.clone(), 1, &server, &scripts, None).await;
    assert_eq!(tab.snapshot().title, "Inspector");
    assert_eq!(tab.eval("window.early").await.unwrap(), "before-document");
    assert_eq!(tab.eval("1 + 2").await.unwrap(), "3");
    assert_eq!(tab.eval("Promise.resolve(42)").await.unwrap(), "42");
    let child = tab
        .snapshot()
        .frames
        .iter()
        .find(|f| f.url.ends_with("/frame"))
        .expect("child frame")
        .frame_id;
    assert_eq!(
        tab.eval_in_frame(child, "document.title").await.unwrap(),
        "Child frame"
    );
    tab.clear_init_scripts();
    tab.reload(SemanticOptions::default()).await.unwrap();
    assert_eq!(
        tab.eval("typeof window.initMarker").await.unwrap(),
        "undefined"
    );
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_screenshot_viewport_and_full_page() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let tab = open(client.clone(), 1, &server, &[], None).await;
    let frame = tab.capture_frame().await.expect("viewport screenshot");
    let full = tab
        .capture_frame_with_options(true, None)
        .await
        .expect("full page screenshot");
    assert!(full.height > frame.height);
    assert_eq!((frame.width, frame.height), (640, 480));
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_shares_cookies_but_not_window_state_between_pages() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let mut tab = open(client.clone(), 1, &server, &[], None).await;
    tab.set_cookie("sid", "one").await.unwrap();
    assert!(
        tab.get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "sid" && c["value"] == "one")
    );
    let mut second = open(client.clone(), 2, &server, &[], None).await;
    assert!(
        second
            .get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "sid")
    );
    tab.eval("window.marker=1").await.unwrap();
    assert_eq!(
        second.eval("typeof window.marker").await.unwrap(),
        "undefined"
    );
    tab.close().await;
    second.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_request_and_response_interception() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let mut tab = open(client.clone(), 1, &server, &[], None).await;
    assert_eq!(
        tab.eval("fetch('/mock').then(r=>r.text())").await.unwrap(),
        "intercepted"
    );
    assert_eq!(tab.route_hits(Some("*/mock")).await["*/mock"], 1);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !tab
            .network_history()
            .await
            .iter()
            .any(|r| r.url.ends_with("/mock") && r.status == 201)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("mocked response in network history");
    tab.add_mock(
        MockRule::new("*/response", 202, "text/plain", b"changed".to_vec())
            .with_stage(InterceptStage::Response),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("fetch('/response').then(r=>r.text())")
            .await
            .unwrap(),
        "changed"
    );
    assert_eq!(tab.unroute(Some("*/response")).await, 1);
    assert_eq!(
        tab.eval("fetch('/response').then(r=>r.text())")
            .await
            .unwrap(),
        "before"
    );
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_json_response_patch_preserves_cookie_and_http_policy() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let mut tab = open(client.clone(), 1, &server, &[], None).await;
    tab.set_cookie("sid", "one").await.unwrap();
    tab.add_mock(
        MockRule::new("*/json", 200, "application/json", vec![])
            .with_stage(InterceptStage::Response)
            .with_patch_json(Some(r#"{"change":2}"#.into())),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval(
            "fetch('/json').then(r=>r.json()).then(x=>JSON.stringify([x.keep,x.change,x.cookie]))"
        )
        .await
        .unwrap(),
        "[1,2,true]"
    );
    tab.unroute(Some("*/json")).await;
    tab.set_http_policy(HttpPolicy {
        read_only_http: true,
        ..Default::default()
    })
    .await;
    assert_eq!(
        tab.eval("fetch('/mock',{method:'POST'}).then(()=> 'allowed',()=> 'blocked')")
            .await
            .unwrap(),
        "blocked"
    );
    tab.set_http_policy(HttpPolicy::default()).await;
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_dialogs_and_popup_adoption() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let mut tab = open(client.clone(), 1, &server, &[], None).await;
    tab.set_dialog_policy(DialogAction::Accept, Some("answer".into()));
    assert_eq!(tab.eval("prompt('question')").await.unwrap(), "answer");
    assert_eq!(tab.last_dialog_message().await.as_deref(), Some("question"));
    assert_eq!(tab.last_dialog_message().await, None);
    tab.eval("window.open('about:blank'); true").await.unwrap();
    let popups = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let popups = tab.drain_popups().await;
            if !popups.is_empty() {
                break popups;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("popup event");
    assert_eq!(popups.len(), 1);
    let popup = tab.adopt_popup(3, &popups[0]).await.unwrap();
    popup.close().await;
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_worker_inspection_evaluates_promises() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let mut tab = open(client.clone(), 5, &server, &[], None).await;
    tab.eval("window.worker = new Worker(URL.createObjectURL(new Blob(['onmessage = e => postMessage(e.data)'], {type:'text/javascript'})))")
        .await
        .unwrap();
    let workers = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let workers = tab.list_workers().await;
            if !workers.is_empty() {
                break workers;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("worker creation event");
    let worker_id = workers[0]["worker_id"].as_str().unwrap();
    assert_eq!(
        tab.eval_in_worker(worker_id, "Promise.resolve(42)")
            .await
            .unwrap(),
        "42"
    );
    tab.close().await;
    client.close_context().await.unwrap();
}

#[tokio::test]
async fn inspector_restores_storage_before_document_and_deletes_cookie() {
    let Some(client) = isolated_client().await else {
        return;
    };
    let server = inspector_server().await;
    let storage: WebKitStorageState = serde_json::from_value(json!({
        "origin": server.clone(),
        "cookies": [{"name":"private","value":"secret","domain":"127.0.0.1","path":"/","httpOnly":true,"sameSite":"Strict"}],
        "local_storage": {"startup":"restored"},
        "origins": [{"origin": server.clone(), "indexed_db": [{"name":"state-db","version":1,"stores":[{"name":"items","key_path":null,"auto_increment":false,"entries":[{"key":"one","value":{"text":"restored"}}]}]}]}]
    })).unwrap();
    let mut restored = open(client.clone(), 4, &server, &[], Some(&storage)).await;
    assert!(
        restored
            .get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "private" && c["httpOnly"] == true && c["sameSite"] == "Strict")
    );
    assert_eq!(
        restored.eval("window.restoredEarly").await.unwrap(),
        "restored"
    );
    assert_eq!(restored.eval("(async()=>{const db=await new Promise((resolve,reject)=>{const r=indexedDB.open('state-db');r.onsuccess=()=>resolve(r.result);r.onerror=()=>reject(r.error)});const value=await new Promise((resolve,reject)=>{const r=db.transaction('items').objectStore('items').get('one');r.onsuccess=()=>resolve(r.result.text);r.onerror=()=>reject(r.error)});db.close();return value})()").await.unwrap(), "restored");
    let saved = restored.save_storage_state().await.unwrap();
    assert!(
        saved.origins.iter().any(
            |origin| origin.indexed_db.iter().any(|db| db.name == "state-db"
                && db.stores.iter().any(|store| store
                    .entries
                    .iter()
                    .any(|entry| entry.value["text"] == "restored")))
        )
    );
    restored.delete_cookie("private").await.unwrap();
    assert!(
        !restored
            .get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "private")
    );
    restored.close().await;
    client.close_context().await.unwrap();
}
