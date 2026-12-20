//! Regression coverage for ambiguous actions and omitted non-interactive locator targets.
use super::*;
use farsite_proto::{DiagnosticCode, EngineKind, FindQuery, NodeState, PageSnapshot, RawNode};
use serde_json::json;

fn node(id: u64, parent_id: Option<u64>, tag: &str, role: &str, name: &str) -> RawNode {
    serde_json::from_value(json!({
        "id": id, "parent_id": parent_id, "tag": tag, "role": role,
        "name": name, "text": name, "opacity": 1.0, "offscreen": false,
        "untrusted_content": false,
        "rect": {"x": 0.0, "y": 0.0, "width": 10.0, "height": 10.0},
    })).unwrap()
}

fn snapshot(nodes: Vec<RawNode>) -> PageSnapshot {
    PageSnapshot {
        nodes, url: "about:blank".into(), title: String::new(), generation: 1,
        tab_id: 2, doc_epoch: 3, engine: EngineKind::Chrome, viewport: (800, 600),
        frames: vec![], dirty_ids: vec![], removed_refs: vec![], active_dialog: None,
    }
}

#[test]
fn strict_checks_all_matches_before_limit_and_nth_uses_document_order() {
    let snapshot = snapshot((1..=16).map(|id| node(id, None, "button", "button", "Save")).collect());
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions {
        collapse_repeating: true, ..SemanticOptions::default()
    });
    let mut query = FindQuery {
        query: "Save".into(), strict: true, limit: 1, ..FindQuery::default()
    };
    let error = find_targets_strict(&snapshot, &graph, &query).unwrap_err();
    assert_eq!(error.code, DiagnosticCode::AmbiguousMatch);
    assert!(error.message.contains("16 elements"));
    query.nth = Some(-2);
    let hits = find_targets_strict(&snapshot, &graph, &query).unwrap();
    assert_eq!(hits[0].r#ref, snapshot.node_ref(15));
}

#[test]
fn non_interactive_filters_compose_with_regex_exact_and_level() {
    let mut heading = node(1, None, "h2", "heading", "Ready 42");
    heading.attrs.push(("data-testid".into(), "status".into()));
    let snapshot = snapshot(vec![heading, node(2, None, "h3", "heading", "Ready 43")]);
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
    let mut query = FindQuery {
        testid: Some("status".into()), has_text: Some("/^ready \\d+$/i".into()),
        has_not_text: Some("error".into()), level: Some(2), exact: true,
        query: "Ready 42".into(), strict: true, ..FindQuery::default()
    };
    assert_eq!(find_targets_strict(&snapshot, &graph, &query).unwrap()[0].r#ref.node_id, 1);
    query.query = "Ready".into();
    assert!(find_targets_strict(&snapshot, &graph, &query).unwrap().is_empty());
}

#[test]
fn aria_snapshot_preserves_hierarchy_and_matches_dynamic_names() {
    let mut checkbox = node(4, Some(2), "input", "checkbox", "Receive mail");
    checkbox.states = vec![NodeState::Mixed, NodeState::Disabled];
    let snapshot = snapshot(vec![
        node(1, None, "nav", "navigation", "Main"),
        node(2, Some(1), "div", "group", "Preferences"),
        node(3, Some(2), "h2", "heading", "Settings 42"),
        checkbox,
    ]);
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
    let current = render_aria_snapshot_yaml(&graph, graph.regions()[0].summary.id).unwrap();
    assert_eq!(current, concat!(
        "- navigation \"Main\":\n",
        "  - group \"Preferences\":\n",
        "    - heading \"Settings 42\" [level=2]\n",
        "    - checkbox \"Receive mail\" [checked=mixed] [disabled]\n",
    ));
    let baseline = current.replace("\"Settings 42\"", "/settings \\d+/i");
    assert!(diff_aria_snapshots(&baseline, &current).matched);
    assert!(!diff_aria_snapshots(&baseline.replace("level=2", "level=3"), &current).matched);
}

#[test]
fn legacy_contenteditable_attributes_have_textbox_role() {
    let nodes = ["", "plaintext-only", "false"].into_iter().enumerate().map(|(i, value)| {
        let mut raw = node(i as u64 + 1, None, "div", "generic", "Editor");
        raw.attrs.push(("contenteditable".into(), value.into()));
        raw
    }).collect();
    let snapshot = snapshot(nodes);
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
    let query = FindQuery { role: Some("textbox".into()), ..FindQuery::default() };
    let hits = find_targets(&snapshot, &graph, &query);
    assert_eq!(hits.iter().map(|hit| hit.r#ref.node_id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(graph.regions()[0].summary.interactive_count, 2);
}

#[test]
fn plain_queries_find_named_and_non_interactive_content() {
    let mut heading = node(1, Some(4), "h2", "heading", "Ready");
    heading.attrs.push(("data-testid".into(), "status-heading".into()));
    let mut paragraph = node(2, Some(4), "p", "generic", "Order shipped");
    paragraph.name = None;
    let snapshot = snapshot(vec![heading, paragraph, node(3, None, "nav", "navigation", "Primary"),
        node(4, None, "main", "main", ""), node(5, Some(4), "button", "button", "Dismiss")]);
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
    for (query, expected) in [("status-heading", 1), ("Ready", 1), ("Order shipped", 2), ("navigation", 3)] {
        let query = FindQuery { query: query.into(), limit: usize::MAX, ..FindQuery::default() };
        let hits = find_targets(&snapshot, &graph, &query);
        assert_eq!(hits.iter().map(|hit| hit.r#ref.node_id).collect::<Vec<_>>(), [expected]);
    }
}

#[test]
fn counting_repeated_controls_uses_uncollapsed_matches() {
    let snapshot = snapshot((1..=601).map(|id| node(id, None, "button", "button", "Save")).collect());
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions {
        collapse_repeating: true, ..SemanticOptions::default()
    });
    assert!(graph.regions()[0].nodes.len() < snapshot.nodes.len());
    let mut query = FindQuery { query: "Save".into(), limit: usize::MAX, ..FindQuery::default() };
    assert_eq!(find_targets(&snapshot, &graph, &query).len(), 601);
    query.limit = 5;
    assert_eq!(find_targets(&snapshot, &graph, &query).len(), 5);
}

#[test]
fn accessible_widget_roles_are_interactive_without_listeners() {
    let roles = ["switch", "slider", "spinbutton", "treeitem", "gridcell", "listbox"];
    let snapshot = snapshot(roles.into_iter().enumerate().map(|(i, role)|
        node(i as u64 + 1, None, "div", role, "Widget")
    ).collect());
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
    let hits = find_targets(&snapshot, &graph, &FindQuery::default());
    assert_eq!(hits.len(), roles.len());
    assert_eq!(graph.regions()[0].summary.interactive_count, roles.len());
}
