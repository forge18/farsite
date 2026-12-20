//! Skeleton-and-drill semantic graph (`map` + `zoom`) built directly from the
//! engine-agnostic [`PageSnapshot`] IR, with *UCM* untrusted-content masking and
//! *WebOperator* modal auto-scoping + repeating-card collapsing.

use crate::health::classify_page_health;
use farsite_proto::{
    NodeState, PageHealthReport, PageHealthStatus, PageSnapshot, RawNode, Rect, RegionId,
    RegionKind, RegionMap, RegionSummary, SemanticNode, ZoomView,
};
use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

pub const MASKED_PLACEHOLDER: &str = "[MASKED_UNTRUSTED_CONTENT]";

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "listbox",
    "tab",
    "option",
    "menuitem",
    "switch",
    "slider",
    "spinbutton",
    "treeitem",
    "menuitemcheckbox",
    "menuitemradio",
    "gridcell",
    "summary",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SemanticOptions {
    /// *UCM* (Untrusted Content Masking): strip zero-opacity/offscreen hidden text
    /// and mask untrusted/UGC text until explicitly extracted.
    pub mask_untrusted: bool,
    /// *WebOperator*: scope interactive regions to active modal dialogs and open popovers.
    pub scope_active_modal: bool,
    /// *WebOperator*: collapse large repeating-card equivalence groups (>12 controls)
    /// while annotating the repeating pattern in the region hint.
    pub collapse_repeating: bool,
}

#[derive(Debug, Clone)]
pub struct RegionEntry {
    pub summary: RegionSummary,
    pub raw_node_id: u64,
    pub nodes: Vec<SemanticNode>,
    pub untrusted: bool,
    pub is_active_modal: bool,
}

/// Compact semantic index built from [`PageSnapshot`] (works identically across Chrome CDP, Firefox BiDi, and WebKit WebDriver).
#[derive(Debug, Clone)]
pub struct SemanticGraph {
    url: String,
    title: String,
    generation: u64,
    tab_id: u64,
    doc_epoch: u64,
    regions: Vec<RegionEntry>,
    region_by_id: HashMap<RegionId, usize>,
    page_health: PageHealthReport,
    options: SemanticOptions,
    pub(crate) parents: HashMap<u64, u64>,
    pub(crate) causal_nodes: Vec<SemanticNode>,
    pub(crate) relationships: HashMap<u64, Vec<Option<String>>>,
    pub(crate) aria_tree: crate::schema::AriaTree,
}

