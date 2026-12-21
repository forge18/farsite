use super::common::{req, shared_daemon};
use farsite_proto::{
    CacheStorageOp, CassetteOp, IndexedDbOp, InterceptAction, InterceptStage, IpcCommand,
    IpcResponse, NetOp, RequestOptions, StorageOp, StorageScope, WsOp,
};
use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};

async fn web_fixture() -> String {
    start_route_server(|path, raw| match path {
        "/" => RouteResponse::html("200 OK", "<script>fetch('/api/items',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({name:'item'})}).then(r=>r.json()).then(v=>window.apiResult=v)</script><script src='/app.js'></script>"),
        "/app.js" => RouteResponse { status: "200 OK", content_type: "application/javascript", headers: Vec::new(), body: "fetch('/api/items',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({name:'item'})}).then(r=>r.json()).then(v=>window.externalResult=v);".into() },
        "/api/items" if raw.starts_with("POST ") => RouteResponse::json("200 OK", r#"{"received":"item"}"#),
        "/fulfill" => RouteResponse::text("200 OK", "origin"),
        "/continue" => RouteResponse::text("200 OK", if raw.to_ascii_lowercase().contains("x-rewritten: yes") { "rewritten" } else { "origin" }),
        "/patch" => RouteResponse::json("200 OK", r#"{"keep":true,"change":"old"}"#),
        _ => RouteResponse::text("404 Not Found", "missing"),
    }).await
}

#[tokio::test]
async fn scan_js_and_api_call_discover_and_invoke_endpoints() {
    let base = web_fixture().await;
    let mut d = shared_daemon("scan-api-live").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await;
    let scan = d.handle_request(req(IpcCommand::ScanJs { endpoints: true, routes: true, graphql: true }, o.clone())).await;
    assert!(matches!(scan, IpcResponse::Json { .. }));
    let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::ApiList, o.clone())).await else { panic!("api list") };
    let actions = value["actions"].as_array().expect("actions");
    let item = actions.iter().find(|a| a.to_string().contains("/api/items")).expect("discovered endpoint");
    let id = item["id"].as_u64().expect("endpoint id");
    let called = d.handle_request(req(IpcCommand::ApiCall { id, data: Some(r#"{"name":"item"}"#.into()), assertions: vec![] }, o)).await;
    assert!(matches!(called, IpcResponse::Json { value } if value.to_string().contains("received")));
}

#[tokio::test]
async fn net_intercept_exercises_fulfill_abort_continue_and_response_stage() {
    let base = web_fixture().await;
    let mut d = shared_daemon("intercept-live-coverage").await;
    let o = RequestOptions::default();
    for (path, action, stage, body, headers, patch) in [
        ("fulfill", InterceptAction::Fulfill, InterceptStage::Request, "{\"value\":\"fulfilled\"}", vec![], None),
        ("abort", InterceptAction::Abort, InterceptStage::Request, "", vec![], None),
        ("continue", InterceptAction::Continue, InterceptStage::Request, "", vec![("X-Rewritten".into(), "yes".into())], None),
        ("patch", InterceptAction::Fulfill, InterceptStage::Response, "", vec![], Some("{\"change\":\"new\"}".into())),
    ] {
        let _ = d.handle_request(req(IpcCommand::Net { op: NetOp::Intercept { url_pattern: format!("*/{path}"), action, stage, status: 200, body: body.into(), patch_json: patch, replace_body: None, set_headers: headers, delay_ms: 0, status_override: None, times: None, method: None, body_contains: None, body_file: None, rewrite_url: None, rewrite_method: None, rewrite_post_data: None, fallback: false, strict_abort_unmatched: false } }, o.clone())).await;
    }
    let _ = d.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, o.clone())).await;
    let result = crate::common::eval_text(&mut d, &o, "Promise.all(['/fulfill','/abort','/continue','/patch'].map(u=>fetch(u).then(r=>r.text()).catch(()=> 'aborted'))).then(JSON.stringify)").await;
    assert!(result.contains("fulfilled") && result.contains("aborted") && result.contains("rewritten") && result.contains("new"), "{result}");
}

#[tokio::test]
async fn ws_list_and_send_roundtrip_with_local_echo_server_and_unknown_error() {
    use futures_util::{SinkExt, StreamExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((stream, _)) = listener.accept().await && let Ok(mut socket) = tokio_tungstenite::accept_async(stream).await {
            while let Some(Ok(message)) = socket.next().await {
                if socket.send(message).await.is_err() { break; }
            }
        }
    });
    let base = web_fixture().await;
    let mut d = shared_daemon("ws-roundtrip-live").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await;
    let _ = crate::common::eval_text(&mut d, &o, &format!("window.socket=new WebSocket('ws://{address}');window.socket.onmessage=e=>window.echoed=e.data;window.socket.onopen=()=>window.socket.send('echo-payload')")).await;
    let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Ws { op: WsOp::List }, o.clone())).await else { panic!("ws list") };
    assert!(value.to_string().contains("ws://"));
    let _ = d.handle_request(req(IpcCommand::Ws { op: WsOp::Send { id: None, message: "echo-payload".into() } }, o.clone())).await;
    assert!(crate::common::eval_text(&mut d, &o, "window.echoed").await.contains("echo-payload"));
    let bad = d.handle_request(req(IpcCommand::Ws { op: WsOp::Send { id: Some(u64::MAX), message: "bad".into() } }, o)).await;
    assert!(matches!(bad, IpcResponse::Json { value } if value["sent"] == false));
}

