//! `O(changed)` causal semantic diff builder and dead-action / loop detector.

use crate::graph::SemanticGraph;
use farsite_proto::{
    FocusedSummary, NodeState, PageSnapshot, RegionKind,
    RegionSummary, SemanticDiff, SemanticNode, SnapshotRef,
};
use std::collections::{HashMap, HashSet};

/// Compute a minimal causal [`SemanticDiff`] directly from an engine-agnostic [`PageSnapshot`]
/// plus before/after [`SemanticGraph`] views.
pub fn compute_diff_from_snapshot(
    snapshot: &PageSnapshot,
    before: &SemanticGraph,
    after: &SemanticGraph,
    prev_url: &str,
) -> SemanticDiff {
    let before_map = before.region_map();
    let from_gen = before_map.generation;
    let same_document = (before_map.tab_id, before_map.doc_epoch) == (snapshot.tab_id, snapshot.doc_epoch);
    let to_gen = snapshot.generation;

    let url_changed = if snapshot.url != prev_url {
        Some(snapshot.url.clone())
    } else {
        None
    };

    let before_nodes: HashMap<u64, &SemanticNode> = before.causal_nodes.iter()
        .map(|node| (node.r#ref.node_id, node)).collect();
    let mut after_nodes: HashMap<u64, SemanticNode> = after.causal_nodes.iter()
        .map(|node| (node.r#ref.node_id, node.clone())).collect();
    if same_document {
        // A previously actionable element can become hidden or lose its role
        // while remaining attached. Report its new state instead of a removal.
        for raw in &snapshot.nodes {
            if let Some(previous) = before_nodes.get(&raw.id) {
                after_nodes.entry(raw.id).or_insert_with(|| after.changed_node(snapshot, raw, previous));
            }
        }
    }

    let dirty_ids: HashSet<u64> = snapshot.dirty_ids.iter().copied().collect();

    let mut added = Vec::new();
    let mut updated = Vec::new();
    for (&nid, node) in &after_nodes {
        match before_nodes.get(&nid).filter(|_| same_document) {
            None => added.push(node.clone()),
            Some(prev) => {
                let changed = dirty_ids.contains(&nid)
                    || prev.name != node.name
                    || prev.value != node.value
                    || prev.states != node.states
                    || prev.occluded_by.map(|r| (r.tab_id, r.doc_epoch, r.node_id))
                        != node.occluded_by.map(|r| (r.tab_id, r.doc_epoch, r.node_id))
                    || prev.rect != node.rect
                    || prev.role != node.role
                    || prev.region_id != node.region_id
                    || prev.listeners != node.listeners
                    || before.parents.get(&nid) != after.parents.get(&nid)
                    || before.relationships.get(&nid) != after.relationships.get(&nid);
                if changed {
                    updated.push(node.clone());
                }
            }
        }
    }

    let present: HashSet<u64> = snapshot.nodes.iter().map(|n| n.id).collect();
    let mut removed: Vec<SnapshotRef> = snapshot.removed_refs.iter().copied()
        .filter(|r| !present.contains(&r.node_id)
            || r.tab_id.is_some_and(|tab| tab != snapshot.tab_id)
            || r.doc_epoch.is_some_and(|epoch| epoch != snapshot.doc_epoch))
        .collect();
    let removed_ids: HashSet<u64> = removed.iter().map(|r| r.node_id).collect();
    for (&nid, &prev) in &before_nodes {
        if (!same_document || !present.contains(&nid)) && !removed_ids.contains(&nid) {
            removed.push(prev.r#ref);
        }
    }

    let before_dialogs: HashSet<u64> = before
        .regions()
        .iter()
        .filter(|r| r.summary.kind == RegionKind::Dialog)
        .map(|r| r.raw_node_id)
        .collect();
    let dialogs_opened: Vec<RegionSummary> = after
        .regions()
        .iter()
        .filter(|r| {
            r.summary.kind == RegionKind::Dialog && (!same_document || !before_dialogs.contains(&r.raw_node_id))
        })
        .map(|r| r.summary.clone())
        .collect();

    let mut errors_appeared = Vec::new();
    for node in &snapshot.nodes {
        if !dirty_ids.contains(&node.id) {
            continue;
        }
        let is_alert = node.attr("role") == Some("alert")
            || node.attr("aria-invalid") == Some("true")
            || node
                .attr("class")
                .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "error"));
        if is_alert {
            let clean = node.text.trim().to_string();
            if !clean.is_empty() && !errors_appeared.contains(&clean) {
                errors_appeared.push(clean);
            }
        }
    }

    let no_effect = url_changed.is_none()
        && added.is_empty()
        && removed.is_empty()
        && updated.is_empty()
        && dialogs_opened.is_empty()
        && errors_appeared.is_empty()
        && dirty_ids.is_empty();

    let focused = after
        .regions()
        .iter()
        .flat_map(|r| r.nodes.iter())
        .find(|n| n.states.contains(&NodeState::Focused))
        .map(|n| FocusedSummary {
            r#ref: n.r#ref,
            role: n.role.clone(),
            name: n.name.clone(),
        });

    SemanticDiff {
        from_gen,
        to_gen,
        url_changed,
        added,
        removed,
        updated,
        dialogs_opened,
        errors_appeared,
        focused,
        popup_opened: None,
        expectations: Vec::new(),
        no_effect,
    }
}