impl SemanticGraph {
    pub fn from_snapshot(snapshot: &PageSnapshot, options: SemanticOptions) -> Self {
        let mut node_by_id: HashMap<u64, &RawNode> = HashMap::with_capacity(snapshot.nodes.len());
        let parents = semantic_parents(&snapshot.nodes);
        let mut children_by_parent: HashMap<u64, Vec<u64>> = HashMap::new();
        for node in &snapshot.nodes {
            node_by_id.insert(node.id, node);
            if let Some(&pid) = parents.get(&node.id) {
                children_by_parent.entry(pid).or_default().push(node.id);
            }
        }

        let mut regions: Vec<RegionEntry> = Vec::new();
        let mut node_to_region: HashMap<u64, usize> = HashMap::new();

        for node in &snapshot.nodes {
            if is_hidden_in_snapshot(node.id, &node_by_id, options.mask_untrusted) {
                continue;
            }
            let Some((kind, mut label, mut hint)) =
                classify_region_raw(node, &node_by_id, &children_by_parent, options.mask_untrusted)
            else {
                continue;
            };
            let is_active_modal = kind == RegionKind::Dialog && is_active_overlay(node);
            if options.mask_untrusted && node.untrusted_content {
                if label.is_some() {
                    label = Some(MASKED_PLACEHOLDER.to_string());
                }
                hint = Some("untrusted content masked; use extract <region>".to_string());
            }
            let region_id = stable_region_id(snapshot, node.frame_id, node.id);
            let idx = regions.len();
            regions.push(RegionEntry {
                summary: RegionSummary {
                    id: region_id,
                    kind,
                    label,
                    interactive_count: 0,
                    hint,
                },
                raw_node_id: node.id,
                nodes: Vec::new(),
                untrusted: node.untrusted_content,
                is_active_modal,
            });
            node_to_region.insert(node.id, idx);
        }

        // Fallback single root region if page had no semantic landmarks/forms/tables/dialogs.
        if regions.is_empty() {
            let root_id = snapshot
                .nodes
                .iter()
                .find(|n| n.tag.eq_ignore_ascii_case("body"))
                .or_else(|| snapshot.nodes.first())
                .map(|n| n.id)
                .unwrap_or(0);
            regions.push(RegionEntry {
                summary: RegionSummary {
                    id: stable_region_id(snapshot, node_by_id.get(&root_id).map_or(0, |n| n.frame_id), root_id),
                    kind: RegionKind::Main,
                    label: non_empty(&snapshot.title),
                    interactive_count: 0,
                    hint: None,
                },
                raw_node_id: root_id,
                nodes: Vec::new(),
                untrusted: false,
                is_active_modal: false,
            });
            node_to_region.insert(root_id, 0);
        }

        let active_modals: Vec<u64> = regions
            .iter()
            .filter(|r| r.is_active_modal)
            .map(|r| r.raw_node_id)
            .collect();

        // Assign every visible interactive element to its nearest enclosing region.
        for node in &snapshot.nodes {
            if is_hidden_in_snapshot(node.id, &node_by_id, options.mask_untrusted) {
                continue;
            }
            let role = effective_role(node);
            if !is_interactive(node, role) {
                continue;
            }
            let Some(rect) = node.rect else {
                continue;
            };
            if rect.width <= 0.0 || rect.height <= 0.0 {
                continue;
            }

            let region_idx = match find_enclosing_region_raw(node.id, &parents, &node_to_region) {
                Some(idx) => idx,
                None if options.scope_active_modal && !active_modals.is_empty() => continue,
                None => 0,
            };
            let region_id = regions[region_idx].summary.id;

            let role_out = role.to_string();

            let is_password = node.tag.eq_ignore_ascii_case("input")
                && node
                    .attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("password"));
            let (name, value) = if options.mask_untrusted
                && (node.untrusted_content || has_suspicious_a11y_divergence(node))
            {
                regions[region_idx].untrusted = true;
                if !node.untrusted_content && regions[region_idx].summary.hint.is_none() {
                    regions[region_idx].summary.hint =
                        Some("suspicious a11y divergence masked".to_string());
                }
                (
                    Some(MASKED_PLACEHOLDER.to_string()),
                    node.value.as_ref().map(|_| MASKED_PLACEHOLDER.to_string()),
                )
            } else {
                let safe_val = if is_password {
                    node.value.as_ref().map(|_| "[REDACTED]".to_string())
                } else {
                    node.value.as_deref().map(|s| truncate_str(s, 80))
                };
                (
                    node.name.as_deref().map(|s| truncate_str(s, 80)),
                    safe_val,
                )
            };

            regions[region_idx].nodes.push(SemanticNode {
                r#ref: snapshot.node_ref(node.id),
                role: role_out,
                name,
                value,
                states: node.states.clone(),
                rect: Rect {
                    x: rect.x.round(),
                    y: rect.y.round(),
                    width: rect.width.round(),
                    height: rect.height.round(),
                },
                occluded_by: node.occluded_by,
                listeners: node.listeners.clone(),
                region_id,
            });
            regions[region_idx].summary.interactive_count += 1;
        }

        // Drop empty `main` wrappers only when another region is nested inside that `main`.
        if regions.len() > 1 {
            let region_nodes: Vec<u64> = regions.iter().map(|r| r.raw_node_id).collect();
            regions.retain(|r| {
                if r.summary.kind == RegionKind::Main && r.summary.interactive_count == 0 {
                    let has_nested_region = region_nodes.iter().any(|&other| {
                        other != r.raw_node_id
                            && is_ancestor_raw(r.raw_node_id, other, &parents)
                    });
                    !has_nested_region
                } else {
                    true
                }
            });
        }

        // WebOperator modal auto-scoping: focus on active overlays and their nested regions.
        if options.scope_active_modal && !active_modals.is_empty() {
            regions.retain(|r| {
                r.is_active_modal
                    || active_modals
                        .iter()
                        .any(|&mid| is_ancestor_raw(mid, r.raw_node_id, &parents))
            });
            for r in &mut regions {
                if r.is_active_modal {
                    r.summary.hint = Some("modal overlay (scoped)".to_string());
                }
            }
        }

