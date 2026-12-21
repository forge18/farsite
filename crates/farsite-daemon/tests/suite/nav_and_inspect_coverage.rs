use crate::common::{find_first_ref, req, shared_daemon};
use farsite_proto::{
    FindQuery, FrameOp, GetProp, IpcCommand, IpcResponse, IsState, NodeState, RegionKind,
    RequestOptions, SnapshotRef, TabOp,
};
use farsite_testkit::{RouteResponse, start_route_server};

async fn fixture() -> String {
    start_route_server(|path, _| match path {
        "/child" => RouteResponse::html("200 OK", "<html><body><h2>Child frame</h2></body></html>"),
        _ => RouteResponse::html("200 OK", "<!doctype html><title>Inspect</title><nav><a href='/next'>Next</a></nav><main><button id='on'>Ready</button><button id='off' disabled>Disabled</button><input id='field' placeholder='Email' value='a@b.test'><input type='checkbox' checked><img alt='Badge'><p id='plain' class='card'>Visible text</p><p style='display:none'>Hidden text</p><iframe src='/child'></iframe></main>"),
    }).await
}

async fn find_noninteractive_ref(daemon: &mut crate::common::SessionGuard, opts: &RequestOptions, text: &str) -> SnapshotRef {
    let q = FindQuery { has_text: Some(text.into()), include_non_interactive: true, limit: 1, ..FindQuery::default() };
    let IpcResponse::Json { value } = daemon.handle_request(req(IpcCommand::Find(q), opts.clone())).await else { panic!("find non-interactive") };
    value["hits"][0]["ref"].as_str().expect("hit ref").parse().expect("valid SnapshotRef")
}

#[tokio::test]
async fn navigation_tabs_and_frame_operations() {
    let base = fixture().await;
    let mut d = shared_daemon("nav-inspect").await;
    let o = RequestOptions::default();
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await, IpcResponse::Map(_)));
    assert!(matches!(d.handle_request(req(IpcCommand::Goto { url: format!("{base}/next") }, o.clone())).await, IpcResponse::Map(_)));
    assert!(matches!(d.handle_request(req(IpcCommand::Reload, o.clone())).await, IpcResponse::Map(_)));
    assert!(matches!(d.handle_request(req(IpcCommand::Tab { op: TabOp::New { url: base } }, o.clone())).await, IpcResponse::Json { .. }));
    assert!(matches!(d.handle_request(req(IpcCommand::Tabs, o.clone())).await, IpcResponse::Json { .. }));
    assert!(matches!(d.handle_request(req(IpcCommand::Tab { op: TabOp::List }, o.clone())).await, IpcResponse::Json { .. }));
    let IpcResponse::Json { value: frames } = d.handle_request(req(IpcCommand::Frames, o.clone())).await else { panic!("frames") };
    let child = frames["frames"][1]["frame_id"].as_u64().unwrap();
    for op in [FrameOp::Switch { frame_id: child }, FrameOp::Current, FrameOp::Main] {
        assert!(matches!(d.handle_request(req(IpcCommand::Frame { op }, o.clone())).await, IpcResponse::Json { .. }));
    }
    assert!(matches!(d.handle_request(req(IpcCommand::Frame { op: FrameOp::Switch { frame_id: u64::MAX } }, o)).await, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn getters_states_and_find_filters_return_dom_results() {
    let base = fixture().await;
    let mut d = shared_daemon("inspect-properties").await;
    let o = RequestOptions::default();
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await, IpcResponse::Map(_)));
    let p = find_noninteractive_ref(&mut d, &o, "Visible text").await;
    for prop in [GetProp::Text, GetProp::Html, GetProp::Styles, GetProp::Box] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Get { prop, target: Some(p) }, o.clone())).await else { panic!("getter") };
        assert!(!value.is_null());
    }
    let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Get { prop: GetProp::Html, target: Some(p) }, o.clone())).await else { panic!("html") };
    assert!(value["value"].as_str().unwrap_or_default().contains("id=\"plain\""));
    let button = find_first_ref(&mut d, &o, "Ready").await;
    assert!(matches!(d.handle_request(req(IpcCommand::Is { state: IsState::Enabled, target: button }, o.clone())).await, IpcResponse::Json { .. }));
    let query = FindQuery { placeholder: Some("Email".into()), ..FindQuery::default() };
    let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Find(query), o)).await else { panic!("find") };
    assert_eq!(value["hits"].as_array().map(Vec::len), Some(1));
}

