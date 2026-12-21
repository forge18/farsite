use crate::common::{eval_text, req, shared_daemon};
use farsite_proto::{ActionOp, EngineKind, ExtractFormat, IpcCommand, IpcResponse, RequestOptions, SnapshotRef};
use farsite_testkit::start_http_server;

fn installed_engines() -> Vec<EngineKind> {
    let mut engines = vec![EngineKind::Chrome];
    assert!(farsite_cdp::find_chrome_binary().is_some(), "Chrome is required");
    if farsite_bidi::find_firefox_binary().is_some() {
        engines.push(EngineKind::Firefox);
    }
    if farsite_webkit::find_webkit_binary(false).is_some() {
        engines.push(EngineKind::Webkit);
    }
    engines
}

#[tokio::test]
async fn cross_origin_iframe_eval_find_extract_and_click_work_across_engines() {
    let child = start_http_server(|_, _| ("text/html; charset=utf-8", "<link rel=icon href=data:,><button id='child' onclick=\"this.textContent='clicked'\">ready</button>".into())).await;
    let child = child.replace("127.0.0.1", "localhost");
    let parent = start_http_server(move |_, _| ("text/html; charset=utf-8", format!("<link rel=icon href=data:,><iframe src='{child}/frame'></iframe>"))).await;
    for engine in installed_engines() {
        let mut daemon = shared_daemon("iframe-parity").await;
        let opts = RequestOptions { engine, ..RequestOptions::default() };
        let open = daemon.handle_request(req(IpcCommand::Open { url: format!("{parent}/"), headed: false }, opts.clone())).await;
        assert!(!open.is_failure(), "{engine:?}: {open:?}");
        let frame = RequestOptions { frame: Some(1), ..opts.clone() };
        assert!(eval_text(&mut daemon, &frame, "window !== window.top").await.contains("true"));
        let found = daemon.handle_request(req(IpcCommand::FindSelector { selector: "#child".into(), xpath: false, limit: 1, pierce_shadow: true }, frame.clone())).await;
        let IpcResponse::Json { value } = found else { panic!("{engine:?}: find child failed: {found:?}") };
        let target: SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
        let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Map, frame.clone())).await else { panic!("{engine:?}: frame map failed") };
        let extracted = daemon.handle_request(req(IpcCommand::Extract { region: map.regions[0].id, format: ExtractFormat::Md, schema: None, out: None }, frame.clone())).await;
        assert!(!extracted.is_failure(), "{engine:?}: {extracted:?}");
        let click = daemon.handle_request(req(IpcCommand::Act { target, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, frame.clone())).await;
        assert!(!click.is_failure(), "{engine:?}: {click:?}");
        assert!(eval_text(&mut daemon, &frame, "document.querySelector('#child').textContent").await.contains("clicked"));
    }
}

#[tokio::test]
async fn navigation_inspection_and_shadow_discovery_match_on_installed_engines() {
    let base = start_http_server(|path, _| match path {
        "/next" => ("text/html; charset=utf-8", "<title>Next</title><p>second page</p>".into()),
        _ => ("text/html; charset=utf-8", r#"<!doctype html><title>Parity</title><main><button id="go">Go</button><div id="host"></div><script>const h=document.querySelector('#host');h.attachShadow({mode:'open'}).innerHTML='<button id="open">Open</button>';const c=document.createElement('div');c.id='closed';c.attachShadow({mode:'closed'}).innerHTML='<button id="shut">Closed</button>';document.body.append(c)</script></main>"#.into()),
    }).await;
    for engine in installed_engines() {
        let mut daemon = shared_daemon("multi-engine-core").await;
        let opts = RequestOptions { engine, ..RequestOptions::default() };
        let opened = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone())).await;
        assert!(matches!(opened, IpcResponse::Map(_)), "{engine:?}: {opened:?}");
        assert!(eval_text(&mut daemon, &opts, "document.title").await.contains("Parity"));
        assert!(matches!(daemon.handle_request(req(IpcCommand::Goto { url: format!("{base}/next") }, opts.clone())).await, IpcResponse::Map(_)));
        assert!(matches!(daemon.handle_request(req(IpcCommand::Back, opts.clone())).await, IpcResponse::Map(_)));
        assert!(matches!(daemon.handle_request(req(IpcCommand::Forward, opts.clone())).await, IpcResponse::Map(_)));
        assert!(matches!(daemon.handle_request(req(IpcCommand::Reload, opts.clone())).await, IpcResponse::Map(_)));
        assert!(matches!(daemon.handle_request(req(IpcCommand::Back, opts.clone())).await, IpcResponse::Map(_)));
        let map = daemon.handle_request(req(IpcCommand::Map, opts.clone())).await;
        assert!(matches!(map, IpcResponse::Map(_)), "{engine:?}: {map:?}");
        let found = daemon.handle_request(req(IpcCommand::FindSelector { selector: "#open".into(), xpath: false, limit: 1, pierce_shadow: true }, opts.clone())).await;
        assert!(matches!(found, IpcResponse::Json { .. }), "{engine:?}: shadow find: {found:?}");
        assert!(eval_text(&mut daemon, &opts, "document.querySelector('#host').shadowRoot.querySelector('#open').textContent").await.contains("Open"));
    }
}

