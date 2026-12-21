use super::common::{req, standalone_daemon};
use farsite_proto::{EnvOp, ExportFormat, ExtensionOp, ExtractFormat, IpcCommand, IpcResponse, RecipeExportFormat, RequestOptions, SnapshotRef, VaultOp};
use farsite_testkit::{RouteResponse, start_route_server};

#[tokio::test]
async fn environment_values_can_be_set_read_list_and_cleared() {
    let sandbox = farsite_testkit::TestSandbox::new("env-coverage");
    let mut daemon = standalone_daemon(&sandbox);
    let options = RequestOptions::default();
    let call = |op| req(IpcCommand::Env { op }, options.clone());
    let set = daemon.handle_request(call(EnvOp::Set { key: "COVERAGE_ENV".into(), value: "visible".into() })).await;
    assert!(matches!(set, IpcResponse::Text { .. }));
    let get = daemon.handle_request(call(EnvOp::Get { key: "COVERAGE_ENV".into() })).await;
    assert!(matches!(get, IpcResponse::Json { value } if value.to_string().contains("visible")));
    let list = daemon.handle_request(call(EnvOp::List)).await;
    assert!(matches!(list, IpcResponse::Json { value } if value.to_string().contains("COVERAGE_ENV")));
    let clear = daemon.handle_request(call(EnvOp::Clear)).await;
    assert!(matches!(clear, IpcResponse::Text { .. }));
    let missing = daemon.handle_request(call(EnvOp::Get { key: "COVERAGE_ENV".into() })).await;
    assert!(matches!(missing, IpcResponse::Json { value } if !value.to_string().contains("visible")));
    daemon.shutdown().await;
}

#[tokio::test]
async fn doctor_and_log_commands_report_daemon_data() {
    let sandbox = farsite_testkit::TestSandbox::new("admin-coverage");
    let mut daemon = standalone_daemon(&sandbox);
    let options = RequestOptions::default();
    let doctor = daemon.handle_request(req(IpcCommand::Doctor, options.clone())).await;
    let IpcResponse::Json { value } = doctor else { panic!("doctor JSON response"); };
    assert!(value["browsers"].is_array());
    assert_eq!(value["browsers"].as_array().unwrap().len(), 3);
    let logs = daemon.handle_request(req(IpcCommand::DaemonLogs { lines: Some(2) }, options)).await;
    let IpcResponse::Json { value } = logs else { panic!("logs JSON response"); };
    assert!(value["lines"].is_array());
    assert!(value["count"].as_u64().unwrap() <= 2);
    daemon.shutdown().await;
}

#[tokio::test]
async fn environment_load_rejects_a_missing_file() {
    let sandbox = farsite_testkit::TestSandbox::new("env-load-missing");
    let mut daemon = standalone_daemon(&sandbox);
    let missing = sandbox.path().join("absent.env").display().to_string();
    let response = daemon.handle_request(req(
        IpcCommand::Env { op: EnvOp::Load { path: missing } }, RequestOptions::default(),
    )).await;
    assert!(matches!(response, IpcResponse::Error { .. }));
    daemon.shutdown().await;
}

