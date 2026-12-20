//! Regression coverage for choosing an unrelated widget, missing virtual rows, and stale DOM/ref state.

mod common;

use common::{eval_text, find_first_ref, isolated_daemon, req};
use farsite_proto::{
    ActionOp, FindQuery, GetProp, IpcCommand, IpcResponse, MouseOp, RegionKind, RequestOptions,
    TabOp, TouchOp,
};
use farsite_testkit::{TestSandbox, start_html_server};
use std::time::Duration;

// Chrome throttles background renderers, which makes trusted actionability checks time out
// when several browser processes compete for animation frames on the same test machine.
static BROWSER: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn pick_and_date_use_only_the_associated_popup() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("scoped-widgets");
    let mut daemon = isolated_daemon(&sandbox);
    let url = start_html_server(r#"
        <main>
          <div role="listbox"><button role="option" onclick="window.wrong=1">London</button></div>
          <input role="combobox" aria-label="City" aria-owns="cities" oninput="
            clearTimeout(window.pending);
            window.pending=setTimeout(()=>cities.innerHTML='<button role=option onclick=window.picked=1>London</button>',200)">
          <div role="listbox" id="cities"></div>
          <div role="dialog"><button data-date="2026-12-25" onclick="window.wrong=2">25</button></div>
          <input aria-label="Travel date" aria-controls="calendar" onclick="calendar.hidden=false">
          <div role="dialog" id="calendar" hidden>
            <button data-date="2026-12-25" onclick="window.dated=1">25</button>
          </div>
        </main>
    "#).await;
    let opts = RequestOptions::default();
    daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await;
    let city = find_first_ref(&mut daemon, &opts, "City").await;
    let picked = daemon.handle_request(req(IpcCommand::Pick { target: city, value: "London".into() }, opts.clone())).await;
    assert!(matches!(picked, IpcResponse::Diff { .. }), "{picked:?}");
    let date = find_first_ref(&mut daemon, &opts, "Travel date").await;
    let dated = daemon.handle_request(req(IpcCommand::SetDate { target: date, iso_date: "2026-12-25".into() }, opts.clone())).await;
    assert!(matches!(dated, IpcResponse::Diff { .. }), "{dated:?}");
    assert_eq!(eval_text(&mut daemon, &opts, "[window.picked,window.dated,window.wrong||0].join(':')").await, "1:1:0");
    daemon.shutdown().await;
}

#[tokio::test]
async fn collect_scrolls_virtual_rows_without_collapsing_identical_text() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("virtual-list");
    let mut daemon = isolated_daemon(&sandbox);
    let url = start_html_server(r#"
      <main>
        <div aria-roledescription="carousel"><button onclick="window.wrong=1">Next</button></div>
        <div id="viewport" role="list" style="height:80px;overflow-y:auto;width:300px">
          <div id="rows" style="height:600px;position:relative"></div>
        </div>
      </main>
      <script>
        const viewport = document.getElementById('viewport');
        const rows = document.getElementById('rows');
        function render() {
          const first=Math.floor(viewport.scrollTop/40);
          (window.rendered ||= []).push(first);
          rows.innerHTML=Array.from({length:Math.min(4,15-first)},(_,offset)=>{
            const i=first+offset;
            return '<div role="listitem" data-index="'+i+'" style="position:absolute;top:'+i*40+'px;height:40px">Repeated</div>';
          }).join('');
        }
        viewport.addEventListener('scroll',render);
        render();
      </script>
    "#).await;
    let opts = RequestOptions::default();
    let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await
    else { panic!("expected a map"); };
    let list = map.regions.iter().find(|r| r.kind == RegionKind::Main).unwrap().id;
    let response = daemon.handle_request(req(IpcCommand::Collect { list, limit: Some(30) }, opts.clone())).await;
    let IpcResponse::Json { value } = response else { panic!("{response:?}"); };
    let rendered = eval_text(&mut daemon, &opts, "JSON.stringify({rendered:window.rendered,top:viewport.scrollTop})").await;
    assert_eq!(value["count"], 15, "{value}; {rendered}");
    assert_eq!(value["pages_traversed"], 1);
    assert_eq!(eval_text(&mut daemon, &opts, "String(window.wrong||0)").await, "0");
    daemon.shutdown().await;
}

