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
    let from_gen = before.region_map().generation;
    let to_gen = snapshot.generation;

    let url_changed = if snapshot.url != prev_url {
        Some(snapshot.url.clone())
    } else {
        None
    };

    let mut before_nodes: HashMap<u64, &SemanticNode> = HashMap::new();
    for r in before.regions() {
        for n in &r.nodes {
            before_nodes.insert(n.r#ref.node_id, n);
        }
    }
    let mut after_nodes: HashMap<u64, &SemanticNode> = HashMap::new();
    for r in after.regions() {
        for n in &r.nodes {
            after_nodes.insert(n.r#ref.node_id, n);
        }
    }

    let dirty_ids: HashSet<u64> = snapshot.dirty_ids.iter().copied().collect();

    let mut added = Vec::new();
    let mut updated = Vec::new();
    for (&nid, &node) in &after_nodes {
        match before_nodes.get(&nid) {
            None => added.push(node.clone()),
            Some(prev) => {
                let changed = dirty_ids.contains(&nid)
                    || prev.name != node.name
                    || prev.value != node.value
                    || prev.states != node.states
                    || prev.occluded_by != node.occluded_by;
                if changed {
                    updated.push(node.clone());
                }
            }
        }
    }

    let mut removed: Vec<SnapshotRef> = snapshot.removed_refs.clone();
    let removed_ids: HashSet<u64> = removed.iter().map(|r| r.node_id).collect();
    for (&nid, &prev) in &before_nodes {
        if !after_nodes.contains_key(&nid) && !removed_ids.contains(&nid) {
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
            r.summary.kind == RegionKind::Dialog && !before_dialogs.contains(&r.raw_node_id)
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