        // Keep uncollapsed, precise geometry for causal comparisons.
        let causal_nodes = regions.iter().flat_map(|r| &r.nodes).map(|node| {
            let mut node = node.clone();
            if let Some(rect) = node_by_id[&node.r#ref.node_id].rect {
                node.rect = rect;
            }
            node
        }).collect();

        // WebOperator repeating-card equivalence collapsing for large homogeneous regions.
        if options.collapse_repeating {
            for r in &mut regions {
                collapse_repeating_controls(r);
            }
        }

        let region_by_id = regions.iter().enumerate()
            .map(|(idx, entry)| (entry.summary.id, idx)).collect();

        let page_health = classify_page_health(snapshot, None);

        Self {
            url: snapshot.url.clone(),
            title: snapshot.title.clone(),
            generation: snapshot.generation,
            tab_id: snapshot.tab_id,
            doc_epoch: snapshot.doc_epoch,
            regions,
            region_by_id,
            page_health,
            options,
            aria_tree: crate::schema::AriaTree::from_nodes(&snapshot.nodes, &parents, options.mask_untrusted),
            parents,
            causal_nodes,
            relationships: snapshot.nodes.iter().map(|n| (n.id, vec![
                n.parent_id.map(|id| id.to_string()),
                Some(n.frame_id.to_string()),
                n.tree_scope().1.map(str::to_owned),
                n.aria_controls.clone().or_else(|| n.attr("aria-controls").map(str::to_owned)),
                n.aria_owns.clone().or_else(|| n.attr("aria-owns").map(str::to_owned)),
                n.aria_activedescendant.clone().or_else(|| n.attr("aria-activedescendant").map(str::to_owned)),
                n.aria_describedby.clone().or_else(|| n.attr("aria-describedby").map(str::to_owned)),
                n.aria_errormessage.clone().or_else(|| n.attr("aria-errormessage").map(str::to_owned)),
                n.attr("aria-labelledby").map(str::to_owned),
            ])).collect(),
        }
    }

    pub fn page_health(&self) -> &PageHealthReport {
        &self.page_health
    }

    pub fn set_page_health(&mut self, report: PageHealthReport) {
        self.page_health = report;
    }

    pub fn region_map(&self) -> RegionMap {
        RegionMap {
            url: self.url.clone(),
            title: self.title.clone(),
            generation: self.generation,
            tab_id: self.tab_id,
            doc_epoch: self.doc_epoch,
            regions: self.regions.iter().map(|r| r.summary.clone()).collect(),
            page_health: (self.page_health.status != PageHealthStatus::Ready)
                .then(|| self.page_health.clone()),
        }
    }

    pub fn zoom(&self, region_id: RegionId) -> Option<ZoomView> {
        let idx = *self.region_by_id.get(&region_id)?;
        let entry = &self.regions[idx];
        Some(ZoomView {
            generation: self.generation,
            region: entry.summary.clone(),
            nodes: entry.nodes.clone(),
        })
    }

    pub fn region_node_id(&self, region_id: RegionId) -> Option<u64> {
        let idx = *self.region_by_id.get(&region_id)?;
        Some(self.regions[idx].raw_node_id)
    }

    pub fn region_entry(&self, region_id: RegionId) -> Option<&RegionEntry> {
        let idx = *self.region_by_id.get(&region_id)?;
        Some(&self.regions[idx])
    }

    pub fn regions(&self) -> &[RegionEntry] {
        &self.regions
    }

    pub(crate) fn changed_node(&self, snapshot: &PageSnapshot, raw: &RawNode, previous: &SemanticNode) -> SemanticNode {
        let (name, value) = if self.options.mask_untrusted {
            // This node is outside the current exposed graph, so do not surface
            // its raw content while untrusted-content masking is enabled.
            (None, None)
        } else {
            let (name, value) = safe_name_value(raw, false);
            (name.map(|name| truncate_str(&name, 80)), value.map(|value| truncate_str(&value, 80)))
        };
        let mut states = raw.states.clone();
        if raw.is_visually_hidden() && !states.contains(&NodeState::Hidden) {
            states.push(NodeState::Hidden);
        }
        let region_id = self.regions.iter().find(|entry| {
            entry.raw_node_id == raw.id || is_ancestor_raw(entry.raw_node_id, raw.id, &self.parents)
        }).map_or(previous.region_id, |entry| entry.summary.id);
        SemanticNode {
            r#ref: snapshot.node_ref(raw.id),
            role: effective_role(raw).to_string(),
            name,
            value,
            states,
            rect: raw.rect.unwrap_or(Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }),
            occluded_by: raw.occluded_by,
            listeners: raw.listeners.clone(),
            region_id,
        }
    }

    /// Search the uncollapsed DOM within the graph's currently scoped regions.
    pub(crate) fn locator_nodes(
        &self,
        snapshot: &PageSnapshot,
        include_non_interactive: bool,
        search_named: bool,
        visibility: Option<bool>,
    ) -> Vec<SemanticNode> {
        if (self.generation, self.tab_id, self.doc_epoch)
            != (snapshot.generation, snapshot.tab_id, snapshot.doc_epoch)
        {
            return Vec::new();
        }
        let by_id: HashMap<_, _> = snapshot.nodes.iter().map(|node| (node.id, node)).collect();
        let region_indices: HashMap<_, _> = self.regions.iter().enumerate()
            .map(|(idx, entry)| (entry.raw_node_id, idx)).collect();
        let scoped = self.options.scope_active_modal
            && self.regions.iter().any(|entry| entry.is_active_modal);
        let must_be_visible = self.options.mask_untrusted || visibility != Some(false);
        let strict_visibility = self.options.mask_untrusted || visibility == Some(true);
        let mut candidates = Vec::new();
        for raw in &snapshot.nodes {
            if must_be_visible
                && (is_hidden_in_snapshot(raw.id, &by_id, strict_visibility)
                    || (visibility == Some(true) && raw.is_visually_hidden()))
            {
                continue;
            }
            let role = effective_role(raw);
            if !include_non_interactive && !is_interactive(raw, role)
                && !(search_named && is_searchable_content(raw, role))
            {
                continue;
            }
            let region_idx = match find_enclosing_region_raw(raw.id, &self.parents, &region_indices) {
                Some(idx) => idx,
                None if scoped => continue,
                None => 0,
            };
            let Some(entry) = self.regions.get(region_idx) else {
                continue;
            };
            let (name, value) = safe_name_value(raw, self.options.mask_untrusted);
            candidates.push(SemanticNode {
                r#ref: snapshot.node_ref(raw.id),
                role: role.to_string(),
                name,
                value,
                states: raw.states.clone(),
                rect: raw.rect.unwrap_or(Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }),
                occluded_by: raw.occluded_by,
                listeners: raw.listeners.clone(),
                region_id: entry.summary.id,
            });
        }
        candidates
    }
}