#[tokio::test]
async fn live_find_tree_and_count_see_hydrated_controls() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("hydrated-dom");
    let mut daemon = isolated_daemon(&sandbox);
    let url = start_html_server("<main id='content'><button>Initial</button></main>").await;
    let opts = RequestOptions::default();
    daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await;
    eval_text(&mut daemon, &opts, "setTimeout(()=>content.innerHTML='<button>Hydrated</button>'.repeat(525),400);'scheduled'").await;
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = daemon.handle_request(req(IpcCommand::Find(FindQuery {
                query: "Hydrated".into(), limit: 1, ..FindQuery::default()
            }), opts.clone())).await;
            if matches!(response, IpcResponse::Json { value } if value["hits"].as_array().is_some_and(|hits| !hits.is_empty())) {
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("find must see asynchronous hydration");
    let response = daemon.handle_request(req(IpcCommand::Get { prop: GetProp::Count { query: "Hydrated".into() }, target: None }, opts.clone())).await;
    assert!(matches!(response, IpcResponse::Json { value } if value["value"] == 525));
    let tree = daemon.handle_request(req(IpcCommand::Query { include: vec!["tree".into()] }, opts)).await;
    assert!(matches!(tree, IpcResponse::Json { value } if value["tree"]["nodes"].as_array().is_some_and(|nodes| nodes.iter().any(|n| n["name"] == "Hydrated"))));
    daemon.shutdown().await;
}

#[tokio::test]
async fn overlay_clear_retains_qualified_target() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("overlay-ref");
    let mut daemon = isolated_daemon(&sandbox);
    let url = start_html_server(r#"
        <button onclick="window.clicked=1">Target</button>
        <div role="dialog"><button onclick="this.parentElement.remove()">Close</button></div>
    "#).await;
    let opts = RequestOptions::default();
    daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await;
    let target = find_first_ref(&mut daemon, &opts, "Target").await;
    let response = daemon.handle_request(req(IpcCommand::Act {
        target, adaptive_key: None, action: ActionOp::Click {
            modifiers: vec![], force: false, trial: false, button: None, click_count: None,
        },
    }, RequestOptions { clear_overlays: true, ..opts.clone() })).await;
    assert!(matches!(response, IpcResponse::Diff { diagnostic: None, .. }), "{response:?}");
    assert_eq!(eval_text(&mut daemon, &opts, "String(window.clicked||0)").await, "1");
    daemon.shutdown().await;
}

#[tokio::test]
async fn popup_capture_after_eval_press_mouse_and_touch() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("input-popups");
    let mut daemon = isolated_daemon(&sandbox);
    let url = start_html_server(r#"
        <button style="position:fixed;top:0;left:0;width:150px;height:80px"
          onclick="window.open('about:blank')">Popup</button>
        <button style="position:fixed;top:100px;left:0;width:150px;height:80px" onclick="this.blur()">Activate</button>
        <script>document.addEventListener('keydown', e => {
          if (e.key === 'Enter') window.open('about:blank');
        });</script>
    "#).await;
    let opts = RequestOptions::default();
    let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await
    else { panic!("expected page"); };
    // Chrome blocks script-opened windows unless the page has transient user activation.
    daemon.handle_request(req(IpcCommand::Mouse {
        op: MouseOp::Click { x: 30.0, y: 130.0, button: "left".into(), click_count: 1, modifiers: vec![] },
    }, opts.clone())).await;
    for command in [
        IpcCommand::Eval { expression: "String(Boolean(window.open('about:blank')))".into() },
        IpcCommand::Press { key: "Enter".into() },
        IpcCommand::Mouse { op: MouseOp::Click { x: 30.0, y: 30.0, button: "left".into(), click_count: 1, modifiers: vec![] } },
        IpcCommand::Touch { op: TouchOp::Tap { x: 30.0, y: 30.0 } },
    ] {
        let label = format!("{command:?}");
        let response = daemon.handle_request(req(command, opts.clone())).await;
        assert!(!matches!(response, IpcResponse::Error { .. }), "{label}: {response:?}");
        let active = daemon.handle_request(req(IpcCommand::Map, opts.clone())).await;
        let IpcResponse::Map(popup) = active else { panic!("{label}: {active:?}") };
        assert_ne!(popup.tab_id, map.tab_id, "{label}: {response:?}");
        let response = daemon.handle_request(req(IpcCommand::Tab { op: TabOp::Close { tab: Some(popup.tab_id) } }, opts.clone())).await;
        assert!(matches!(response, IpcResponse::Json { .. }), "{response:?}");
    }
    daemon.shutdown().await;
}