#[tokio::test]
async fn vault_set_totp_list_fill_totp_origin_block_and_delete() {
    let sandbox = farsite_testkit::TestSandbox::new("vault-totp");
    let base = start_route_server(|_, _| RouteResponse::html("200 OK", "<input id='code'>")).await;
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions::default();
    let _ = daemon.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, opts.clone())).await;
    let found = daemon.handle_request(req(IpcCommand::Find(farsite_proto::FindQuery { query: "#code".into(), limit: 1, ..Default::default() }), opts.clone())).await;
    let target: SnapshotRef = match found { IpcResponse::Json { value } => value["hits"][0]["ref"].as_str().unwrap().parse().unwrap(), other => panic!("{other:?}") };
    for op in [VaultOp::Set { name: "user".into(), value: "alice".into(), origin: Some(base.clone()) }, VaultOp::SetTotp { name: "otp".into(), secret: "JBSWY3DPEHPK3PXP".into(), digits: 6, period: 30, origin: Some(base.clone()) }] {
        assert!(!daemon.handle_request(req(IpcCommand::Vault { op }, opts.clone())).await.is_failure());
    }
    let listed = daemon.handle_request(req(IpcCommand::Vault { op: VaultOp::List }, opts.clone())).await;
    assert!(matches!(listed, IpcResponse::Json { value } if !value.to_string().contains("JBSWY3DPEHPK3PXP")));
    let filled = daemon.handle_request(req(IpcCommand::Vault { op: VaultOp::FillTotp { name: "otp".into(), target } }, opts.clone())).await;
    assert!(!filled.is_failure(), "{filled:?}");
    let code = daemon.handle_request(req(IpcCommand::Eval { expression: "document.querySelector('#code').value".into() }, opts.clone())).await;
    assert!(matches!(code, IpcResponse::Text { content } if content.trim_matches('"').chars().all(|c| c.is_ascii_digit()) && content.trim_matches('"').len() == 6));
    let other = start_route_server(|_, _| RouteResponse::html("200 OK", "<input id='code'>")).await;
    let _ = daemon.handle_request(req(IpcCommand::Open { url: other, headed: false }, opts.clone())).await;
    let denied = daemon.handle_request(req(IpcCommand::Vault { op: VaultOp::FillTotp { name: "otp".into(), target } }, opts.clone())).await;
    assert!(matches!(denied, IpcResponse::Error { .. }));
    let deleted = daemon.handle_request(req(IpcCommand::Vault { op: VaultOp::Delete { name: "otp".into() } }, opts.clone())).await;
    assert!(!deleted.is_failure());
    daemon.shutdown().await;
}

#[tokio::test]
async fn export_recipe_json_and_auto_export_format() {
    let sandbox = farsite_testkit::TestSandbox::new("json-export");
    let base = start_route_server(|_, _| RouteResponse::html("200 OK", "<button>Save</button><ul><li>one</li><li>two</li><li>three</li></ul><table><tr><th>Name</th></tr><tr><td>Ada</td></tr></table>")).await;
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions::default();
    let _ = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await;
    let found = daemon.handle_request(req(IpcCommand::Find(farsite_proto::FindQuery { query: "Save".into(), limit: 1, ..Default::default() }), opts.clone())).await;
    let target: SnapshotRef = match found { IpcResponse::Json { value } => value["hits"][0]["ref"].as_str().unwrap().parse().unwrap(), other => panic!("{other:?}") };
    let _ = daemon.handle_request(req(IpcCommand::Act { target, action: farsite_proto::ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, opts.clone())).await;
    let path = sandbox.path().join("recipe.json");
    let response = daemon.handle_request(req(IpcCommand::ExportRecipe { path: path.display().to_string(), format: RecipeExportFormat::Json }, opts.clone())).await;
    assert!(!response.is_failure());
    assert!(serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(path).unwrap()).unwrap()["steps"].is_array());
    let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Map, opts.clone())).await else { panic!("map response"); };
    let list = map.regions.iter().find(|region| region.kind == farsite_proto::RegionKind::List).expect("list region").id;
    let table = map.regions.iter().find(|region| region.kind == farsite_proto::RegionKind::Table).expect("table region").id;
    let collect = daemon.handle_request(req(IpcCommand::Collect { list, limit: Some(5), out: Some(sandbox.path().join("list.json").display().to_string()), format: Some(ExportFormat::Auto), schema: None, scroll_all: false, next_ref: None, max_pages: None }, opts.clone())).await;
    let extract = daemon.handle_request(req(IpcCommand::Extract { region: table, format: ExtractFormat::Csv, schema: None, out: Some(sandbox.path().join("table.csv").display().to_string()) }, opts)).await;
    assert!(!collect.is_failure());
    assert!(!extract.is_failure());
    daemon.shutdown().await;
}