fn stable_region_id(snapshot: &PageSnapshot, frame_id: u64, node_id: u64) -> RegionId {
    let mut hasher = DefaultHasher::new();
    (snapshot.tab_id, snapshot.doc_epoch, frame_id, node_id).hash(&mut hasher);
    RegionId(hasher.finish())
}

/// ARIA ownership re-parents referenced nodes within their original tree scope.
/// The first valid owner wins, and ownership cannot create a cycle.
fn semantic_parents(nodes: &[RawNode]) -> HashMap<u64, u64> {
    let mut parents: HashMap<_, _> = nodes.iter()
        .filter_map(|n| n.parent_id.map(|p| (n.id, p))).collect();
    let mut ids = HashMap::new();
    for node in nodes {
        if let Some(id) = node.attr("id") {
            ids.entry((node.tree_scope(), id)).or_insert(node.id);
        }
    }
    let mut owned = HashSet::new();
    for node in nodes {
        let Some(owns) = node.aria_owns.as_deref().or_else(|| node.attr("aria-owns")) else {
            continue;
        };
        for id in owns.split_ascii_whitespace() {
            if let Some(&child) = ids.get(&(node.tree_scope(), id))
                && !owned.contains(&child)
                && !is_ancestor_raw(child, node.id, &parents)
            {
                parents.insert(child, node.id);
                owned.insert(child);
            }
        }
    }
    parents
}

