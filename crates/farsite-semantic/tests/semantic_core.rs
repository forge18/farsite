//! Snapshot contracts for causal diffs, fail-closed refs, extraction and token budgets.
mod common;
use common::{node, snapshot};
use farsite_proto::{DiagnosticCode, ExtractFormat, IpcResponse, NodeState, RegionKind, SnapshotRef};
use farsite_semantic::{SemanticGraph, SemanticOptions, compute_diff_from_snapshot, extract_region, validate_target_in_snapshot};

#[test]
fn causal_diff_captures_dialogs_and_inline_errors() {
    let before = snapshot(vec![node(1, None, "main", "main", ""), node(2, Some(1), "button", "button", "Open")]);
    let graph = SemanticGraph::from_snapshot(&before, SemanticOptions::default());
    let mut after = before.clone();
    after.generation = 2;
    let mut dialog = node(3, None, "div", "dialog", "Confirm");
    dialog.attrs.push(("aria-modal".into(), "true".into()));
    dialog.attrs.push(("role".into(), "dialog".into()));
    dialog.attrs.push(("aria-label".into(), "Confirm".into()));
    let mut alert = node(5, Some(1), "span", "alert", "Field is required");
    alert.attrs.push(("role".into(), "alert".into()));
    after.nodes.extend([dialog, node(4, Some(3), "button", "button", "Confirm"), alert]);
    after.dirty_ids = vec![3, 4, 5];
    let new_graph = SemanticGraph::from_snapshot(&after, SemanticOptions::default());
    let diff = compute_diff_from_snapshot(&after, &graph, &new_graph, &before.url);
    assert!(!diff.no_effect && diff.from_gen == 1 && diff.to_gen == 2);
    assert_eq!(diff.dialogs_opened[0].label.as_deref(), Some("Confirm"));
    assert_eq!(diff.errors_appeared, vec!["Field is required"]);
    assert!(diff.added.iter().any(|n| n.name.as_deref() == Some("Confirm")));
    assert!(compute_diff_from_snapshot(&before, &graph, &graph, &before.url).no_effect);
}

#[test]
fn snapshot_refs_fail_closed_on_stale_and_detached_nodes() {
    let mut snap = snapshot(vec![node(1, None, "input", "textbox", "Email")]);
    let old = SnapshotRef::new(1, 1);
    assert!(validate_target_in_snapshot(&snap, old).is_ok());
    snap.generation = 2;
    assert_eq!(validate_target_in_snapshot(&snap, old).unwrap_err().code, DiagnosticCode::StaleRef);
    snap.nodes.clear();
    assert_eq!(validate_target_in_snapshot(&snap, SnapshotRef::new(2, 1)).unwrap_err().code, DiagnosticCode::Detached);
}

#[test]
fn snapshot_refs_fail_closed_on_disabled_and_occluded_targets() {
    let mut disabled = node(1, None, "button", "button", "Submit");
    disabled.states.push(NodeState::Disabled);
    let mut blocked = node(2, None, "button", "button", "Download");
    blocked.occluded_by = Some(SnapshotRef::new(1, 3));
    let mut overlay = node(3, None, "div", "dialog", "Cookies");
    overlay.attrs.push(("role".into(), "dialog".into()));
    let snap = snapshot(vec![disabled, blocked, overlay, node(4, Some(3), "button", "button", "Accept cookies")]);
    assert_eq!(validate_target_in_snapshot(&snap, SnapshotRef::new(1, 1)).unwrap_err().code, DiagnosticCode::Disabled);
    let occ = validate_target_in_snapshot(&snap, SnapshotRef::new(1, 2)).unwrap_err();
    assert_eq!(occ.code, DiagnosticCode::Occluded);
    assert_eq!(occ.blocking_ref, Some(SnapshotRef::new(1, 3)));
    assert_eq!(occ.suggested_ref, Some(SnapshotRef::new(1, 4)));
}

#[test]
fn extracts_structured_table_and_markdown_article() {
    let snap = snapshot(vec![
        node(1, None, "table", "table", ""),
        node(2, Some(1), "tr", "row", ""),
        node(3, Some(2), "th", "columnheader", "Company"),
        node(4, Some(1), "tr", "row", ""),
        node(5, Some(4), "td", "cell", "Acme Corp"),
        node(6, None, "main", "main", "Agent-First Browsing"),
        node(7, Some(6), "h1", "heading", "Agent-First Browsing"),
    ]);
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let table = graph.regions().iter().find(|r| r.summary.kind == RegionKind::Table).unwrap().summary.id;
    let IpcResponse::Json { value } = extract_region(&snap, &graph, table, ExtractFormat::Table) else { panic!("expected table") };
    assert_eq!(value["headers"][0], "Company");
    assert_eq!(value["rows"][0][0], "Acme Corp");
    let main = graph.regions().iter().find(|r| r.summary.kind == RegionKind::Main).unwrap().summary.id;
    let IpcResponse::Text { content } = extract_region(&snap, &graph, main, ExtractFormat::Md) else { panic!("expected text") };
    assert!(content.contains("Agent-First Browsing"));
}
