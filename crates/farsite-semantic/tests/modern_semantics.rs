//! Prevent modern controls, top-layer regions, and frame-qualified find results from being lost.
mod common;

use common::{node, snapshot};
use farsite_proto::{FindQuery, RegionKind, SnapshotRef, WcagLevel};
use farsite_semantic::{SemanticGraph, SemanticOptions, audit_snapshot, find_targets};

#[test]
fn all_modern_widget_roles_are_interactive() {
    let roles = [
        "switch",
        "slider",
        "spinbutton",
        "treeitem",
        "menuitemcheckbox",
        "menuitemradio",
        "gridcell",
        "summary",
        "option",
        "tab",
    ];
    let snap = snapshot(
        roles
            .iter()
            .enumerate()
            .map(|(id, role)| node(id as u64 + 1, None, "div", role, role))
            .collect(),
    );
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let controls = &graph.regions()[0].nodes;
    assert_eq!(controls.len(), roles.len());
    for (control, role) in controls.iter().zip(roles) {
        assert_eq!(control.role, role);
    }
}

#[test]
fn native_summary_and_editable_elements_are_interactive() {
    let mut nodes = vec![node(1, None, "summary", "generic", "Expand")];
    for (id, value) in [(2, ""), (3, "true"), (4, "plaintext-only"), (5, "false")] {
        let mut editable = node(id, None, "div", "generic", "Edit");
        editable
            .attrs
            .push(("contenteditable".into(), value.into()));
        nodes.push(editable);
    }
    let mut inherited = node(6, None, "div", "generic", "Inherited editability");
    inherited.is_content_editable = true;
    nodes.push(inherited);
    let graph = SemanticGraph::from_snapshot(&snapshot(nodes), SemanticOptions::default());
    let controls = &graph.regions()[0].nodes;
    let ids: Vec<u64> = controls
        .iter()
        .map(|control| control.r#ref.node_id)
        .collect();
    assert_eq!(ids, vec![1, 2, 3, 4, 6]);
    assert!(
        controls[1..]
            .iter()
            .all(|control| control.role == "textbox")
    );
}

#[test]
fn native_modal_and_popover_are_detected_and_scoped() {
    for is_popover in [false, true] {
        let mut overlay = node(
            3,
            Some(1),
            if is_popover { "div" } else { "dialog" },
            "generic",
            "",
        );
        overlay.is_modal_top_layer = !is_popover;
        overlay.is_popover_open = is_popover;
        let snap = snapshot(vec![
            node(1, None, "body", "generic", ""),
            node(2, Some(1), "button", "button", "Background"),
            overlay,
            node(4, Some(3), "button", "button", "Continue"),
        ]);
        let graph = SemanticGraph::from_snapshot(
            &snap,
            SemanticOptions {
                scope_active_modal: true,
                ..SemanticOptions::default()
            },
        );
        assert_eq!(graph.regions().len(), 1);
        let region = &graph.regions()[0];
        assert!(region.is_active_modal);
        assert_eq!(region.summary.kind, RegionKind::Dialog);
        assert_eq!(region.raw_node_id, 3);
        assert_eq!(region.nodes.len(), 1);
        assert_eq!(region.nodes[0].r#ref.node_id, 4);
    }
}

#[test]
fn non_modal_dialog_does_not_scope_out_background_controls() {
    let snap = snapshot(vec![
        node(1, None, "main", "main", ""),
        node(2, Some(1), "button", "button", "Background"),
        node(3, Some(1), "dialog", "dialog", ""),
        node(4, Some(3), "button", "button", "Continue"),
    ]);
    let graph = SemanticGraph::from_snapshot(
        &snap,
        SemanticOptions {
            scope_active_modal: true,
            ..SemanticOptions::default()
        },
    );
    assert_eq!(graph.regions().len(), 2);
    assert!(graph.regions().iter().all(|region| !region.is_active_modal));
}

#[test]
fn map_zoom_find_and_a11y_share_snapshot_identity() {
    let mut snap = snapshot(vec![node(1, None, "button", "button", "")]);
    snap.tab_id = 4;
    snap.doc_epoch = 7;
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let map = graph.region_map();
    assert_eq!((map.tab_id, map.doc_epoch), (4, 7));
    let target: SnapshotRef = "@t4:d7:g1:e1".parse().unwrap();
    assert_eq!(
        graph.zoom(map.regions[0].id).unwrap().nodes[0].r#ref,
        target
    );
    assert_eq!(
        find_targets(&snap, &graph, &FindQuery::default())[0].r#ref,
        target
    );
    let report = audit_snapshot(&snap, WcagLevel::Aa);
    assert!(report.violations.iter().any(|v| v.target == Some(target)));
}

#[test]
fn frame_filter_limits_find_before_ranking_and_truncation() {
    let mut child = node(2, None, "button", "button", "Save draft");
    child.frame_id = 7;
    let snap = snapshot(vec![node(1, None, "button", "button", "Save"), child]);
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    for (frame_id, expected) in [
        (None, Some(1)),
        (Some(0), Some(1)),
        (Some(7), Some(2)),
        (Some(9), None),
    ] {
        let hits = find_targets(
            &snap,
            &graph,
            &FindQuery {
                query: "save".into(),
                frame_id,
                limit: 1,
                ..FindQuery::default()
            },
        );
        assert_eq!(hits.first().map(|hit| hit.r#ref.node_id), expected);
    }
}

#[test]
fn spatial_find_rejects_stale_qualified_anchors_and_graphs() {
    let mut snap = snapshot(vec![
        node(1, None, "button", "button", "Anchor"),
        node(2, None, "button", "button", "Save"),
    ]);
    snap.tab_id = 4;
    snap.doc_epoch = 7;
    let graph = SemanticGraph::from_snapshot(&snap, SemanticOptions::default());
    let mut query = FindQuery {
        near: Some(snap.node_ref(1)),
        ..FindQuery::default()
    };
    assert_eq!(find_targets(&snap, &graph, &query).len(), 1);
    query.near = Some("@t5:d7:g1:e1".parse().unwrap());
    assert!(find_targets(&snap, &graph, &query).is_empty());
    snap.doc_epoch = 8;
    assert!(find_targets(&snap, &graph, &FindQuery::default()).is_empty());
}