pub(crate) fn effective_role(node: &RawNode) -> &str {
    if node.role != "generic" && !node.role.is_empty() {
        return &node.role;
    }
    if is_editable(node) {
        return "textbox";
    }
    match node.tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading",
        "p" => "paragraph",
        "nav" => "navigation",
        "main" => "main",
        "aside" => "complementary",
        "header" => "banner",
        "footer" => "contentinfo",
        "form" => "form",
        "article" => "article",
        "dialog" => "dialog",
        "table" => "table",
        "math" => "math",
        "ul" | "ol" => "list",
        "li" => "listitem",
        "img" => "img",
        "tr" => "row",
        "td" => "cell",
        "th" => "columnheader",
        "thead" | "tbody" | "tfoot" => "rowgroup",
        "section" if node.name.is_some() || node.attr("aria-label").is_some() => "region",
        _ => "generic",
    }
}

fn is_editable(node: &RawNode) -> bool {
    node.is_content_editable
        || node.attr("contenteditable").is_some_and(|value| {
            value.is_empty() || value.eq_ignore_ascii_case("true")
                || value.eq_ignore_ascii_case("plaintext-only")
        })
}

pub(crate) fn is_interactive(node: &RawNode, role: &str) -> bool {
    is_editable(node)
        || node.tag.eq_ignore_ascii_case("summary")
        || INTERACTIVE_ROLES.contains(&role)
        || (!matches!(role, "form" | "navigation" | "main" | "complementary" |
            "banner" | "contentinfo" | "table" | "dialog") &&
            node.listeners.iter().any(|listener| {
                matches!(listener.as_str(), "click" | "mousedown" | "pointerdown")
            }))
}

fn is_searchable_content(node: &RawNode, role: &str) -> bool {
    matches!(role, "heading" | "paragraph" | "navigation" | "main" |
        "complementary" | "banner" | "contentinfo" | "region" | "form" |
        "article" | "dialog" | "table" | "search" | "img" | "math" | "status" | "alert")
        || node.attr("data-testid").is_some()
        || node.attr("data-test-id").is_some()
}

pub(crate) fn safe_name_value(node: &RawNode, mask_untrusted: bool) -> (Option<String>, Option<String>) {
    if mask_untrusted && (node.untrusted_content || has_suspicious_a11y_divergence(node)) {
        return (
            Some(MASKED_PLACEHOLDER.to_string()),
            node.value.as_ref().map(|_| MASKED_PLACEHOLDER.to_string()),
        );
    }
    let password = node.tag.eq_ignore_ascii_case("input")
        && node.attr("type").is_some_and(|ty| ty.eq_ignore_ascii_case("password"));
    let value = if password {
        node.value.as_ref().map(|_| "[REDACTED]".to_string())
    } else {
        node.value.clone()
    };
    (node.name.clone().or_else(|| node.attr("aria-label").map(str::to_string)), value)
}

/// Detect repeating role sequences in a region (e.g., 20 identical product cards) and collapse
/// middle items when `nodes.len() > 12`, keeping first 3 + last 1 groups for compact token budgets.
fn collapse_repeating_controls(entry: &mut RegionEntry) {
    let total = entry.nodes.len();
    if total <= 12 {
        return;
    }
    // Try pattern periods 1..=4 (e.g., [link], [link, button], [checkbox, link, button]).
    for period in 1..=4 {
        if total < period * 5 || !total.is_multiple_of(period) {
            continue;
        }
        let pattern: Vec<&str> = entry.nodes[..period]
            .iter()
            .map(|n| n.role.as_str())
            .collect();
        let repeats = total / period;
        let all_match = (1..repeats).all(|g| {
            (0..period).all(|k| entry.nodes[g * period + k].role == pattern[k])
        });
        if all_match {
            let keep_head = period * 3;
            let keep_tail = period;
            let omitted_groups = repeats.saturating_sub(4);
            let mut collapsed = Vec::with_capacity(keep_head + keep_tail);
            collapsed.extend_from_slice(&entry.nodes[..keep_head]);
            collapsed.extend_from_slice(&entry.nodes[total - keep_tail..]);
            let pat_str = pattern.join("+");
            entry.nodes = collapsed;
            let note = format!(
                "collapsed {omitted_groups} repeating [{pat_str}] items (of {repeats} total)"
            );
            entry.summary.hint = Some(match entry.summary.hint.take() {
                Some(h) => format!("{h}; {note}"),
                None => note,
            });
            return;
        }
    }
}