#[tokio::test]
async fn semantic_find_scopes_to_selected_frame() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("frame-find");
    let mut daemon = isolated_daemon(&sandbox);
    let url = start_html_server(r#"<button>Shared action</button>
        <iframe srcdoc='<button>Shared action</button>'></iframe>"#).await;
    let opts = RequestOptions::default();
    daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await;
    let query = FindQuery { query: "Shared action".into(), role: Some("button".into()), ..FindQuery::default() };
    let child = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response = daemon.handle_request(req(IpcCommand::Find(query.clone()), opts.clone())).await;
            let IpcResponse::Json { value } = response else { panic!("{response:?}") };
            let child = value["hits"].as_array().unwrap().iter().find_map(|hit| {
                let reference: farsite_proto::SnapshotRef = hit["ref"].as_str()?.parse().ok()?;
                let (frame, _) = farsite_runtime::split_frame_node_id(reference.node_id);
                (frame != 0).then_some(frame)
            });
            if let Some(frame) = child {
                break frame;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("child frame is visible");
    let response = daemon.handle_request(req(IpcCommand::Find(query), RequestOptions { frame: Some(child), ..opts })).await;
    let IpcResponse::Json { value } = response else { panic!("{response:?}"); };
    let hits = value["hits"].as_array().unwrap();
    assert_eq!(hits.len(), 1, "{value}");
    let reference: farsite_proto::SnapshotRef = hits[0]["ref"].as_str().unwrap().parse().unwrap();
    assert_eq!(farsite_runtime::split_frame_node_id(reference.node_id).0, child);
    daemon.shutdown().await;
}

#[tokio::test]
async fn file_chooser_and_multiple_select_reach_the_browser() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("chooser-select");
    let mut daemon = isolated_daemon(&sandbox);
    let file = sandbox.file("upload.txt");
    std::fs::write(&file, "fixture").unwrap();
    let url = start_html_server(r#"<input type="file" aria-label="Upload file">
        <select aria-label="Choices" multiple><option value="a">Alpha</option><option value="b">Beta</option></select>"#).await;
    let opts = RequestOptions::default();
    daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await;
    let chooser = |op| req(IpcCommand::FileChooser { op }, opts.clone());
    let result = daemon.handle_request(chooser(farsite_proto::FileChooserOp::Set { paths: vec![file.display().to_string()] })).await;
    assert!(matches!(result, IpcResponse::Json { value } if value["armed"] == true));
    let status = daemon.handle_request(chooser(farsite_proto::FileChooserOp::Status)).await;
    assert!(matches!(status, IpcResponse::Json { value } if value["armed"] == true));
    let upload = find_first_ref(&mut daemon, &opts, "Upload file").await;
    let response = daemon.handle_request(req(IpcCommand::Act { target: upload, adaptive_key: None, action: ActionOp::Click {
        modifiers: vec![], force: true, trial: false, button: None, click_count: None,
    } }, opts.clone())).await;
    assert!(matches!(response, IpcResponse::Diff { diagnostic: None, .. }), "{response:?}");
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if eval_text(&mut daemon, &opts, "document.querySelector('input').files[0]?.name || ''").await == "upload.txt" {
                break;
            }
            tokio::task::yield_now().await;
        }
    }).await.expect("armed file chooser supplies the file");
    let result = daemon.handle_request(chooser(farsite_proto::FileChooserOp::Clear)).await;
    assert!(matches!(result, IpcResponse::Json { value } if value["armed"] == false));

    let response = daemon.handle_request(req(IpcCommand::FindSelector {
        selector: "select".into(), xpath: false, limit: 1, pierce_shadow: true,
    }, opts.clone())).await;
    let IpcResponse::Json { value } = response else { panic!("{response:?}"); };
    let select = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    let response = daemon.handle_request(req(IpcCommand::Act { target: select, adaptive_key: None, action: ActionOp::SelectMultiple {
        values: vec!["a".into(), "b".into()]
    } }, opts.clone())).await;
    assert!(matches!(response, IpcResponse::Diff { diagnostic: None, .. }), "{response:?}");
    assert_eq!(eval_text(&mut daemon, &opts, "Array.from(document.querySelector('select').selectedOptions).map(o=>o.value).join(',')").await, "a,b");
    daemon.shutdown().await;
}


#[tokio::test]
async fn pagination_deduplicates_record_keys_and_keeps_identical_rows() {
    let _browser = BROWSER.lock().await;
    let sandbox = TestSandbox::new("paginated-row-identity");
    let mut daemon = isolated_daemon(&sandbox);
    let url = start_html_server(r#"
        <main>
          <div aria-roledescription="carousel"><button onclick="window.wrong=1">Next</button></div>
          <ul id="items">
            <li data-row-id="1">Repeated</li><li data-row-id="2">Repeated</li><li data-row-id="3">Repeated</li>
          </ul>
          <nav aria-label="Pagination"><button onclick="
            items.innerHTML='<li data-row-id=3>Repeated</li><li data-row-id=4>Repeated</li><li data-row-id=5>Repeated</li>';
            this.disabled=true">Next</button></nav>
        </main>
    "#).await;
    let opts = RequestOptions::default();
    let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await
    else { panic!("expected map"); };
    let list = map.regions.iter().find(|r| r.kind == RegionKind::List).unwrap().id;
    let response = daemon.handle_request(req(IpcCommand::Collect { list, limit: Some(10) }, opts.clone())).await;
    let IpcResponse::Json { value } = response else { panic!("{response:?}"); };
    assert_eq!(value["count"], 5, "{value}");
    assert_eq!(value["pages_traversed"], 2);
    assert_eq!(eval_text(&mut daemon, &opts, "String(window.wrong||0)").await, "0");
    daemon.shutdown().await;
}
