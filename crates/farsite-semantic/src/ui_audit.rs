//! Layout and live-rendering checks layered over the semantic snapshot.

use crate::{SemanticGraph, audit_keyboard_navigation, audit_snapshot};
use farsite_proto::{PageSnapshot, Rect, SnapshotRef, WcagLevel};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LiveUiProbe {
    pub scroll_width: f32,
    pub viewport_width: f32,
    #[serde(default)]
    pub clipped: Vec<Rect>,
    #[serde(default)]
    pub broken_images: Vec<Rect>,
    #[serde(default)]
    pub failed_fonts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiViolation {
    pub rule: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets: Vec<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAuditReport {
    pub clean: bool,
    pub violation_count: usize,
    pub violations: Vec<UiViolation>,
}

pub fn audit_ui(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    probe: &LiveUiProbe,
    check_contrast: bool,
) -> UiAuditReport {
    let mut violations = Vec::new();
    if probe.scroll_width > probe.viewport_width + 1.0 {
        violations.push(violation(
            "horizontal-overflow",
            vec![],
            None,
            "document scroll width exceeds viewport",
        ));
    }
    for node in &snapshot.nodes {
        if violations
            .iter()
            .filter(|v| v.rule == "horizontal-overflow")
            .count()
            >= 10
        {
            break;
        }
        if let Some(rect) = node
            .rect
            .filter(|r| r.x + r.width > snapshot.viewport.0 as f32 + 1.0)
        {
            violations.push(violation(
                "horizontal-overflow",
                vec![snapshot.node_ref(node.id)],
                Some(rect),
                "element extends past viewport",
            ));
        }
    }
    for rect in &probe.clipped {
        violations.push(violation(
            "clipped-text",
            vec![],
            Some(*rect),
            "text is clipped",
        ));
    }
    for rect in &probe.broken_images {
        violations.push(violation(
            "broken-image",
            vec![],
            Some(*rect),
            "image failed to load",
        ));
    }
    for font in &probe.failed_fonts {
        violations.push(violation(
            "failed-font",
            vec![],
            None,
            format!("font failed to load: {font}"),
        ));
    }
    let raw: HashMap<_, _> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
    for item in audit_keyboard_navigation(snapshot) {
        let rect = item
            .target
            .and_then(|target| raw.get(&target.node_id).and_then(|node| node.rect));
        violations.push(violation(
            &item.rule,
            item.target.into_iter().collect(),
            rect,
            item.message,
        ));
    }
    let mut targets = HashMap::new();
    for region in graph.regions() {
        for node in &region.nodes {
            targets.insert(node.r#ref.node_id, node);
        }
    }
    let nodes: Vec<_> = targets.values().copied().collect();
    for (i, a) in nodes.iter().enumerate() {
        for b in nodes.iter().skip(i + 1) {
            let (Some(ra), Some(rb)) = (raw.get(&a.r#ref.node_id), raw.get(&b.r#ref.node_id))
            else {
                continue;
            };
            if ra.is_visually_hidden()
                || rb.is_visually_hidden()
                || ra.frame_id != rb.frame_id
                || ancestor(ra.id, rb.id, &raw)
                || ancestor(rb.id, ra.id, &raw)
            {
                continue;
            }
            let area = intersection(a.rect, b.rect);
            let smaller = (a.rect.width * a.rect.height).min(b.rect.width * b.rect.height);
            if area > 16.0 && area >= smaller * 0.15 {
                violations.push(violation(
                    "overlapping-targets",
                    vec![a.r#ref, b.r#ref],
                    Some(a.rect),
                    "visible interactive targets overlap",
                ));
            }
        }
    }
    if check_contrast {
        for item in audit_snapshot(snapshot, WcagLevel::Aa)
            .violations
            .into_iter()
            .filter(|v| v.rule == "color-contrast")
        {
            violations.push(violation(
                "color-contrast",
                item.target.into_iter().collect(),
                None,
                item.message,
            ));
        }
    }
    UiAuditReport {
        clean: violations.is_empty(),
        violation_count: violations.len(),
        violations,
    }
}

fn violation(
    rule: &str,
    targets: Vec<SnapshotRef>,
    rect: Option<Rect>,
    message: impl Into<String>,
) -> UiViolation {
    UiViolation {
        rule: rule.into(),
        targets,
        rect,
        message: message.into(),
    }
}
fn intersection(a: Rect, b: Rect) -> f32 {
    ((a.x + a.width).min(b.x + b.width) - a.x.max(b.x)).max(0.0)
        * ((a.y + a.height).min(b.y + b.height) - a.y.max(b.y)).max(0.0)
}
fn ancestor(a: u64, b: u64, nodes: &HashMap<u64, &farsite_proto::RawNode>) -> bool {
    let mut p = nodes.get(&b).and_then(|n| n.parent_id);
    while let Some(id) = p {
        if id == a {
            return true;
        }
        p = nodes.get(&id).and_then(|n| n.parent_id);
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{EngineKind, NodeState, RawNode};

    fn node(id: u64, parent_id: Option<u64>, x: f32) -> RawNode {
        RawNode {
            id,
            parent_id,
            frame_id: 0,
            tag: "button".into(),
            role: "button".into(),
            name: Some(format!("b{id}")),
            value: None,
            attrs: vec![],
            text: String::new(),
            states: vec![NodeState::Focused],
            rect: Some(Rect {
                x,
                y: 2.0,
                width: 20.0,
                height: 20.0,
            }),
            occluded_by: None,
            listeners: vec![],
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

    #[test]
    fn reports_probe_failures_overflow_and_overlapping_targets() {
        let snapshot = PageSnapshot {
            url: "x".into(),
            title: "x".into(),
            generation: 1,
            tab_id: 0,
            doc_epoch: 0,
            engine: EngineKind::Chrome,
            viewport: (100, 100),
            frames: vec![],
            nodes: vec![node(1, None, 5.0), node(2, None, 10.0), node(3, None, 90.0)],
            dirty_ids: vec![],
            removed_refs: vec![],
            active_dialog: None,
        };
        let graph = SemanticGraph::from_snapshot(&snapshot, Default::default());
        let rect = Rect { x: 1.0, y: 1.0, width: 2.0, height: 2.0 };
        let probe = LiveUiProbe { scroll_width: 120.0, viewport_width: 100.0, clipped: vec![rect], broken_images: vec![rect], failed_fonts: vec!["LateFont".into()] };
        let report = audit_ui(&snapshot, &graph, &probe, false);
        assert!(!report.clean);
        for rule in ["horizontal-overflow", "overlapping-targets", "clipped-text", "broken-image", "failed-font"] {
            assert!(report.violations.iter().any(|v| v.rule == rule));
        }
    }

    #[test]
    fn reports_keyboard_navigation_findings() {
        let mut positive = node(1, None, 5.0);
        positive.attrs.push(("tabindex".into(), "5".into()));
        let mut unreachable = node(2, None, 40.0);
        unreachable.tag = "div".into();
        let snapshot = PageSnapshot {
            url: "x".into(),
            title: "x".into(),
            generation: 1,
            tab_id: 0,
            doc_epoch: 0,
            engine: EngineKind::Chrome,
            viewport: (100, 100),
            frames: vec![],
            nodes: vec![positive, unreachable],
            dirty_ids: vec![],
            removed_refs: vec![],
            active_dialog: None,
        };
        let graph = SemanticGraph::from_snapshot(&snapshot, Default::default());
        let report = audit_ui(&snapshot, &graph, &LiveUiProbe::default(), false);
        let keyboard: Vec<_> = report
            .violations
            .iter()
            .filter(|item| item.rule.ends_with("positive") || item.rule == "keyboard-unreachable")
            .collect();
        assert_eq!(keyboard.len(), 2);
        assert!(
            keyboard
                .iter()
                .all(|item| !item.targets.is_empty() && item.rect.is_some())
        );
    }
}
