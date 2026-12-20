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
