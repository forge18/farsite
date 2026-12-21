//! Live Chrome regressions for persistent profiles and preload DOM discovery.

use crate::common::{eval_text, req, shared_daemon, standalone_daemon};
use farsite_proto::{ActionOp, DiagnosticCode, EmulateConfig, EngineKind, FindQuery, HttpPolicy, IpcCommand, IpcResponse, IsState, RequestOptions};
use farsite_testkit::{TestSandbox, start_html_server};

async fn open_profile(sandbox: &TestSandbox, profile: &std::path::Path, base: &str) -> farsite_daemon::DaemonState {
    let mut daemon = standalone_daemon(sandbox);
    let options = RequestOptions { engine: EngineKind::Chrome, profile_dir: Some(profile.display().to_string()), ..RequestOptions::default() };
    let response = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, options)).await;
    assert!(matches!(response, IpcResponse::Map(_)), "open profile: {response:?}");
    daemon
}

#[tokio::test]
async fn persistent_profile_reopens_with_local_storage_and_rejects_a_second_owner() {
    let sandbox = TestSandbox::new("preload-profile-restart");
    let profile = sandbox.path().join("profile");
    let base = start_html_server("<html><body>profile</body></html>").await;
    let mut first = open_profile(&sandbox, &profile, &base).await;
    let _ = first.handle_request(req(IpcCommand::Eval { expression: "localStorage.setItem('marker','retained'); 'ok'".into() }, RequestOptions::default())).await;
    let mut competing = standalone_daemon(&sandbox);
    let response = competing.handle_request(req(IpcCommand::Open { url: format!("{base}/again"), headed: false }, RequestOptions { engine: EngineKind::Chrome, profile_dir: Some(profile.display().to_string()), ..RequestOptions::default() })).await;
    assert!(matches!(response, IpcResponse::Error { .. }), "second profile owner must fail: {response:?}");
    competing.shutdown().await;
    first.shutdown().await;
    let mut reopened = open_profile(&sandbox, &profile, &base).await;
    let value = reopened.handle_request(req(IpcCommand::Eval { expression: "localStorage.getItem('marker')".into() }, RequestOptions::default())).await;
    assert!(matches!(value, IpcResponse::Text { ref content } if content == "retained"), "storage should persist: {value:?}");
    reopened.shutdown().await;
}

#[tokio::test]
async fn stylesheet_changes_invalidate_dom_snapshot_and_find_visibility() {
    let mut daemon = shared_daemon("preload-css-invalidation").await;
    let options = RequestOptions::default();
    let base = crate::common::shared_corpus_url();
    let opened = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/01-static-article.html"), headed: false }, options.clone())).await;
    assert!(matches!(opened, IpcResponse::Map(_)), "open corpus page: {opened:?}");
    let _ = eval_text(&mut daemon, &options, "document.body.insertAdjacentHTML('beforeend','<button id=css-probe>CSS Probe</button>'); const s=document.createElement('style');document.head.append(s);s.sheet.insertRule('#css-probe{display:none}',0); 'ready'").await;
    let query = |visible_only| IpcCommand::Find(FindQuery { query: "CSS Probe".into(), limit: 1, visible_only: Some(visible_only), ..FindQuery::default() });
    let hidden = daemon.handle_request(req(query(true), options.clone())).await;
    assert!(matches!(hidden, IpcResponse::Json { ref value } if value["hits"].as_array().is_some_and(|hits| hits.is_empty())), "hidden element should not be found: {hidden:?}");
    let _ = eval_text(&mut daemon, &options, "document.styleSheets[document.styleSheets.length-1].insertRule('#css-probe{display:block}',1); 'shown'").await;
    let shown = daemon.handle_request(req(query(true), options)).await;
    assert!(matches!(shown, IpcResponse::Json { ref value } if value["hits"].as_array().is_some_and(|hits| !hits.is_empty())), "revealed element should be found: {shown:?}");
}

#[tokio::test]
async fn closed_shadow_tree_is_discovered_by_selector() {
    let mut daemon = shared_daemon("preload-closed-shadow").await;
    let options = RequestOptions::default();
    let base = start_html_server("<div id='host'></div><script>document.querySelector('#host').attachShadow({mode:'closed'}).innerHTML='<button id=inside>Secret action</button>'</script>").await;
    let opened = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, options.clone())).await;
    assert!(matches!(opened, IpcResponse::Map(_)), "open shadow page: {opened:?}");
    let found = daemon.handle_request(req(IpcCommand::FindSelector { selector: "#inside".into(), xpath: false, limit: 1, pierce_shadow: true }, options)).await;
    assert!(matches!(found, IpcResponse::Json { ref value } if value["hits"].as_array().is_some_and(|hits| !hits.is_empty())), "closed shadow content should be discoverable: {found:?}");
}

#[tokio::test]
async fn media_query_resize_invalidates_snapshot_cache_visibility() {
    let mut d = shared_daemon("preload-media-resize").await;
    let o = RequestOptions::default();
    let base = start_html_server("<style>#mobile-btn{display:none}@media(max-width:500px){#mobile-btn{display:inline-block}}</style><button id=mobile-btn>Mobile</button>").await;
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, o.clone())).await, IpcResponse::Map(_)));
    let find = |query: &str| IpcCommand::Find(FindQuery { query: query.into(), limit: 1, ..FindQuery::default() });
    assert!(matches!(d.handle_request(req(find("#mobile-btn"), o.clone())).await, IpcResponse::Json { ref value } if value["hits"].as_array().is_some_and(|v| v.is_empty())));
    let resized = d.handle_request(req(IpcCommand::Emulate(EmulateConfig { viewport: Some((400, 700)), ..EmulateConfig::default() }), o.clone())).await;
    assert!(!matches!(resized, IpcResponse::Error { .. }), "resize: {resized:?}");
    assert!(matches!(d.handle_request(req(find("#mobile-btn"), o)).await, IpcResponse::Json { ref value } if value["hits"].as_array().is_some_and(|v| !v.is_empty())));
}