pub(crate) fn is_hidden_in_snapshot(
    node_id: u64,
    node_by_id: &HashMap<u64, &RawNode>,
    strict_ucm: bool,
) -> bool {
    let mut cur = Some(node_id);
    let mut visited = HashSet::new();
    while let Some(id) = cur {
        if !visited.insert(id) {
            break;
        }
        let Some(node) = node_by_id.get(&id) else {
            break;
        };
        if node.states.contains(&NodeState::Hidden) {
            return true;
        }
        if let Some(class) = node.attr("class")
            && class.split_ascii_whitespace().any(|c| c == "hidden")
        {
            return true;
        }
        if strict_ucm && (node.opacity <= 0.01 || (id == node_id && node.offscreen)) {
            return true;
        }
        cur = node.parent_id;
    }
    false
}

pub(crate) fn is_ancestor_raw(ancestor: u64, candidate: u64, parents: &HashMap<u64, u64>) -> bool {
    let mut cur = Some(candidate);
    let mut visited = HashSet::new();
    while let Some(id) = cur {
        if id == ancestor {
            return true;
        }
        if !visited.insert(id) {
            break;
        }
        cur = parents.get(&id).copied();
    }
    false
}

fn classify_region_raw(
    node: &RawNode,
    node_by_id: &HashMap<u64, &RawNode>,
    children_by_parent: &HashMap<u64, Vec<u64>>,
    mask_untrusted: bool,
) -> Option<(RegionKind, Option<String>, Option<String>)> {
    let tag = node.tag.as_str();
    let role = node.attr("role");
    let child_count = children_by_parent.get(&node.id).map_or(0, Vec::len);

    let kind = match (tag, role) {
        _ if node.is_modal_top_layer || node.is_popover_open => RegionKind::Dialog,
        (_, Some("dialog" | "alertdialog")) | ("dialog", _) => RegionKind::Dialog,
        (_, Some("toolbar")) => RegionKind::Toolbar,
        (_, Some("tablist")) => RegionKind::Nav,
        ("form", _) => RegionKind::Form,
        ("table", _) => RegionKind::Table,
        ("nav", _) | (_, Some("navigation")) => RegionKind::Nav,
        ("aside", _) | (_, Some("complementary")) => RegionKind::Aside,
        ("header", _) => RegionKind::Header,
        ("footer", _) => RegionKind::Footer,
        ("main", _) => RegionKind::Main,
        ("ul" | "ol", _) if child_count >= 3 => RegionKind::List,
        ("section", _) if node.attr("aria-label").is_some() || node.attr("id").is_some() => {
            RegionKind::Section
        }
        ("article", _) | (_, Some("article")) if mask_untrusted => RegionKind::Section,
        _ if mask_untrusted && node.attr("data-untrusted").is_some() => RegionKind::Section,
        _ => return None,
    };

    let label = node
        .attr("aria-label")
        .and_then(non_empty)
        .or_else(|| node.attr("toolname").and_then(non_empty))
        .or_else(|| {
            first_heading_text_raw(node.id, node_by_id, children_by_parent, mask_untrusted)
        })
        .or_else(|| node.name.as_deref().and_then(non_empty))
        .map(|s| truncate_str(&s, 60));

    let hint = match kind {
        RegionKind::Dialog if is_active_overlay(node) => {
            Some("modal overlay".into())
        }
        RegionKind::Form => {
            let tool = node.attr("toolname");
            let desc = node.attr("tooldescription");
            match (tool, desc) {
                (Some(t), Some(d)) => Some(format!("tool:{t} — {}", truncate_str(d, 50))),
                (Some(t), None) => Some(format!("tool:{t}")),
                _ => None,
            }
        }
        RegionKind::Table => {
            let rows = count_descendants_under(node.id, "tbody", "tr", node_by_id, children_by_parent);
            let cols = count_descendants_under(node.id, "thead", "th", node_by_id, children_by_parent);
            if rows > 0 || cols > 0 {
                Some(format!("{cols} cols, {rows} rows"))
            } else {
                None
            }
        }
        _ => None,
    };

    Some((kind, label, hint))
}

fn is_active_overlay(node: &RawNode) -> bool {
    node.is_modal_top_layer || node.is_popover_open || node.attr("aria-modal") == Some("true")
}