#[tokio::test]
async fn self_closing_cross_origin_oauth_popup_returns_to_opener_across_engines() {
    let popup = start_http_server(|_, _| ("text/html; charset=utf-8", "<button id='approve' onclick=\"window.opener.postMessage('approved','*');window.close()\">Approve</button>".into())).await;
    let popup = popup.replace("127.0.0.1", "localhost");
    let parent = start_http_server(move |_, _| ("text/html; charset=utf-8", format!("<button id='open' onclick=\"window.open('{popup}/oauth')\">OpenPopup</button><script>window.addEventListener('message',e=>window.__oauth=e.data)</script>"))).await;
    for engine in installed_engines() {
        let mut daemon = shared_daemon("oauth-popup-parity").await;
        let opts = RequestOptions { engine, ..RequestOptions::default() };
        let IpcResponse::Map(opened) = daemon.handle_request(req(IpcCommand::Open { url: format!("{parent}/"), headed: false }, opts.clone())).await else { panic!("{engine:?}: opener did not open") };
        let opener = opened.tab_id;
        let found = daemon.handle_request(req(IpcCommand::FindSelector { selector: "#open".into(), xpath: false, limit: 1, pierce_shadow: true }, opts.clone())).await;
        let IpcResponse::Json { value } = found else { panic!("expected OpenPopup selector: {found:?}") };
        let target: SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
        let popup_opts = RequestOptions { wait_popup: true, popup_timeout_ms: Some(5000), ..opts.clone() };
        let opened = daemon.handle_request(req(IpcCommand::Act { target, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, popup_opts)).await;
        let IpcResponse::Json { value } = opened else { panic!("{engine:?}: popup did not open: {opened:?}") };
        assert!(value["popup_tab_id"].as_u64().is_some(), "{engine:?}: {value:?}");
        let approve = daemon.handle_request(req(IpcCommand::FindSelector { selector: "#approve".into(), xpath: false, limit: 1, pierce_shadow: true }, opts.clone())).await;
        let IpcResponse::Json { value } = approve else { panic!("{engine:?}: approval selector: {approve:?}") };
        let target: SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
        let clicked = daemon.handle_request(req(IpcCommand::Act { target, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, opts.clone())).await;
        assert!(matches!(clicked, IpcResponse::Diff { .. }), "{engine:?}: {clicked:?}");
        daemon.handle_request(req(IpcCommand::Tab { op: farsite_proto::TabOp::Switch { tab: opener } }, opts.clone())).await;
        assert_eq!(eval_text(&mut daemon, &opts, "window.__oauth").await, "approved");
    }
}

#[tokio::test]
async fn closed_shadow_dom_click_works_across_engines() {
    let page = start_http_server(|_, _| ("text/html; charset=utf-8", "<div id='host'></div><script>document.querySelector('#host').attachShadow({mode:'closed'}).innerHTML='<button id=sb onclick=\"window.__hits=(window.__hits||0)+1\">ShadowBtn</button>'</script>".into())).await;
    for engine in installed_engines() {
        let mut daemon = shared_daemon("closed-shadow-click-parity").await;
        let opts = RequestOptions { engine, ..RequestOptions::default() };
        daemon.handle_request(req(IpcCommand::Open { url: format!("{page}/"), headed: false }, opts.clone())).await;
        let found = daemon.handle_request(req(IpcCommand::FindSelector { selector: "#sb".into(), xpath: false, limit: 1, pierce_shadow: true }, opts.clone())).await;
        let IpcResponse::Json { value } = found else { panic!("{engine:?}: shadow button not found: {found:?}") };
        let target: SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
        let clicked = daemon.handle_request(req(IpcCommand::Act { target, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, opts.clone())).await;
        assert!(matches!(clicked, IpcResponse::Diff { .. }), "{engine:?}: {clicked:?}");
        assert_eq!(eval_text(&mut daemon, &opts, "String(window.__hits)").await, "1");
    }
}