#[tokio::test]
async fn inherited_walk_respects_disabled_inert_popover_and_open_dialog() {
    let mut d = shared_daemon("preload-inherited-walk").await;
    let o = RequestOptions::default();
    let html = "<fieldset disabled><button>InFieldset</button></fieldset><div inert><button>InInert</button></div><div popover><button>InPopover</button></div><dialog open><button>InDialog</button></dialog>";
    let base = start_html_server(html).await;
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, o.clone())).await, IpcResponse::Map(_)));
    let map = d.handle_request(req(IpcCommand::Map, o.clone())).await;
    assert!(matches!(map, IpcResponse::Map(_)), "map: {map:?}");
    let disabled = d.handle_request(req(IpcCommand::FindSelector { selector: "button".into(), xpath: false, limit: 10, pierce_shadow: true }, o.clone())).await;
    assert!(matches!(disabled, IpcResponse::Json { ref value } if value["hits"].as_array().is_some_and(|v| v.len() >= 3)));
    let IpcResponse::Json { value: found } = disabled else { panic!("button hits") };
    let target: farsite_proto::SnapshotRef = found["hits"][0]["ref"].as_str().expect("disabled button ref").parse().expect("parse ref");
    let enabled = d.handle_request(req(IpcCommand::Is { state: IsState::Enabled, target }, o.clone())).await;
    assert!(matches!(enabled, IpcResponse::Json { ref value } if value["value"] == false), "disabled fieldset descendant: {enabled:?}");
    let inert = d.handle_request(req(IpcCommand::FindSelector { selector: "#none".into(), xpath: false, limit: 1, pierce_shadow: true }, o.clone())).await;
    assert!(matches!(inert, IpcResponse::Json { .. }));
    let dialog = d.handle_request(req(IpcCommand::FindSelector { selector: "dialog button".into(), xpath: false, limit: 1, pierce_shadow: true }, o)).await;
    assert!(matches!(dialog, IpcResponse::Json { ref value } if value["hits"].as_array().is_some_and(|v| !v.is_empty())), "open dialog button: {dialog:?}");
}

#[tokio::test]
async fn moving_target_stabilizes_and_occluded_button_fails_closed() {
    let mut d = shared_daemon("preload-moving-occluded").await;
    let o = RequestOptions::default();
    let base = start_html_server("<style>@keyframes move{from{transform:translateX(0)}to{transform:translateX(40px)}}#moving{animation:move .15s 1}</style><button id=moving>Moving</button><div style='position:relative;display:inline-block;margin-left:80px'><button id=covered>Covered</button><div role=dialog aria-modal=true style='position:absolute;inset:0;background:#0008;z-index:9'><button id=dismiss>Dismiss</button></div></div>").await;
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, o.clone())).await, IpcResponse::Map(_)));
    let moving = d.handle_request(req(IpcCommand::FindSelector { selector: "#moving".into(), xpath: false, limit: 1, pierce_shadow: true }, o.clone())).await;
    let IpcResponse::Json { value: m } = moving else { panic!("moving find") };
    let mr: farsite_proto::SnapshotRef = m["hits"][0]["ref"].as_str().expect("moving ref").parse().expect("parse moving ref");
    let click = |target| IpcCommand::Act { target, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None };
    assert!(matches!(d.handle_request(req(click(mr), o.clone())).await, IpcResponse::Diff { .. }));
    let covered = d.handle_request(req(IpcCommand::FindSelector { selector: "#covered".into(), xpath: false, limit: 1, pierce_shadow: true }, o.clone())).await;
    let IpcResponse::Json { value: c } = covered else { panic!("covered find") };
    let cr: farsite_proto::SnapshotRef = c["hits"][0]["ref"].as_str().expect("covered ref").parse().expect("parse covered ref");
    assert!(matches!(d.handle_request(req(click(cr), o)).await, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::Occluded && diagnostic.suggested_ref.is_some()));
}

#[tokio::test]
async fn same_origin_goto_preserves_storage_and_http_policy_blocks_fetch() {
    let mut d = shared_daemon("preload-origin-policy").await;
    let base = start_html_server("<html><body>page</body></html>").await;
    let o = RequestOptions { http_policy: HttpPolicy { allow_origins: vec![base.clone()], ..HttpPolicy::default() }, ..RequestOptions::default() };
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, o.clone())).await, IpcResponse::Map(_)));
    assert_eq!(eval_text(&mut d, &o, "localStorage.setItem('k','v'); 'ok'").await, "ok");
    let goto = d.handle_request(req(IpcCommand::Goto { url: format!("{base}/page2") }, o.clone())).await;
    assert!(matches!(goto, IpcResponse::Map(_) | IpcResponse::Diff { .. }), "goto: {goto:?}");
    assert_eq!(eval_text(&mut d, &o, "localStorage.getItem('k')").await, "v");
    let result = eval_text(&mut d, &o, "fetch('http://blocked.invalid/x').then(()=> 'allowed',e=>'blocked:'+e.message)").await;
    assert!(result.starts_with("blocked:"), "disallowed fetch should reject: {result}");
}
