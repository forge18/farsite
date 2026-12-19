//! Zero-JS pure-Rust WCAG accessibility auditor over the unified [`PageSnapshot`] IR.

use farsite_proto::{NodeState, PageSnapshot, SnapshotRef, WcagLevel};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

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
    let generation = snapshot.generation;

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
    let mut id_counts: HashMap<&str, Vec<u64>> = HashMap::new();
    for node in &snapshot.nodes {
        if let Some(id_val) = node.attr("id")
            && !id_val.trim().is_empty()
        {
            id_counts.entry(id_val.trim()).or_default().push(node.id);
        }
    }
    let all_ids: HashSet<&str> = id_counts.keys().copied().collect();
    for (id_val, node_ids) in &id_counts {
        if node_ids.len() > 1 {
            violations.push(A11yViolation {
                rule: "duplicate-id".into(),
                severity: A11ySeverity::Serious,
                wcag: "4.1.1 A".into(),
                target: Some(SnapshotRef::new(generation, node_ids[1])),
                tag: None,
                message: format!("duplicate id=\"{id_val}\" appears {} times", node_ids.len()),
            });
        }
    }

    let mut prev_heading_level: Option<u8> = None;

    for node in &snapshot.nodes {
        if node.states.contains(&NodeState::Hidden) {
            continue;
        }
        let sref = SnapshotRef::new(generation, node.id);

        // Broken ARIA IDREFS
        for attr_name in ["aria-labelledby", "aria-describedby"] {
            if let Some(val) = node.attr(attr_name) {
                for tok in val.split_ascii_whitespace() {
                    if !all_ids.contains(tok) {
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

/// Compute newly introduced vs. resolved accessibility violations between two reports.
pub fn diff_a11y_reports(prev: &A11yReport, cur: &A11yReport) -> A11yDiff {
    let prev_fps: HashSet<String> = prev.violations.iter().map(A11yViolation::fingerprint).collect();
    let cur_fps: HashSet<String> = cur.violations.iter().map(A11yViolation::fingerprint).collect();
    let introduced = cur
        .violations
        .iter()
        .filter(|v| !prev_fps.contains(&v.fingerprint()))
        .cloned()
        .collect();
    let resolved = prev
        .violations
        .iter()
        .filter(|v| !cur_fps.contains(&v.fingerprint()))
        .cloned()
        .collect();
    A11yDiff {
        introduced,
        resolved,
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
