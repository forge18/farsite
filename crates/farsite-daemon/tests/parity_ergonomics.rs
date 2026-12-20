use farsite_daemon::widgets::{
    DateTarget, collect_list_items_from_snapshot, find_date_target, find_option_ref,
    find_overlay_dismiss_ref, find_pagination_trigger_ref,
};
use farsite_daemon::{DaemonConfig, DaemonState};
use farsite_proto::{
    EngineKind, PageSnapshot, RawNode, Rect, RegionId, SnapshotRef,
};
use farsite_scan::{CapturedApiExchange, synthesize_api_actions_from_exchanges};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use farsite_testkit::TestSandbox;

#[cfg(feature = "live-chrome")]
use farsite_proto::{ActionOp, FindQuery, IpcCommand, IpcRequest, IpcResponse, RequestOptions};
#[cfg(feature = "live-chrome")]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(feature = "live-chrome")]
use tokio::net::TcpListener;

fn node(id: u64, parent: Option<u64>, tag: &str, role: &str, name: Option<&str>, text: &str, attrs: &[(&str, &str)]) -> RawNode {
    RawNode {
        id,
        parent_id: parent,
        frame_id: 0,
        tag: tag.into(),
        role: role.into(),
        name: name.map(ToString::to_string),
        value: None,
        attrs: attrs.iter().map(|(k, v)| ((*k).into(), (*v).into())).collect(),
        text: text.into(),
        states: Vec::new(),
        rect: Some(Rect { x: 0.0, y: 0.0, width: 100.0, height: 30.0 }),
        occluded_by: None,
        listeners: Vec::new(),
        opacity: 1.0,
        offscreen: false,
        untrusted_content: false,
            aria_level: None, aria_controls: None, aria_owns: None, aria_activedescendant: None,
            aria_describedby: None, aria_errormessage: None, is_modal_top_layer: false,
            is_popover_open: false, is_content_editable: false,
    }
}

#[test]
fn snapshot_widget_helpers_find_overlay_option_date_and_list_items() {
    let snap = PageSnapshot {
        engine: EngineKind::Firefox,
        url: "https://app.test/widgets".into(),
        title: "Widgets".into(),
        generation: 3, tab_id: 0, doc_epoch: 0,
        viewport: (1280, 720),
        frames: Vec::new(),
        nodes: vec![
            node(1, None, "main", "main", None, "", &[]),
            node(2, Some(1), "div", "dialog", Some("Cookie Consent"), "", &[("role", "dialog")]),
            node(3, Some(2), "button", "button", Some("Accept All"), "Accept All", &[]),
            node(4, Some(11), "div", "option", Some("Chicago"), "Chicago (ORD)", &[("role", "option")]),
            node(11, Some(1), "div", "listbox", None, "", &[("id", "cities")]),
            node(12, Some(1), "input", "combobox", None, "", &[("aria-controls", "cities")]),
            node(13, Some(1), "div", "dialog", None, "", &[("id", "calendar")]),
            node(14, Some(1), "input", "textbox", None, "", &[("aria-controls", "calendar")]),
            node(5, Some(1), "input", "textbox", Some("Start"), "", &[("type", "date")]),
            node(6, Some(13), "button", "button", Some("Dec 25"), "25", &[("data-date", "2026-12-25")]),
            node(7, Some(1), "ul", "list", None, "", &[]),
            node(8, Some(7), "li", "listitem", None, "Item Alpha", &[]),
            node(9, Some(7), "li", "listitem", None, "Item Beta", &[]),
            node(10, Some(1), "button", "button", Some("Next"), "Next", &[]),
        ],
        dirty_ids: Vec::new(),
        removed_refs: Vec::new(),
        active_dialog: None,
    };
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());

    assert_eq!(find_overlay_dismiss_ref(&graph), Some(SnapshotRef::new(3, 3)));
    assert_eq!(find_option_ref(&snap, 12, "chicago"), Some(SnapshotRef::new(3, 4)));
    assert!(matches!(
        find_date_target(&snap, SnapshotRef::new(3, 5), "2026-12-25").unwrap(),
        DateTarget::NativeDateInput
    ));
    assert!(matches!(
        find_date_target(&snap, SnapshotRef::new(3, 14), "2026-12-25").unwrap(),
        DateTarget::CalendarCell(r) if r == SnapshotRef::new(3, 6)
    ));
    let main_region = graph
        .regions()
        .iter()
        .find(|r| r.raw_node_id == 1)
        .map(|r| r.summary.id)
        .unwrap_or(RegionId(0));
    let items = collect_list_items_from_snapshot(&snap, &graph, main_region).unwrap();
    assert_eq!(items, vec!["Item Alpha", "Item Beta"]);
    assert_eq!(find_pagination_trigger_ref(&snap, 1), Some(SnapshotRef::new(3, 10)));
}