#[tokio::test]
async fn indexeddb_and_cache_storage_ops_inspect_put_get_and_delete() {
    let base = web_fixture().await;
    let mut d = shared_daemon("indexed-cache-live").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await;
    let _ = crate::common::eval_text(&mut d, &o, "(async()=>{await new Promise((resolve,reject)=>{const r=indexedDB.open('coverage-db',1);r.onupgradeneeded=()=>r.result.createObjectStore('items');r.onsuccess=resolve;r.onerror=reject});await caches.open('v1')})()").await;
    let db = |operation| IpcCommand::Storage { scope: StorageScope::IndexedDb, op: StorageOp::IndexedDb { operation } };
    let put = d.handle_request(req(db(IndexedDbOp::Put { database: "coverage-db".into(), store: "items".into(), key: Some(serde_json::json!("k")), value: serde_json::json!({"v":7}) }), o.clone())).await;
    assert!(matches!(put, IpcResponse::Json { .. }));
    let got = d.handle_request(req(db(IndexedDbOp::Get { database: "coverage-db".into(), store: "items".into(), key: serde_json::json!("k") }), o.clone())).await;
    assert!(matches!(got, IpcResponse::Json { value } if value.to_string().contains("7")));
    for operation in [IndexedDbOp::Inspect { database: "coverage-db".into(), store: "items".into() }, IndexedDbOp::DeleteKey { database: "coverage-db".into(), store: "items".into(), key: serde_json::json!("k") }] {
        assert!(matches!(d.handle_request(req(db(operation), o.clone())).await, IpcResponse::Json { .. }));
    }
    let cache = d.handle_request(req(IpcCommand::Storage { scope: StorageScope::CacheStorage, op: StorageOp::CacheStorage { operation: CacheStorageOp::Inspect { cache: "v1".into(), url: format!("{base}/") } } }, o)).await;
    assert!(matches!(cache, IpcResponse::Json { .. }));
}

