use crate::common::{eval_text, req, shared_daemon};
use farsite_proto::{ClipboardOp, EngineKind, InitScriptOp, IpcCommand, IpcResponse, RequestOptions, StorageOp, StorageScope};
use farsite_testkit::start_http_server;

fn installed_engines() -> Vec<EngineKind> {
    let mut engines = vec![EngineKind::Chrome];
    assert!(farsite_cdp::find_chrome_binary().is_some(), "Chrome is required");
    if farsite_bidi::find_firefox_binary().is_some() { engines.push(EngineKind::Firefox); }
    if farsite_webkit::find_webkit_binary(false).is_some() { engines.push(EngineKind::Webkit); }
    engines
}

#[tokio::test]
async fn storage_clipboard_and_init_scripts_work_on_installed_engines() {
    let base = start_http_server(|_, _| ("text/html; charset=utf-8", "<!doctype html><title>Advanced</title><body>ready</body>".into())).await;
    for engine in installed_engines() {
        let mut daemon = shared_daemon("multi-engine-advanced").await;
        let opts = RequestOptions { engine, ..RequestOptions::default() };
        assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone())).await, IpcResponse::Map(_)));
        let set = daemon.handle_request(req(IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Set { key: "parity".into(), value: "stored".into() } }, opts.clone())).await;
        assert!(!set.is_failure(), "{engine:?}: {set:?}");
        let got = daemon.handle_request(req(IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Get { key: "parity".into() } }, opts.clone())).await;
        assert!(matches!(got, IpcResponse::Json { ref value } if value["value"] == "stored"), "{engine:?}: {got:?}");
        let write = daemon.handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Write { text: "clipboard-value".into() } }, opts.clone())).await;
        assert!(!write.is_failure(), "{engine:?}: {write:?}");
        let read = daemon.handle_request(req(IpcCommand::Clipboard { op: ClipboardOp::Read }, opts.clone())).await;
        assert!(matches!(read, IpcResponse::Json { ref value } if value["text"] == "clipboard-value"), "{engine:?}: {read:?}");
        let added = daemon.handle_request(req(IpcCommand::InitScript { op: InitScriptOp::Add { script: "globalThis.__parityInit = 'loaded'".into() } }, opts.clone())).await;
        assert!(!added.is_failure(), "{engine:?}: {added:?}");
        assert!(matches!(daemon.handle_request(req(IpcCommand::Reload, opts.clone())).await, IpcResponse::Map(_)), "{engine:?}: reload after init script");
        assert!(eval_text(&mut daemon, &opts, "globalThis.__parityInit").await.contains("loaded"));
        let listed = daemon.handle_request(req(IpcCommand::InitScript { op: InitScriptOp::List }, opts)).await;
        assert!(matches!(listed, IpcResponse::Json { ref value } if value["scripts"].as_array().is_some_and(|items| !items.is_empty())), "{engine:?}: {listed:?}");
    }
}

#[tokio::test]
async fn worker_ids_are_reported_for_installed_engines() {
    let base = start_http_server(|_, _| ("text/html; charset=utf-8", "<!doctype html><script>new Worker(URL.createObjectURL(new Blob(['onmessage=()=>postMessage(1)'],{type:'text/javascript'})))</script>".into())).await;
    for engine in installed_engines() {
        let mut daemon = shared_daemon("multi-engine-workers").await;
        let opts = RequestOptions { engine, ..RequestOptions::default() };
        assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone())).await, IpcResponse::Map(_)));
        let workers = daemon.handle_request(req(IpcCommand::Workers, opts)).await;
        assert!(matches!(workers, IpcResponse::Json { ref value } if value["workers"].as_array().is_some_and(|items| items.iter().any(|worker| worker.get("worker_id").is_some()))), "{engine:?}: {workers:?}");
    }
}

#[tokio::test]
async fn dialogs_upload_emulate_clock_and_diff_shot_work_across_engines() {
    let sandbox = farsite_testkit::TestSandbox::new("advanced-parity");
    let file = sandbox.path().join("upload.txt");
    std::fs::write(&file, "upload").unwrap();
    let base = start_http_server(|_, _| ("text/html; charset=utf-8", "<!doctype html><input type=file><button onclick=\"confirm()\">go</button><body>ready</body>".into())).await;
    for engine in installed_engines() {
        let mut d = shared_daemon("advanced-parity").await;
        let o = RequestOptions { engine, ..Default::default() };
        let _ = d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await;
        let _ = d.handle_request(req(IpcCommand::Dialog { action: farsite_proto::DialogAction::Dismiss, prompt: None }, o.clone())).await;
        let _ = eval_text(&mut d, &o, "document.querySelector('button').click()").await;
        let found = d.handle_request(req(IpcCommand::FindSelector { selector: "input[type=file]".into(), xpath: false, limit: 1, pierce_shadow: true }, o.clone())).await;
        let IpcResponse::Json { value } = found else { panic!("{engine:?}: file input find: {found:?}") };
        let target: farsite_proto::SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
        let up = d.handle_request(req(IpcCommand::Act { target, action: farsite_proto::ActionOp::Upload { path: file.display().to_string() }, adaptive_key: None }, o.clone())).await;
        assert!(!up.is_failure(), "{engine:?}: {up:?}");
        for op in [farsite_proto::ClockOp::Freeze { timestamp_ms: Some(1_700_000_000_000) }, farsite_proto::ClockOp::FastForward { ms: 1000 }, farsite_proto::ClockOp::Resume] { let _ = d.handle_request(req(IpcCommand::Clock { op }, o.clone())).await; }
        let _ = d.handle_request(req(IpcCommand::Emulate(farsite_proto::EmulateConfig { color_scheme: Some("dark".into()), ..Default::default() }), o.clone())).await;
        let path = sandbox.path().join(format!("base-{engine:?}.png"));
        let _ = d.handle_request(req(IpcCommand::Shot(farsite_proto::ShotOptions { out: Some(path.display().to_string()), ..Default::default() }), o.clone())).await;
        let _ = eval_text(&mut d, &o, "document.body.style.cssText='background:#000;color:#fff;font-size:64px'").await;
        let diff = d.handle_request(req(IpcCommand::DiffShot { baseline: path.display().to_string(), threshold: 0.0, out: None, base64: false, mask: vec![] }, o)).await;
        assert!(matches!(diff, IpcResponse::Json { ref value } if value["match"] == false), "{engine:?}: {diff:?}");
    }
}