#[tokio::test]
async fn chrome_mv3_extension_list_eval_and_open_popup() {
    let sandbox = farsite_testkit::TestSandbox::new("mv3-extension");
    let ext = sandbox.path().join("extension");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(ext.join("manifest.json"), r#"{"manifest_version":3,"name":"Coverage","version":"1.0","background":{"service_worker":"coverage_sw.js"},"action":{"default_popup":"popup.html"}}"#).unwrap();
    std::fs::write(ext.join("coverage_sw.js"), "globalThis.coverageValue = 42;").unwrap();
    std::fs::write(ext.join("popup.html"), "<title>Popup</title><body>ready</body>").unwrap();
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions { extensions: vec![ext.display().to_string()], ..RequestOptions::default() };
    let base = start_route_server(|_, _| RouteResponse::html("200 OK", "<title>Extension host</title>")).await;
    let _ = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await;
    let listed = daemon.handle_request(req(IpcCommand::Extension { op: ExtensionOp::List }, opts.clone())).await;
    let id = match listed {
        IpcResponse::Json { value } => value["targets"].as_array().unwrap().iter()
            .find(|t| t["url"].as_str().is_some_and(|u| u.ends_with("/coverage_sw.js")))
            .unwrap_or_else(|| panic!("coverage extension missing from {value:?}"))["extension_id"]
            .as_str().unwrap().to_owned(),
        other => panic!("{other:?}"),
    };
    assert!(!daemon.handle_request(req(IpcCommand::Extension { op: ExtensionOp::Eval { target: Some(id.clone()), expr: "1 + 41".into() } }, opts.clone())).await.is_failure());
    let popup = daemon.handle_request(req(IpcCommand::Extension { op: ExtensionOp::OpenPopup { extension_id: id, path: None } }, opts)).await;
    assert!(!popup.is_failure(), "open popup failed: {popup:?}");
    daemon.shutdown().await;
}

#[tokio::test]
async fn chrome_workers_list_worker_eval_and_unknown_worker_error() {
    let sandbox = farsite_testkit::TestSandbox::new("worker-eval");
    let base = start_route_server(|path, _| if path == "/worker.js" { RouteResponse::text("200 OK", "onmessage = () => {}; ") } else { RouteResponse::html("200 OK", "<script>new Worker('/worker.js')</script>") }).await;
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions::default();
    let _ = daemon.handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone())).await;
    let listed = daemon.handle_request(req(IpcCommand::Workers, opts.clone())).await;
    let worker_id = match listed { IpcResponse::Json { value } => value["workers"][0]["worker_id"].as_str().unwrap().to_owned(), other => panic!("{other:?}") };
    let value = daemon.handle_request(req(IpcCommand::WorkerEval { worker_id, expr: "1 + 41".into() }, opts.clone())).await;
    assert!(matches!(value, IpcResponse::Text { content } if content.contains("42")));
    let missing = daemon.handle_request(req(IpcCommand::WorkerEval { worker_id: "missing".into(), expr: "1".into() }, opts)).await;
    assert!(matches!(missing, IpcResponse::Error { .. }));
    daemon.shutdown().await;
}

#[tokio::test]
async fn chrome_raw_cdp_passthrough_succeeds_and_rejects_invalid_method() {
    let sandbox = farsite_testkit::TestSandbox::new("raw-cdp");
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions::default();
    let _ = daemon.handle_request(req(IpcCommand::Open { url: "about:blank".into(), headed: false }, opts.clone())).await;
    let good = daemon.handle_request(req(IpcCommand::Cdp { method: "Runtime.evaluate".into(), params: serde_json::json!({"expression":"6 * 7","returnByValue":true}) }, opts.clone())).await;
    assert!(matches!(good, IpcResponse::Json { ref value } if value.to_string().contains("42")));
    let bad = daemon.handle_request(req(IpcCommand::Cdp { method: "NoSuchDomain.nope".into(), params: serde_json::json!({}) }, opts)).await;
    assert!(matches!(bad, IpcResponse::Error { .. }));
    daemon.shutdown().await;
}