#[tokio::test]
async fn storage_state_save_and_load_plain_encrypted_tampered_and_missing() {
    let sandbox = TestSandbox::new("state-encryption-coverage");
    let base = web_fixture().await;
    let mut d = shared_daemon("storage-state-live").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await;
    let _ = crate::common::eval_text(&mut d, &o, "document.cookie='coverage_cookie=present';localStorage.setItem('coverage_key','coverage_value')").await;
    let mut encrypted_path = String::new();
    for encrypt in [false, true] {
        let path = sandbox.path().join(if encrypt { "encrypted-state.json" } else { "plain-state.json" }).display().to_string();
        if encrypt { encrypted_path = path.clone(); }
        assert!(matches!(d.handle_request(req(IpcCommand::StorageStateSave { path: path.clone(), encrypt }, o.clone())).await, IpcResponse::Json { .. }));
        let fresh = RequestOptions { session: Some(format!("restored-{}", encrypt)), ..o.clone() };
        let _ = d.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, fresh.clone())).await;
        assert!(matches!(d.handle_request(req(IpcCommand::StorageStateLoad { path }, fresh.clone())).await, IpcResponse::Text { .. }));
        let restored = crate::common::eval_text(&mut d, &fresh, "localStorage.getItem('coverage_key')").await;
        assert!(restored.contains("coverage_value"), "{restored}");
    }
    let mut bytes = std::fs::read(&encrypted_path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    std::fs::write(&encrypted_path, bytes).unwrap();
    assert!(matches!(d.handle_request(req(IpcCommand::StorageStateLoad { path: encrypted_path }, o.clone())).await, IpcResponse::Error { .. }));
    let bad = sandbox.path().join("absent.json").display().to_string();
    assert!(matches!(d.handle_request(req(IpcCommand::StorageStateLoad { path: bad }, o)).await, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn session_storage_mutations_are_visible_and_clearable() {
    let mut daemon = shared_daemon("storage-cover").await;
    let options = RequestOptions::default();
    let base = web_fixture().await;
    let _ = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, options.clone())).await;
    let set = daemon.handle_request(req(
        IpcCommand::Storage {
            scope: StorageScope::Session,
            op: StorageOp::Set { key: "coverage-key".into(), value: "coverage-value".into() },
        }, options.clone(),
    )).await;
    assert!(matches!(set, IpcResponse::Json { .. }));
    let get = daemon.handle_request(req(
        IpcCommand::Storage { scope: StorageScope::Session, op: StorageOp::Get { key: "coverage-key".into() } },
        options.clone(),
    )).await;
    assert!(matches!(get, IpcResponse::Json { value } if value.to_string().contains("coverage-value")));
    let clear = daemon.handle_request(req(
        IpcCommand::Storage { scope: StorageScope::Session, op: StorageOp::Clear }, options.clone(),
    )).await;
    assert!(matches!(clear, IpcResponse::Json { .. }));
    let missing = daemon.handle_request(req(
        IpcCommand::Storage { scope: StorageScope::Session, op: StorageOp::Get { key: "coverage-key".into() } }, options,
    )).await;
    assert!(matches!(missing, IpcResponse::Json { value } if value.is_null() || value.to_string().contains("null")));
}

#[tokio::test]
async fn cassette_status_tracks_recording_lifecycle() {
    let sandbox = farsite_testkit::TestSandbox::new("cassette-status");
    let mut daemon = shared_daemon("cassette-cover").await;
    let options = RequestOptions::default();
    let base = web_fixture().await;
    let _ = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, options.clone())).await;
    let status = |op| req(IpcCommand::Cassette { op }, options.clone());
    let IpcResponse::Json { value: idle } = daemon.handle_request(status(CassetteOp::Status)).await else { panic!("idle status response"); };
    assert_eq!(idle["recording"], false);
    let path = sandbox.path().join("capture.har").display().to_string();
    let IpcResponse::Json { value: started } = daemon.handle_request(status(CassetteOp::Record { path })).await else { panic!("record response"); };
    assert_eq!(started["recording"], true);
    let IpcResponse::Json { value: active } = daemon.handle_request(status(CassetteOp::Status)).await else { panic!("active status response"); };
    assert_eq!(active["recording"], true);
    let IpcResponse::Json { value: stopped } = daemon.handle_request(status(CassetteOp::Stop)).await else { panic!("stop response"); };
    assert!(stopped.is_object(), "{stopped:?}");
    let IpcResponse::Json { value: after } = daemon.handle_request(status(CassetteOp::Status)).await else { panic!("after status response"); };
    assert_eq!(after["recording"], false);
}

#[tokio::test]
async fn network_list_and_unknown_api_call_return_structured_results() {
    let mut daemon = shared_daemon("api-cover").await;
    let options = RequestOptions::default();
    let listed = daemon.handle_request(req(IpcCommand::Net { op: NetOp::List }, options.clone())).await;
    assert!(matches!(listed, IpcResponse::Json { value } if value.is_array() || value.is_object()));
    let api = daemon.handle_request(req(IpcCommand::ApiList, options.clone())).await;
    assert!(matches!(api, IpcResponse::Json { value } if value.is_array() || value.is_object()));
    let missing = daemon.handle_request(req(IpcCommand::ApiCall { id: u64::MAX, data: None, assertions: vec![] }, options)).await;
    assert!(matches!(missing, IpcResponse::Error { .. }));
}