#[tokio::test]
async fn encrypted_storage_state_and_worker_eval_parity_across_engines() {
    let sandbox = farsite_testkit::TestSandbox::new("encrypted-worker-parity");
    let base = farsite_testkit::start_route_server(|path, _| if path == "/worker.js" { farsite_testkit::RouteResponse { status: "200 OK", content_type: "application/javascript", headers: Vec::new(), body: "onmessage=()=>{}".into() } } else { farsite_testkit::RouteResponse::html("200 OK", "<script>new Worker('/worker.js')</script>") }).await;
    for engine in installed_engines() {
        let mut d = shared_daemon("encrypted-worker-parity").await;
        let o = RequestOptions { engine, ..Default::default() };
        let _ = d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await;
        let _ = eval_text(&mut d, &o, "localStorage.setItem('enc','ok')").await;
        let path = sandbox.path().join(format!("state-{engine:?}.json")).display().to_string();
        let _ = d.handle_request(req(IpcCommand::StorageStateSave { path: path.clone(), encrypt: true }, o.clone())).await;
        let _ = d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await;
        let _ = d.handle_request(req(IpcCommand::StorageStateLoad { path }, o.clone())).await;
        assert_eq!(eval_text(&mut d, &o, "localStorage.getItem('enc')").await, "ok");
        let workers = d.handle_request(req(IpcCommand::Workers, o.clone())).await;
        let IpcResponse::Json { value } = workers else { panic!("workers: {workers:?}") };
        let id = value["workers"][0]["worker_id"].as_str().unwrap().to_owned();
        let got = d.handle_request(req(IpcCommand::WorkerEval { worker_id: id, expr: "1+1".into() }, o)).await;
        assert_eq!(!got.is_failure(), engine != EngineKind::Firefox, "{engine:?}: {got:?}");
    }
}

#[tokio::test]
async fn firefox_raw_bidi_passthrough_and_invalid_method_error() {
    if !installed_engines().contains(&EngineKind::Firefox) { return; }
    let mut d = shared_daemon("raw-bidi").await;
    let o = RequestOptions { engine: EngineKind::Firefox, ..Default::default() };
    let _ = d.handle_request(req(IpcCommand::Open { url: "about:blank".into(), headed: false }, o.clone())).await;
    let good = d.handle_request(req(IpcCommand::Bidi { method: "session.status".into(), params: serde_json::json!({}) }, o.clone())).await;
    assert!(matches!(good, IpcResponse::Json { .. }));
    let bad = d.handle_request(req(IpcCommand::Bidi { method: "noSuch.method".into(), params: serde_json::json!({}) }, o)).await;
    assert!(matches!(bad, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn firefox_profile_dir_persists_local_storage_across_restart() {
    if !installed_engines().contains(&EngineKind::Firefox) { return; }
    let sandbox = farsite_testkit::TestSandbox::new("firefox-profile-persist");
    let profile = sandbox.path().join("profile").display().to_string();
    let base = start_http_server(|_, _| ("text/html; charset=utf-8", "<!doctype html><body>profile</body>".into())).await;
    let opts = RequestOptions { engine: EngineKind::Firefox, profile_dir: Some(profile), ..Default::default() };
    let mut d = crate::common::standalone_daemon(&sandbox);
    let _ = d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, opts.clone())).await;
    let _ = d.handle_request(req(IpcCommand::Eval { expression: "localStorage.setItem('ff_persist','42'); 'ok'".into() }, opts.clone())).await;
    d.shutdown().await;
    let mut d2 = crate::common::standalone_daemon(&sandbox);
    let _ = d2.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await;
    let stored = d2.handle_request(req(IpcCommand::Eval { expression: "localStorage.getItem('ff_persist')".into() }, opts.clone())).await;
    assert!(matches!(stored, IpcResponse::Text { ref content } if content == "42"), "firefox profile storage: {stored:?}");
    d2.shutdown().await;
}