#[test]
fn engine_agnostic_shadow_api_synthesizer_merges_network_and_js() {
    let inline = vec!["fetch('/api/orders/42', { method: 'POST' });".to_string()];
    let exchanges = vec![CapturedApiExchange {
        method: "GET".into(),
        url: "https://shop.test/api/items/99".into(),
        content_type: Some("application/json".into()),
        request_headers: vec![("X-CSRF-Token".into(), "tok-123".into())],
        response_headers: Vec::new(),
    }];
    let actions = synthesize_api_actions_from_exchanges("https://shop.test/", &inline, &exchanges);
    assert_eq!(actions.len(), 2);
    assert!(actions.iter().any(|a| a.method == "GET" && a.url_template.contains("/api/items/:id")));
    assert!(actions.iter().any(|a| a.method == "POST" && a.csrf_header == Some(("X-CSRF-Token".into(), "tok-123".into()))));
}

#[test]
fn isolated_sandbox_daemon_constructs_cleanly() {
    let sb = TestSandbox::new("phase9_5_unit");
    let _daemon = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sb.path().join("runtime")),
        chrome_disk_cache_dir: Some(sb.path().join("chrome-cache")),
        ..DaemonConfig::default()
    });
}

#[cfg(feature = "live-chrome")]
async fn start_parity_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ctype, body) = if path == "/api/ping" {
                    ("application/json", r#"{"ok":true,"engine":"parity"}"#)
                } else {
                    ("text/html; charset=utf-8", PARITY_HTML)
                };
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[cfg(feature = "live-chrome")]
const PARITY_HTML: &str = r#"<!doctype html>
<html>
<head><title>Chrome Parity</title></head>
<body>
  <div id="cookie-banner" role="dialog" aria-label="Cookies">
    <button id="dismiss-cookie">Accept Cookies</button>
  </div>
  <main>
    <input id="city" type="text" placeholder="City" role="combobox" aria-controls="opts" />
    <div id="opts" role="listbox"></div>
    <input id="trip-date" type="date" aria-label="Trip Date" />
    <ul id="items"><li>One</li><li>Two</li></ul>
    <button id="load-more">Load More</button>
    <button id="counter">Count 0</button>
  </main>
  <script>
    let clicks = 0;
    fetch('/api/ping');
    document.getElementById('dismiss-cookie').addEventListener('click', () => {
      document.getElementById('cookie-banner').remove();
    });
    document.getElementById('city').addEventListener('input', (e) => {
      const host = document.getElementById('opts');
      host.innerHTML = '';
      if (e.target.value.toLowerCase().includes('aus')) {
        const o = document.createElement('div');
        o.setAttribute('role', 'option');
        o.textContent = 'Austin, TX';
        o.addEventListener('click', () => { e.target.value = 'Austin, TX'; host.innerHTML = ''; });
        host.appendChild(o);
      }
    });
    document.getElementById('load-more').addEventListener('click', () => {
      const li = document.createElement('li');
      li.textContent = 'Three';
      document.getElementById('items').appendChild(li);
      document.getElementById('load-more').setAttribute('disabled', 'true');
    });
    document.getElementById('counter').addEventListener('click', (e) => {
      clicks++;
      e.target.textContent = 'Count ' + clicks;
    });
  </script>
</body>
</html>"#;

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn chrome_parity_overlays_widgets_shadow_api_and_recipe_replay() {
    assert!(
        farsite_cdp::find_chrome_binary().is_some(),
        "live-chrome feature requires Chrome/Chromium"
    );
    let sb = TestSandbox::new("phase9_5_live_chrome");
    let base = start_parity_server().await;
    let mut daemon = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sb.path().join("runtime")),
        chrome_disk_cache_dir: Some(sb.path().join("chrome-cache")),
        ..DaemonConfig::default()
    });
    let mut opts = RequestOptions {
        engine: EngineKind::Chrome,
        session: Some("chrome-parity".into()),
        clear_overlays: true,
        ..RequestOptions::default()
    };

    // Open with --clear-overlays automatically dismisses the cookie dialog!
    let IpcResponse::Map(map) = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Open { url: base, headed: false },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Map from Chrome open");
    };
    assert!(
        !map.regions.iter().any(|r| r.label.as_deref() == Some("Cookies")),
        "cookie overlay should be cleared on Chrome open"
    );
    opts.clear_overlays = false;

    // Pick combobox option on Chrome.
    let find_ref = |val: &serde_json::Value| -> SnapshotRef {
        val["hits"][0]["ref"].as_str().unwrap().parse().unwrap()
    };
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Find(FindQuery { query: "City".into(), role: None, region: None, limit: 1, ..FindQuery::default() }),
            options: opts.clone(),
        })
        .await
    else { panic!("find city"); };
    let city_ref = find_ref(&value);
    let IpcResponse::Diff { .. } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Pick { target: city_ref, value: "Austin".into() },
            options: opts.clone(),
        })
        .await
    else { panic!("expected Diff from Chrome pick"); };

    // SetDate on native <input type="date"> on Chrome.
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Find(FindQuery { query: "Trip Date".into(), role: None, region: None, limit: 1, ..FindQuery::default() }),
            options: opts.clone(),
        })
        .await
    else { panic!("find date"); };
    let date_ref = find_ref(&value);
    let IpcResponse::Diff { .. } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::SetDate { target: date_ref, iso_date: "2026-12-25".into() },
            options: opts.clone(),
        })
        .await
    else { panic!("expected Diff from Chrome set-date"); };

    // Collect paginated list on Chrome.
    let main_region = map
        .regions
        .iter()
        .find(|r| r.kind == farsite_proto::RegionKind::Main)
        .map(|r| r.id)
        .unwrap_or(RegionId(0));
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Collect { list: main_region, limit: Some(10) },
            options: opts.clone(),
        })
        .await
    else { panic!("expected Json from Chrome collect"); };
    assert_eq!(value["count"], 3);

    // Shadow API list + call on Chrome.
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::ApiList,
            options: opts.clone(),
        })
        .await
    else { panic!("expected Json from Chrome api list"); };
    let api_id = value["actions"][0]["id"].as_u64().expect("discovered /api/ping");
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::ApiCall { id: api_id, data: None, assertions: Vec::new() },
            options: opts.clone(),
        })
        .await
    else { panic!("expected Json from Chrome api call"); };
    assert_eq!(value["status"], 200);

    // Record Act -> ExportRecipe -> Replay on Chrome.
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Find(FindQuery { query: "Count".into(), role: None, region: None, limit: 1, ..FindQuery::default() }),
            options: opts.clone(),
        })
        .await
    else { panic!("find counter"); };
    let btn_ref = find_ref(&value);
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Act { target: btn_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None, },
            options: opts.clone(),
        })
        .await;
    let recipe_path = sb.path().join("chrome_recipe.json");
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::ExportRecipe { path: recipe_path.to_string_lossy().into_owned() },
            options: opts.clone(),
        })
        .await
    else { panic!("export recipe"); };
    assert!(value["steps"].as_u64().unwrap() >= 1);

    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Replay { path: recipe_path.to_string_lossy().into_owned() },
            options: opts.clone(),
        })
        .await
    else { panic!("replay recipe"); };
    assert!(value["total_steps"].as_u64().unwrap() >= 1);

    daemon.shutdown().await;
}