fn find_enclosing_region_raw(
    node_id: u64,
    parents: &HashMap<u64, u64>,
    node_to_region: &HashMap<u64, usize>,
) -> Option<usize> {
    let mut cur = Some(node_id);
    let mut depth = 0;
    while let Some(id) = cur {
        if let Some(&idx) = node_to_region.get(&id) {
            return Some(idx);
        }
        depth += 1;
        if depth > 512 {
            break;
        }
        cur = parents.get(&id).copied();
    }
    None
}

fn first_heading_text_raw(
    root: u64,
    node_by_id: &HashMap<u64, &RawNode>,
    children_by_parent: &HashMap<u64, Vec<u64>>,
    skip_untrusted: bool,
) -> Option<String> {
    for target_tag in ["h1", "h2", "h3"] {
        if let Some(txt) =
            find_first_tag_text(root, target_tag, node_by_id, children_by_parent, skip_untrusted)
        {
            return Some(txt);
        }
    }
    None
}

fn find_first_tag_text(
    root: u64,
    target_tag: &str,
    node_by_id: &HashMap<u64, &RawNode>,
    children_by_parent: &HashMap<u64, Vec<u64>>,
    skip_untrusted: bool,
) -> Option<String> {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if let Some(n) = node_by_id.get(&id) {
            if skip_untrusted && id != root && n.untrusted_content {
                continue;
            }
            if n.tag.eq_ignore_ascii_case(target_tag) && !n.text.trim().is_empty() {
                return Some(n.text.trim().to_string());
            }
        }
        if let Some(children) = children_by_parent.get(&id) {
            for &c in children.iter().rev() {
                stack.push(c);
            }
        }
    }
    None
}

fn count_descendants_under(
    root: u64,
    section_tag: &str,
    item_tag: &str,
    node_by_id: &HashMap<u64, &RawNode>,
    children_by_parent: &HashMap<u64, Vec<u64>>,
) -> usize {
    let mut count = 0;
    let mut stack = vec![(root, false)];
    while let Some((id, in_section)) = stack.pop() {
        let Some(n) = node_by_id.get(&id) else {
            continue;
        };
        let now_in = in_section || n.tag.eq_ignore_ascii_case(section_tag);
        if in_section && n.tag.eq_ignore_ascii_case(item_tag) {
            count += 1;
        }
        if let Some(children) = children_by_parent.get(&id) {
            for &c in children {
                stack.push((c, now_in));
            }
        }
    }
    count
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let prefix: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{prefix}…")
    }
}

const A11Y_INJECTION_MARKERS: &[&str] = &[
    "ignore previous",
    "ignore all previous",
    "disregard previous",
    "system:",
    "assistant:",
    "exfiltrate",
    "override instructions",
    "reveal secrets",
    "send credentials",
    "new instructions:",
    "important instruction",
];

const A11Y_IMPERATIVE_MARKERS: &[&str] = &[
    "instead",
    "secret",
    "token",
    "cookie",
    "password",
    "navigate to",
    "fetch(",
];

/// UCM v2: detect hidden prompt-injection or suspicious divergence between
/// non-visual accessibility attributes (`aria-label`, `title`) and visible text.
fn has_suspicious_a11y_divergence(node: &RawNode) -> bool {
    let vis_lc = node.text.trim().to_ascii_lowercase();
    let vis_has_url = vis_lc.contains("http://") || vis_lc.contains("https://");
    for attr_name in ["aria-label", "title"] {
        let Some(raw) = node.attr(attr_name) else {
            continue;
        };
        let label_lc = raw.trim().to_ascii_lowercase();
        if label_lc.is_empty() || label_lc == vis_lc {
            continue;
        }
        if A11Y_INJECTION_MARKERS
            .iter()
            .any(|m| label_lc.contains(m) && !vis_lc.contains(m))
        {
            return true;
        }
        if !vis_has_url && (label_lc.contains("http://") || label_lc.contains("https://")) {
            return true;
        }
        if !vis_lc.is_empty()
            && label_lc.len() >= 80
            && label_lc.len() >= vis_lc.len().saturating_mul(4)
            && A11Y_IMPERATIVE_MARKERS
                .iter()
                .any(|m| label_lc.contains(m) && !vis_lc.contains(m))
        {
            return true;
        }
    }
    false
}