#[tokio::test]
async fn inspect_getters_states_and_bad_reference() {
    let base = fixture().await;
    let mut d = shared_daemon("inspect-more").await;
    let o = RequestOptions::default();
    d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await;
    let IpcResponse::Json { value: plain } = d.handle_request(req(IpcCommand::FindSelector { selector: "#plain".into(), xpath: false, limit: 1, pierce_shadow: true }, o.clone())).await else { panic!("plain") };
    let p: SnapshotRef = plain["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    assert!(matches!(d.handle_request(req(IpcCommand::DomInspect { target: p, styles: true, html: true, listeners: true }, o.clone())).await, IpcResponse::Json { .. }));
    for (prop, expected) in [(GetProp::Title, "Inspect"), (GetProp::Attr { name: "class".into() }, "card"), (GetProp::Attr { name: "missing".into() }, "")] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Get { prop, target: Some(p) }, o.clone())).await else { panic!("getter") };
        assert_eq!(value["value"].as_str().unwrap_or_default(), expected);
    }
    for prop in [GetProp::Url, GetProp::Value, GetProp::Count { query: "button".into() }] {
        assert!(matches!(d.handle_request(req(IpcCommand::Get { prop, target: Some(p) }, o.clone())).await, IpcResponse::Json { .. }));
    }
    let disabled = find_first_ref(&mut d, &o, "Disabled").await;
    let IpcResponse::Json { value: chk } = d.handle_request(req(IpcCommand::FindSelector { selector: "input[type=checkbox]".into(), xpath: false, limit: 1, pierce_shadow: true }, o.clone())).await else { panic!("checkbox") };
    let checked: SnapshotRef = chk["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    for (target, state, expected) in [(p, IsState::Visible, true), (disabled, IsState::Visible, true), (disabled, IsState::Enabled, false), (checked, IsState::Checked, true), (p, IsState::Checked, false)] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Is { state, target }, o.clone())).await else { panic!("state") };
        assert_eq!(value["value"], expected);
    }
    assert!(matches!(d.handle_request(req(IpcCommand::Get { prop: GetProp::Text, target: Some(SnapshotRef::new(u64::MAX, u64::MAX)) }, o)).await, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn find_semantic_text_position_and_shadow_filters() {
    let base = start_route_server(|_, _| RouteResponse::html("200 OK", "<main><img alt='Logo'><button aria-pressed='true' aria-expanded='true'>Save</button><button disabled>Blocked</button><div role='option' aria-selected='true'>Choice</div><h3>Heading</h3><span class='note'>Non-interactive note</span><div id='host'></div><script>document.querySelector('#host').attachShadow({mode:'open'}).innerHTML='<button>Shadow button</button>'</script></main>")).await;
    let mut d = shared_daemon("find-all-filters").await;
    let o = RequestOptions::default();
    d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await;
    for q in [
        FindQuery { alt: Some("Logo".into()), ..Default::default() },
        FindQuery { pressed: Some(true), expanded: Some(true), ..Default::default() },
        FindQuery { disabled: Some(true), ..Default::default() },
        FindQuery { selected: Some(true), ..Default::default() },
        FindQuery { has_text: Some("Non-interactive".into()), include_non_interactive: true, ..Default::default() },
        FindQuery { has_not_text: Some("absent".into()), visible_only: Some(true), exact: true, nth: Some(0), ..Default::default() },
        FindQuery { query: "button".into(), nth: Some(-1), ..Default::default() },
        FindQuery { level: Some(3), ..Default::default() },
    ] {
        assert!(matches!(d.handle_request(req(IpcCommand::Find(q), o.clone())).await, IpcResponse::Json { .. }));
    }
    let near = find_first_ref(&mut d, &o, "Save").await;
    for px in [None, Some(500)] {
        let q = FindQuery { near: Some(near), near_px: px, ..Default::default() };
        assert!(matches!(d.handle_request(req(IpcCommand::Find(q), o.clone())).await, IpcResponse::Json { .. }));
    }
    assert!(matches!(d.handle_request(req(IpcCommand::FindSelector { selector: "button".into(), xpath: false, limit: 10, pierce_shadow: false }, o)).await, IpcResponse::Json { .. }));
}

#[tokio::test]
async fn snapshot_regions_and_control_states_are_present() {
    let base = start_route_server(|_, _| RouteResponse::html("200 OK", "<header>Top</header><nav>Links</nav><main><button aria-expanded='true' aria-pressed='true'>Open</button><button aria-expanded='false' aria-pressed='false'>Closed</button><input aria-invalid='true' required><div role='toolbar'>Tools</div><section aria-label='Specs'><button role='option' aria-selected='true'>Picked</button><button role='option' aria-selected='false'>Other</button></section></main><aside>Side</aside><footer>End</footer>")).await;
    let mut d = shared_daemon("snapshot-states").await;
    let o = RequestOptions::default();
    d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await;
    let IpcResponse::Map(map) = d.handle_request(req(IpcCommand::Map, o.clone())).await else { panic!("map") };
    for kind in [RegionKind::Header, RegionKind::Nav, RegionKind::Main, RegionKind::Aside, RegionKind::Footer, RegionKind::Toolbar, RegionKind::Section] {
        assert!(map.regions.iter().any(|r| r.kind == kind), "{kind:?}");
    }
    let mut states = Vec::new();
    for r in &map.regions {
        if let IpcResponse::Zoom(zoom) = d.handle_request(req(IpcCommand::Zoom { region: r.id }, o.clone())).await {
            for n in zoom.nodes { states.extend(n.states); }
        }
    }
    for state in [NodeState::Expanded, NodeState::Collapsed, NodeState::Invalid, NodeState::Required, NodeState::Pressed, NodeState::NotPressed, NodeState::Selected, NodeState::NotSelected] {
        assert!(states.contains(&state), "{state:?}");
    }
}

#[tokio::test]
async fn goto_invalid_url_returns_error() {
    let mut d = shared_daemon("goto-invalid").await;
    let response = d.handle_request(req(IpcCommand::Goto { url: "javascript:alert(1)".into() }, RequestOptions::default())).await;
    assert!(matches!(response, IpcResponse::Error { .. }));
}
