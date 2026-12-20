//! Zero-JS pure-Rust WCAG accessibility auditor over the unified [`PageSnapshot`] IR.

use farsite_proto::{NodeState, PageSnapshot, RawNode, SnapshotRef, WcagLevel};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum A11ySeverity {
    Critical,
    Serious,
    Moderate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11yViolation {
    pub rule: String,
    pub severity: A11ySeverity,
    pub wcag: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tag: Option<String>,
    pub message: String,
}

impl A11yViolation {
    pub fn fingerprint(&self) -> String {
        format!(
            "{}:{}:{}",
            self.rule,
            self.tag.as_deref().unwrap_or(""),
            self.message
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11yDiff {
    pub introduced: Vec<A11yViolation>,
    pub resolved: Vec<A11yViolation>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct A11yReport {
    pub wcag: WcagLevel,
    pub violation_count: usize,
    pub violations: Vec<A11yViolation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<A11yDiff>,
}

/// Run zero-JS WCAG structural + semantic checks directly over a [`PageSnapshot`].
pub fn audit_snapshot(snapshot: &PageSnapshot, wcag: WcagLevel) -> A11yReport {
    let mut violations = Vec::new();

    if snapshot.title.trim().is_empty() {
        violations.push(A11yViolation {
            rule: "document-title".into(),
            severity: A11ySeverity::Serious,
            wcag: "2.4.2 A".into(),
            target: None,
            tag: Some("title".into()),
            message: "document has an empty or missing <title>".into(),
        });
    }

    let has_main = snapshot
        .nodes
        .iter()
        .any(|n| n.tag == "main" || n.role == "main");
    if !has_main && !snapshot.nodes.is_empty() {
        violations.push(A11yViolation {
            rule: "landmark-main".into(),
            severity: A11ySeverity::Moderate,
            wcag: "1.3.1 A".into(),
            target: None,
            tag: None,
            message: "page is missing a <main> or role=\"main\" landmark".into(),
        });
    }

    // Track all IDs for duplicate-id and aria-labelledby/describedby integrity checks.
    let mut id_counts: HashMap<_, Vec<u64>> = HashMap::new();
    for node in &snapshot.nodes {
        if let Some(id_val) = node.attr("id")
            && !id_val.trim().is_empty()
        {
            id_counts.entry((node.tree_scope(), id_val)).or_default().push(node.id);
        }
    }
    for ((_, id_val), node_ids) in &id_counts {
        for id in node_ids.iter().skip(1) {
            violations.push(A11yViolation {
                rule: "duplicate-id".into(),
                severity: A11ySeverity::Serious,
                wcag: "4.1.1 A".into(),
                target: Some(snapshot.node_ref(*id)),
                tag: None,
                message: format!("duplicate id=\"{id_val}\""),
            });
        }
    }

    let mut prev_heading_level: Option<u8> = None;

    for node in &snapshot.nodes {
        if node.states.contains(&NodeState::Hidden) {
            continue;
        }
        let sref = snapshot.node_ref(node.id);

        // Broken ARIA IDREFS
        for (attr_name, value) in [
            ("aria-labelledby", node.attr("aria-labelledby")),
            ("aria-describedby", node.aria_describedby.as_deref().or_else(|| node.attr("aria-describedby"))),
            ("aria-controls", node.aria_controls.as_deref().or_else(|| node.attr("aria-controls"))),
            ("aria-owns", node.aria_owns.as_deref().or_else(|| node.attr("aria-owns"))),
            ("aria-activedescendant", node.aria_activedescendant.as_deref().or_else(|| node.attr("aria-activedescendant"))),
            ("aria-errormessage", node.aria_errormessage.as_deref().or_else(|| node.attr("aria-errormessage"))),
        ] {
            if let Some(val) = value {
                for tok in val.split_ascii_whitespace() {
                    if !id_counts.contains_key(&(node.tree_scope(), tok)) {
                        violations.push(A11yViolation {
                            rule: "aria-broken-ref".into(),
                            severity: A11ySeverity::Serious,
                            wcag: "4.1.2 A".into(),
                            target: Some(sref),
                            tag: Some(node.tag.clone()),
                            message: format!("{attr_name} references missing id \"{tok}\""),
                        });
                    }
                }
            }
        }

        // Image alt text
        if node.tag == "img"
            && node.attr("role") != Some("presentation")
            && node.attr("role") != Some("none")
            && node.attr("alt").is_none()
        {
            violations.push(A11yViolation {
                rule: "image-alt".into(),
                severity: A11ySeverity::Critical,
                wcag: "1.1.1 A".into(),
                target: Some(sref),
                tag: Some("img".into()),
                message: "<img> element is missing an alt attribute".into(),
            });
        }

        // Accessible names on interactive controls
        let has_name = node
            .name
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
        if node.role == "button" && !has_name {
            violations.push(A11yViolation {
                rule: "button-name".into(),
                severity: A11ySeverity::Critical,
                wcag: "4.1.2 A".into(),
                target: Some(sref),
                tag: Some(node.tag.clone()),
                message: "button has no discernible accessible name".into(),
            });
        } else if node.role == "link" && !has_name {
            violations.push(A11yViolation {
                rule: "link-name".into(),
                severity: A11ySeverity::Serious,
                wcag: "2.4.4 A".into(),
                target: Some(sref),
                tag: Some(node.tag.clone()),
                message: "link has no discernible accessible name".into(),
            });
        } else if matches!(
            node.role.as_str(),
            "textbox" | "searchbox" | "combobox" | "checkbox" | "radio"
        ) && !has_name
        {
            violations.push(A11yViolation {
                rule: "label".into(),
                severity: A11ySeverity::Critical,
                wcag: "1.3.1 A".into(),
                target: Some(sref),
                tag: Some(node.tag.clone()),
                message: format!("form control ({}) has no accessible label", node.role),
            });
        }

        // Heading hierarchy
        if let Some(level) = heading_level(&node.tag) {
            if let Some(prev) = prev_heading_level
                && level > prev + 1
            {
                violations.push(A11yViolation {
                    rule: "heading-order".into(),
                    severity: A11ySeverity::Moderate,
                    wcag: "1.3.1 AA".into(),
                    target: Some(sref),
                    tag: Some(node.tag.clone()),
                    message: format!("heading level skipped from h{prev} to h{level}"),
                });
            }
            prev_heading_level = Some(level);
        }

        // AAA touch/target size check (44x44 CSS px)
        if wcag == WcagLevel::Aaa
            && matches!(node.role.as_str(), "button" | "link" | "checkbox" | "radio")
            && let Some(rect) = node.rect
            && rect.width > 0.0
            && rect.height > 0.0
            && (rect.width < 44.0 || rect.height < 44.0)
        {
            violations.push(A11yViolation {
                rule: "target-size-aaa".into(),
                severity: A11ySeverity::Moderate,
                wcag: "2.5.5 AAA".into(),
                target: Some(sref),
                tag: Some(node.tag.clone()),
                message: format!(
                    "interactive target is {:.0}x{:.0}px (< 44x44px AAA minimum)",
                    rect.width, rect.height
                ),
            });
        }
    }

    A11yReport {
        wcag,
        violation_count: violations.len(),
        violations,
        diff: None,
    }
}

/// Check keyboard reachability, tab order, and open dialog focus targets.
pub fn audit_keyboard_navigation(snapshot: &PageSnapshot) -> Vec<A11yViolation> {
    let mut violations = Vec::new();
    let nodes: HashMap<_, _> = snapshot.nodes.iter().map(|node| (node.id, node)).collect();

    for node in snapshot
        .nodes
        .iter()
        .filter(|node| is_keyboard_visible(node))
    {
        let target = Some(snapshot.node_ref(node.id));
        let tag = Some(node.tag.clone());
        let tabindex = parsed_tabindex(node);
        if tabindex.is_some_and(|value| value > 0) {
            violations.push(A11yViolation {
                rule: "tabindex-positive".into(),
                severity: A11ySeverity::Moderate,
                wcag: "2.4.3 A".into(),
                target,
                tag: tag.clone(),
                message: "positive tabindex breaks the natural DOM focus order".into(),
            });
        }

        let non_native_interactive = !is_native_focusable(node)
            && (is_interactive_role(&node.role)
                || (node
                    .listeners
                    .iter()
                    .any(|event| event.eq_ignore_ascii_case("click"))
                    && !matches!(node.tag.as_str(), "body" | "html" | "document")
                    && !contains_focusable_descendant(node, snapshot, &nodes)));
        let composite_managed = is_composite_managed(node, &nodes);
        let native_skipped = is_native_control(node)
            && tabindex == Some(-1)
            && is_interactive_role(&node.role)
            && node
                .name
                .as_deref()
                .is_some_and(|name| !name.trim().is_empty())
            && !composite_managed;
        if (non_native_interactive
            && !has_contenteditable(node)
            && !composite_managed
            && !tabindex.is_some_and(|value| value >= 0))
            || native_skipped
        {
            violations.push(A11yViolation {
                rule: "keyboard-unreachable".into(),
                severity: A11ySeverity::Serious,
                wcag: "2.1.1 A".into(),
                target,
                tag: tag.clone(),
                message: "interactive control is not reachable by keyboard navigation".into(),
            });
        }

        if is_open_dialog(node)
            && !snapshot.nodes.iter().any(|descendant| {
                descendant.id != node.id
                    && is_descendant(descendant, node.id, &nodes)
                    && is_keyboard_visible(descendant)
                    && is_dialog_focusable(descendant)
            })
        {
            violations.push(A11yViolation {
                rule: "dialog-focus-trap".into(),
                severity: A11ySeverity::Serious,
                wcag: "2.1.2 A / 2.4.3 A".into(),
                target,
                tag,
                message: "open dialog has no focusable control or dismiss action".into(),
            });
        }
    }

    violations
}

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "checkbox",
    "radio",
    "switch",
    "tab",
    "menuitem",
    "menuitemcheckbox",
    "menuitemradio",
    "option",
    "combobox",
    "slider",
    "spinbutton",
    "textbox",
    "searchbox",
    "treeitem",
];

fn is_keyboard_visible(node: &RawNode) -> bool {
    !node.states.iter().any(|state| {
        matches!(
            state,
            NodeState::Hidden | NodeState::Disabled | NodeState::Inert
        )
    })
}

fn parsed_tabindex(node: &RawNode) -> Option<i32> {
    node.attr("tabindex")?.trim().parse().ok()
}

fn is_interactive_role(role: &str) -> bool {
    INTERACTIVE_ROLES
        .iter()
        .any(|candidate| role.eq_ignore_ascii_case(candidate))
}

fn has_contenteditable(node: &RawNode) -> bool {
    node.is_content_editable
        || node
            .attr("contenteditable")
            .is_some_and(|value| !value.trim().eq_ignore_ascii_case("false"))
}

fn is_native_focusable(node: &RawNode) -> bool {
    match node.tag.as_str() {
        "a" | "area" => node.attr("href").is_some(),
        "button" | "select" | "textarea" | "summary" | "details" | "iframe" => true,
        "input" => !node
            .attr("type")
            .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden")),
        "audio" | "video" => node.attr("controls").is_some(),
        _ => false,
    }
}

fn is_native_control(node: &RawNode) -> bool {
    matches!(node.tag.as_str(), "button" | "select" | "textarea")
        || (node.tag == "input"
            && !node
                .attr("type")
                .is_some_and(|kind| kind.eq_ignore_ascii_case("hidden")))
        || (node.tag == "a" && node.attr("href").is_some())
}

fn is_composite_managed(node: &RawNode, nodes: &HashMap<u64, &RawNode>) -> bool {
    node.aria_activedescendant.is_some()
        || node.attr("aria-activedescendant").is_some()
        || std::iter::successors(node.parent_id, |id| {
            nodes.get(id).and_then(|parent| parent.parent_id)
        })
        .filter_map(|id| nodes.get(&id))
        .any(|parent| {
            parent.aria_activedescendant.is_some()
                || parent.attr("aria-activedescendant").is_some()
                || parent.role == "tabpanel"
                || parent.tag == "select"
        })
}

fn contains_focusable_descendant(
    node: &RawNode,
    snapshot: &PageSnapshot,
    nodes: &HashMap<u64, &RawNode>,
) -> bool {
    snapshot.nodes.iter().any(|descendant| {
        descendant.id != node.id
            && is_descendant(descendant, node.id, nodes)
            && is_keyboard_visible(descendant)
            && (is_dialog_focusable(descendant) || has_contenteditable(descendant))
    })
}

fn is_descendant(node: &RawNode, ancestor_id: u64, nodes: &HashMap<u64, &RawNode>) -> bool {
    std::iter::successors(node.parent_id, |id| {
        nodes.get(id).and_then(|parent| parent.parent_id)
    })
    .any(|id| id == ancestor_id)
}

fn is_dialog_focusable(node: &RawNode) -> bool {
    let tabindex = parsed_tabindex(node);
    (is_native_focusable(node) && tabindex != Some(-1))
        || tabindex.is_some_and(|value| value >= 0)
        || has_contenteditable(node)
}

fn is_open_dialog(node: &RawNode) -> bool {
    matches!(node.role.as_str(), "dialog" | "alertdialog")
        || (node.tag == "dialog" && node.attr("open").is_some())
}

/// Compute newly introduced vs. resolved accessibility violations between two reports.
pub fn diff_a11y_reports(prev: &A11yReport, cur: &A11yReport) -> A11yDiff {
    fn unmatched(source: &[A11yViolation], other: &[A11yViolation]) -> Vec<A11yViolation> {
        let identity = |v: &A11yViolation| (v.fingerprint(),
            v.target.map(|r| (r.tab_id, r.doc_epoch, r.node_id)));
        let mut counts = HashMap::new();
        for violation in other {
            *counts.entry(identity(violation)).or_insert(0usize) += 1;
        }
        source.iter().filter(|v| {
            let count = counts.entry(identity(v)).or_default();
            if *count == 0 { true } else { *count -= 1; false }
        }).cloned().collect()
    }
    A11yDiff {
        introduced: unmatched(&cur.violations, &prev.violations),
        resolved: unmatched(&prev.violations, &cur.violations),
    }
}

fn heading_level(tag: &str) -> Option<u8> {
    match tag {
        "h1" => Some(1),
        "h2" => Some(2),
        "h3" => Some(3),
        "h4" => Some(4),
        "h5" => Some(5),
        "h6" => Some(6),
        _ => None,
    }
}

#[cfg(test)]
mod keyboard_tests {
    use super::*;
    use farsite_proto::{EngineKind, Rect};

    fn node(id: u64, parent_id: Option<u64>, tag: &str, role: &str) -> RawNode {
        RawNode {
            id,
            parent_id,
            frame_id: 0,
            tag: tag.into(),
            role: role.into(),
            name: Some(format!("control {id}")),
            value: None,
            attrs: Vec::new(),
            text: String::new(),
            states: Vec::new(),
            rect: Some(Rect {
                x: 0.0,
                y: 0.0,
                width: 10.0,
                height: 10.0,
            }),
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

    fn snapshot(nodes: Vec<RawNode>) -> PageSnapshot {
        PageSnapshot {
            url: "https://a11y.test".into(),
            title: "Keyboard audit".into(),
            generation: 1,
            tab_id: 0,
            doc_epoch: 0,
            engine: EngineKind::Chrome,
            viewport: (800, 600),
            frames: Vec::new(),
            nodes,
            dirty_ids: Vec::new(),
            removed_refs: Vec::new(),
            active_dialog: None,
        }
    }

    #[test]
    fn positive_tabindex_is_reported() {
        let mut item = node(1, None, "div", "generic");
        item.attrs.push(("tabindex".into(), "5".into()));
        let report = audit_keyboard_navigation(&snapshot(vec![item]));
        assert!(
            report
                .iter()
                .any(|violation| violation.rule == "tabindex-positive")
        );
    }

    #[test]
    fn interactive_controls_need_keyboard_reachability() {
        let unreachable = node(1, None, "div", "button");
        let mut tabbable = node(2, None, "div", "button");
        tabbable.attrs.push(("tabindex".into(), "0".into()));
        let mut skipped = node(4, None, "button", "button");
        skipped.attrs.push(("tabindex".into(), "-1".into()));
        let report = audit_keyboard_navigation(&snapshot(vec![
            unreachable.clone(),
            tabbable,
            node(3, None, "button", "button"),
            skipped,
        ]));
        assert_eq!(
            report
                .iter()
                .filter(|violation| violation.rule == "keyboard-unreachable")
                .count(),
            2
        );
        assert_eq!(
            report[0].target,
            Some(snapshot(vec![unreachable.clone()]).node_ref(1))
        );
    }

    #[test]
    fn open_dialog_without_a_focusable_descendant_is_reported() {
        let dialog = node(1, None, "div", "dialog");
        let report = audit_keyboard_navigation(&snapshot(vec![dialog.clone()]));
        assert!(
            report
                .iter()
                .any(|violation| violation.rule == "dialog-focus-trap")
        );
        let close = node(2, Some(1), "button", "button");
        let report = audit_keyboard_navigation(&snapshot(vec![dialog, close]));
        assert!(
            !report
                .iter()
                .any(|violation| violation.rule == "dialog-focus-trap")
        );
    }

    #[test]
    fn hidden_disabled_and_inert_nodes_are_ignored() {
        let mut hidden = node(1, None, "div", "button");
        hidden.attrs.push(("tabindex".into(), "5".into()));
        hidden.states.push(NodeState::Hidden);
        let mut disabled = node(2, None, "button", "button");
        disabled.attrs.push(("tabindex".into(), "5".into()));
        disabled.states.push(NodeState::Disabled);
        let mut inert = node(3, None, "div", "button");
        inert.states.push(NodeState::Inert);
        assert!(audit_keyboard_navigation(&snapshot(vec![hidden, disabled, inert])).is_empty());
    }
}
