//! `O(changed)` causal semantic diff builder and dead-action / loop detector.

use crate::graph::SemanticGraph;
use farsite_proto::{
    FocusedSummary, NodeState, PageSnapshot, Rect, RegionKind, RegionSummary, SemanticDiff,
    SemanticNode, SnapshotRef,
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
    let frame_ids: HashMap<u64, u64> = snapshot.nodes.iter().map(|n| (n.id, n.frame_id)).collect();
    let frame_scrolls = if same_document {
        detect_frame_scroll_deltas(&before_nodes, &after_nodes, &frame_ids)
    } else {
        HashMap::new()
    };

    let mut added = Vec::new();
    let mut updated = Vec::new();
    for (&nid, node) in &after_nodes {
        match before_nodes.get(&nid).filter(|_| same_document) {
            None => added.push(node.clone()),
            Some(prev) => {
                let frame_id = frame_ids.get(&nid).copied().unwrap_or(0);
                let changed = dirty_ids.contains(&nid)
                    || prev.name != node.name
                    || prev.value != node.value
                    || prev.states != node.states
                    || prev.occluded_by.map(|r| (r.tab_id, r.doc_epoch, r.node_id))
                        != node.occluded_by.map(|r| (r.tab_id, r.doc_epoch, r.node_id))
                    || rect_changed(prev.rect, node.rect, frame_scrolls.get(&frame_id).copied())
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
        && dirty_ids.is_empty()
        && frame_scrolls.is_empty();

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

type DeltaCounts = HashMap<(i32, i32), usize>;

fn detect_frame_scroll_deltas(
    before_nodes: &HashMap<u64, &SemanticNode>,
    after_nodes: &HashMap<u64, SemanticNode>,
    frame_ids: &HashMap<u64, u64>,
) -> HashMap<u64, (f32, f32)> {
    let mut frame_counts: HashMap<u64, (usize, DeltaCounts)> = HashMap::new();
    for (&nid, after) in after_nodes {
        let Some(before) = before_nodes.get(&nid) else {
            continue;
        };
        let (prev, curr) = (before.rect, after.rect);
        if prev == curr {
            continue;
        }
        let frame_id = frame_ids.get(&nid).copied().unwrap_or(0);
        let entry = frame_counts.entry(frame_id).or_default();
        entry.0 += 1;
        if (curr.width - prev.width).abs() <= 1.0 && (curr.height - prev.height).abs() <= 1.0 {
            let dx = (curr.x - prev.x).round() as i32;
            let dy = (curr.y - prev.y).round() as i32;
            if dx.abs() > 1 || dy.abs() > 1 {
                *entry.1.entry((dx, dy)).or_insert(0) += 1;
            }
        }
    }
    let mut scrolls = HashMap::new();
    for (frame_id, (moved_total, deltas)) in frame_counts {
        if let Some((&(dx, dy), _)) = deltas.iter().max_by_key(|(_, count)| **count) {
            let matching: usize = deltas
                .iter()
                .filter(|&(&(x, y), _)| (x - dx).abs() <= 1 && (y - dy).abs() <= 1)
                .map(|(_, count)| *count)
                .sum();
            if matching >= 3 && matching * 2 >= moved_total {
                scrolls.insert(frame_id, (dx as f32, dy as f32));
            }
        }
    }
    scrolls
}

fn rect_changed(prev: Rect, curr: Rect, frame_scroll: Option<(f32, f32)>) -> bool {
    if prev == curr {
        return false;
    }
    let Some((sdx, sdy)) = frame_scroll else {
        return true;
    };
    (curr.width - prev.width).abs() > 1.0
        || (curr.height - prev.height).abs() > 1.0
        || (curr.x - prev.x - sdx).abs() > 1.5
        || (curr.y - prev.y - sdy).abs() > 1.5
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SemanticOptions;
    use farsite_proto::{EngineKind, RawNode};

    fn make_button(id: u64, name: &str, y: f32) -> RawNode {
        RawNode {
            id,
            parent_id: None,
            frame_id: 0,
            tag: "button".into(),
            role: "button".into(),
            name: Some(name.into()),
            value: None,
            attrs: Vec::new(),
            text: name.into(),
            states: Vec::new(),
            rect: Some(Rect { x: 12.0, y, width: 100.0, height: 28.0 }),
            occluded_by: None,
            listeners: Vec::new(),
            opacity: 1.0,
            offscreen: false,
            untrusted_content: false,
            aria_level: None,
            aria_controls: None,
            aria_owns: None,
            aria_activedescendant: None,
            aria_describedby: None,
            aria_errormessage: None,
            is_modal_top_layer: false,
            is_popover_open: false,
            is_content_editable: false,
        }
    }

    fn make_snapshot(generation: u64, nodes: Vec<RawNode>) -> PageSnapshot {
        PageSnapshot {
            url: "http://test.local/dash".into(),
            title: "Dash".into(),
            generation,
            tab_id: 0,
            doc_epoch: 0,
            engine: EngineKind::Chrome,
            viewport: (1280, 720),
            frames: Vec::new(),
            nodes,
            dirty_ids: Vec::new(),
            removed_refs: Vec::new(),
            active_dialog: None,
        }
    }

    #[test]
    fn uniform_scroll_shift_does_not_mark_unchanged_rows_updated() {
        let before_nodes: Vec<_> = (1..=20).map(|i| make_button(i, &format!("Row {i}"), i as f32 * 40.0)).collect();
        let mut after_nodes: Vec<_> = (1..=20).map(|i| make_button(i, &format!("Row {i}"), i as f32 * 40.0 - 500.0)).collect();
        after_nodes[17].name = Some("Row 18 selected".into());
        after_nodes[17].text = "Row 18 selected".into();
        let before = make_snapshot(1, before_nodes);
        let after = make_snapshot(2, after_nodes);
        let g1 = SemanticGraph::from_snapshot(&before, SemanticOptions::default());
        let g2 = SemanticGraph::from_snapshot(&after, SemanticOptions::default());
        let diff = compute_diff_from_snapshot(&after, &g1, &g2, &before.url);
        assert_eq!(diff.updated.len(), 1);
        assert_eq!(diff.updated[0].r#ref.node_id, 18);
        assert!(!diff.no_effect);
    }

    #[test]
    fn single_element_move_or_resize_still_reports_updated() {
        let before_nodes: Vec<_> = (1..=10).map(|i| make_button(i, &format!("Row {i}"), i as f32 * 40.0)).collect();
        let mut after_nodes = before_nodes.clone();
        after_nodes[3].rect.as_mut().unwrap().y += 80.0;
        let before = make_snapshot(1, before_nodes);
        let after = make_snapshot(2, after_nodes);
        let g1 = SemanticGraph::from_snapshot(&before, SemanticOptions::default());
        let g2 = SemanticGraph::from_snapshot(&after, SemanticOptions::default());
        let diff = compute_diff_from_snapshot(&after, &g1, &g2, &before.url);
        assert_eq!(diff.updated.len(), 1);
        assert_eq!(diff.updated[0].r#ref.node_id, 4);
    }
}
