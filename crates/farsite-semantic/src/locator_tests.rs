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

#[test]
fn role_name_and_raw_text_are_independent_and_test_ids_are_literal() {
    let mut control = node(1, None, "button", "button", "Éditer");
    control.text = "Different text".into();
    control.attrs.push(("data-testid".into(), "SaveCase".into()));
    control.states.push(NodeState::Selected);
    let snapshot = snapshot(vec![control]);
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
    let mut query = FindQuery {
        role: Some("button".into()), query: "Different text".into(), exact: true,
        ..Default::default()
    };
    assert!(find_targets(&snapshot, &graph, &query).is_empty());
    query.query = "Éditer".into();
    query.has_text = Some("Different".into());
    query.selected = Some(true);
    query.testid = Some("savecase".into());
    assert!(find_targets(&snapshot, &graph, &query).is_empty());
    query.testid = Some("SaveCase".into());
    assert_eq!(find_targets(&snapshot, &graph, &query).len(), 1);
    query.selected = Some(false);
    assert!(find_targets(&snapshot, &graph, &query).is_empty());
    query = FindQuery { query: "éditer action".into(), ..Default::default() };
    assert_eq!(find_targets(&snapshot, &graph, &query).len(), 1);
}

#[test]
fn labels_require_association_and_nested_queries_filter_before_limit() {
    let mut label = node(2, Some(1), "label", "generic", "Email address");
    label.attrs.push(("for".into(), "email".into()));
    let mut input = node(3, Some(1), "input", "textbox", "Computed name");
    input.attrs.push(("id".into(), "email".into()));
    let snapshot = snapshot(vec![node(1, None, "form", "form", ""), label, input,
        node(4, None, "button", "button", "Email address")]);
    let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
    let child = FindQuery { label: Some("Email address".into()), ..Default::default() };
    assert_eq!(find_targets(&snapshot, &graph, &child)[0].r#ref.node_id, 3);
    let mut parent = FindQuery {
        role: Some("form".into()), has_child: Some(Box::new(child.clone())), ..Default::default()
    };
    assert_eq!(find_targets(&snapshot, &graph, &parent)[0].r#ref.node_id, 1);
    parent.has_not_child = Some(Box::new(child));
    assert!(find_targets(&snapshot, &graph, &parent).is_empty());
}

#[test]
fn aria_partial_tree_requires_hierarchy_and_distinct_ordered_children() {
    let current = "- main:\n  - heading \"Hello\"\n  - group:\n    - button \"Save 21\"\n    - button \"Cancel\"\n";
    let baseline = "- main:\n  - group:\n    - button /Save \\d+/\n";
    assert!(diff_aria_snapshots(baseline, current).matched);
    assert!(!diff_aria_snapshots("- main:\n  - button /Save.*/\n", current).matched);
    assert!(!diff_aria_snapshots("- main:\n  - group:\n    - button /Save.*/\n    - button /Save.*/\n", current).matched);
}

#[test]
fn aria_ownership_reparents_only_same_scope_and_keeps_region_ids_stable() {
    let mut nav = node(1, None, "nav", "navigation", "Menu");
    nav.aria_owns = Some("target foreign".into());
    let mut target = node(3, Some(2), "button", "button", "Owned");
    target.attrs.push(("id".into(), "target".into()));
    let mut foreign = node(4, Some(2), "button", "button", "Foreign");
    foreign.attrs.push(("id".into(), "foreign".into()));
    foreign.frame_id = 1;
    let mut snap = snapshot(vec![nav, node(2, None, "main", "main", ""), target, foreign]);
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let nav_id = graph.regions()[0].summary.id;
    assert_eq!(graph.zoom(nav_id).unwrap().nodes[0].r#ref.node_id, 3);
    assert_eq!(graph.zoom(nav_id).unwrap().nodes.len(), 1);
    assert!(render_aria_snapshot_yaml(&graph, nav_id).unwrap().contains("Owned"));
    snap.nodes.insert(0, node(5, None, "header", "banner", ""));
    snap.generation += 1;
    let updated = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    assert_eq!(updated.region_node_id(nav_id), Some(1));
}

#[test]
fn diff_updates_geometry_relationships_and_role_and_ignores_live_removed_markers() {
    let mut snap = snapshot(vec![node(1, None, "main", "main", ""),
        node(2, Some(1), "button", "button", "Save")]);
    let before = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    snap.generation += 1;
    snap.nodes[1].rect.as_mut().unwrap().x += 0.1;
    snap.nodes[1].role = "heading".into();
    snap.nodes[1].aria_controls = Some("panel".into());
    snap.removed_refs.push(snap.node_ref(2));
    let after = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let diff = compute_diff_from_snapshot(&snap, &before, &after, &snap.url);
    assert_eq!(diff.updated.len(), 1);
    assert_eq!(diff.updated[0].role, "heading");
    assert_eq!(diff.updated[0].rect.x, 0.1);
    assert!(diff.removed.is_empty());
}

#[test]
fn duplicate_ids_and_aria_references_are_scoped_and_diff_keeps_identity() {
    let mut first = node(1, None, "div", "generic", "");
    first.attrs.push(("id".into(), "shared".into()));
    let mut second = first.clone();
    second.id = 2;
    second.attrs.push(("shadow_root_id".into(), "7".into()));
    let mut third = node(3, None, "button", "button", "Name");
    third.frame_id = 1;
    third.attrs.push(("aria-labelledby".into(), "shared".into()));
    let mut fourth = third.clone();
    fourth.id = 4;
    let mut snap = snapshot(vec![first, second, third, fourth]);
    let before = audit_snapshot(&snap, farsite_proto::WcagLevel::Aa);
    assert!(!before.violations.iter().any(|v| v.rule == "duplicate-id"));
    assert_eq!(before.violations.iter().filter(|v| v.rule == "aria-broken-ref").count(), 2);
    snap.generation += 1;
    snap.nodes.pop();
    let after = audit_snapshot(&snap, farsite_proto::WcagLevel::Aa);
    let diff = diff_a11y_reports(&before, &after);
    assert_eq!(diff.resolved.len(), 1);
    assert_eq!(diff.resolved[0].target.unwrap().node_id, 4);
}

#[test]
fn schema_report_validates_nested_values_and_required_properties() {
    let snap = snapshot(vec![node(1, None, "main", "main", ""),
        node(2, Some(1), "p", "paragraph", "price: 9"),
        node(3, Some(1), "p", "paragraph", r#"details: {"color":"red","size":3}"#)]);
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let schema = r#"{"type":"object","required":["sku"],"properties":{
        "price":{"type":"number","minimum":10},
        "details":{"type":"object","properties":{"color":{"enum":["blue"]},"size":{"type":"string"}}}
    }}"#;
    let report = extract_with_schema(&snap, &graph, graph.regions()[0].summary.id, schema).unwrap();
    assert!(!report.valid);
    for path in ["$.sku", "$.price", "$.details.color", "$.details.size"] {
        assert!(report.violations.iter().any(|v| v.starts_with(path)), "{path}: {:?}", report.violations);
    }
}

#[test]
fn links_resolve_using_document_base_and_node_base() {
    let mut base = node(1, None, "base", "generic", "");
    base.attrs.push(("href".into(), "https://cdn.test/assets/".into()));
    let mut link = node(2, None, "a", "link", "Download");
    link.attrs.push(("href".into(), "file.txt".into()));
    let mut other = link.clone();
    other.id = 3;
    other.attrs[0].1 = "../file.txt".into();
    other.attrs.push(("base_uri".into(), "https://other.test/docs/".into()));
    let snap = snapshot(vec![base, link, other]);
    let links = extract_links_from_snapshot(&snap, false);
    assert_eq!(links[0].href, "https://cdn.test/assets/file.txt");
    assert_eq!(links[1].href, "https://other.test/file.txt");
}
