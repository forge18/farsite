//! `O(changed)` causal semantic diff builder and dead-action / loop detector.

use crate::graph::SemanticGraph;
use farsite_dom::{DomNodeId, SimDocument};
use farsite_layout::to_page_snapshot;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, FocusedSummary, NodeState, PageSnapshot, RegionKind,
    RegionSummary, SemanticDiff, SemanticNode, SnapshotRef,
};
use std::collections::{HashMap, HashSet, VecDeque};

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

/// Compute a minimal causal [`SemanticDiff`] from `SimDocument`'s dirty-bit deltas
/// plus before/after [`SemanticGraph`] views.
pub fn compute_causal_diff(
    doc: &SimDocument,
    before: &SemanticGraph,
    after: &SemanticGraph,
    prev_url: &str,
) -> SemanticDiff {
    let snapshot = to_page_snapshot(doc);
    compute_diff_from_snapshot(&snapshot, before, after, prev_url)
}

#[derive(Debug, Clone)]
struct ActionAttempt {
    action_key: String,
    target_node_id: u64,
    no_effect: bool,
}

/// Per-tab detector that catches repeated dead clicks / oscillations and suggests actionable ancestors.
#[derive(Debug, Default)]
pub struct LoopDetector {
    recent: VecDeque<ActionAttempt>,
}

impl LoopDetector {
    pub fn record_and_diagnose(
        &mut self,
        doc: &SimDocument,
        action_key: &str,
        target_id: DomNodeId,
        target_ref: SnapshotRef,
        diff: &SemanticDiff,
    ) -> Option<ActionDiagnostic> {
        let nid = target_id.as_u64();
        let repeated_no_effect = diff.no_effect
            && self
                .recent
                .iter()
                .any(|a| a.no_effect && a.action_key == action_key && a.target_node_id == nid);

        if self.recent.len() >= 8 {
            self.recent.pop_front();
        }
        self.recent.push_back(ActionAttempt {
            action_key: action_key.to_string(),
            target_node_id: nid,
            no_effect: diff.no_effect,
        });

        if !diff.no_effect {
            return None;
        }

        let suggested_ancestor = find_clickable_ancestor(doc, target_id);
        let has_listeners = !doc.listeners(target_id).is_empty();

        if repeated_no_effect {
            return Some(ActionDiagnostic {
                code: DiagnosticCode::LoopDetected,
                message: format!(
                    "repeated '{action_key}' on {target_ref} produced zero DOM/URL change"
                ),
                target: Some(target_ref),
                blocking_ref: None,
                suggested_ref: suggested_ancestor,
            });
        }

        if !has_listeners {
            let msg = match suggested_ancestor {
                Some(anc) => format!(
                    "'{action_key}' on {target_ref} had no effect (no listener); nearest clickable ancestor is {anc}"
                ),
                None => format!(
                    "'{action_key}' on {target_ref} had no effect and target has no attached listener"
                ),
            };
            return Some(ActionDiagnostic {
                code: DiagnosticCode::NoListener,
                message: msg,
                target: Some(target_ref),
                blocking_ref: None,
                suggested_ref: suggested_ancestor,
            });
        }

        None
    }
}

fn find_clickable_ancestor(doc: &SimDocument, start: DomNodeId) -> Option<SnapshotRef> {
    let mut cur = doc.parent_id(start);
    while let Some(id) = cur {
        if !doc.listeners(id).is_empty() {
            return Some(doc.snapshot_ref(id));
        }
        if let Some(tag) = doc.tag_name(id)
            && matches!(tag.as_str(), "button" | "a" | "label")
        {
            return Some(doc.snapshot_ref(id));
        }
        cur = doc.parent_id(id);
    }
    None
}
