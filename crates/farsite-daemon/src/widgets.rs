//! Unified engine-agnostic composite widget primitives (`fill`, `pick`, `set-date`, `collect`,
//! `--clear-overlays`) operating strictly through the [`EngineTab`] seam across Chrome,
//! Firefox, and WebKit.

use crate::engine_tab::EngineTab;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, FindQuery, NodeState, PageSnapshot, RawNode,
    RegionId, RegionKind, SemanticDiff, SnapshotRef,
};
use farsite_semantic::{SemanticGraph, SemanticOptions, compute_diff_from_snapshot, find_targets};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::time::{Instant, interval, timeout};

/// Automatically dismiss blocking modal overlays (`role="dialog"` / `aria-modal="true"`).
/// Returns the number of overlays dismissed.
pub async fn clear_blocking_overlays(
    tab: &mut EngineTab<'_>,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
) -> usize {
    let mut dismissed = 0;
    for _ in 0..4 {
        let Some(btn_ref) = find_overlay_dismiss_ref(tab.graph()) else {
            break;
        };
        if tab
            .act(btn_ref, &plain_click(), settle_timeout, sem_opts)
            .await
            .is_err()
        {
            break;
        }
        dismissed += 1;
    }
    dismissed
}

/// Fill multiple fields inside a form region in one call across any engine adapter.
pub async fn execute_fill(
    tab: &mut EngineTab<'_>,
    form_region: RegionId,
    fields: &[(String, String)],
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
) -> Result<SemanticDiff, ActionDiagnostic> {
    if fields.is_empty() {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: "no fields provided".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        });
    }
    let before_graph = tab.graph().clone();
    let prev_url = tab.url();

    for (key, value) in fields {
        let snap = tab.snapshot();
        let (target_ref, op) = resolve_form_field_op(&snap, tab.graph(), form_region, key, value)
            .ok_or_else(|| ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("field '{key}' not found in form region {form_region}"),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        })?;
        if let Some(action) = op {
            let _ = tab
                .act(target_ref, &action, settle_timeout, sem_opts)
                .await?;
        }
    }

    let after_snap = tab.snapshot();
    Ok(compute_diff_from_snapshot(
        &after_snap,
        &before_graph,
        tab.graph(),
        &prev_url,
    ))
}

fn resolve_form_field_op(
    snap: &PageSnapshot,
    graph: &SemanticGraph,
    form_region: RegionId,
    key: &str,
    value: &str,
) -> Option<(SnapshotRef, Option<ActionOp>)> {
    let needle = key.trim().to_ascii_lowercase();
    let by_id: HashMap<u64, &farsite_proto::RawNode> =
        snap.nodes.iter().map(|n| (n.id, n)).collect();

    let mut matched_ref: Option<SnapshotRef> = None;
    if let Some(entry) = graph.region_entry(form_region) {
        for node in &entry.nodes {
            let raw = by_id.get(&node.r#ref.node_id);
            let attr_match = raw.is_some_and(|r| {
                r.attr("name")
                    .is_some_and(|v| v.eq_ignore_ascii_case(&needle))
                    || r.attr("id")
                        .is_some_and(|v| v.eq_ignore_ascii_case(&needle))
            });
            let name_match = node
                .name
                .as_deref()
                .is_some_and(|v| v.to_ascii_lowercase().contains(&needle));
            if attr_match || name_match {
                matched_ref = Some(node.r#ref);
                break;
            }
        }
    }
    if matched_ref.is_none() {
        let hits = find_targets(
            snap,
            graph,
            &FindQuery {
                query: key.to_string(),
                region: Some(form_region),
                limit: 1,
                ..FindQuery::default()
            },
        );
        matched_ref = hits.first().map(|h| h.r#ref);
    }

    let tref = matched_ref?;
    let raw = by_id.get(&tref.node_id);
    let tag = raw.map(|r| r.tag.as_str()).unwrap_or("");
    let role = raw.map(|r| r.role.as_str()).unwrap_or("");
    let input_type = raw
        .and_then(|r| r.attr("type"))
        .unwrap_or("")
        .to_ascii_lowercase();

    let op = if tag == "select" || role == "combobox" {
        Some(ActionOp::Select {
            value: value.to_string(),
        })
    } else if tag == "input" && input_type == "checkbox" {
        let want_checked = matches!(
            value.to_ascii_lowercase().as_str(),
            "true" | "1" | "yes" | "on"
        );
        let is_checked = raw
            .is_some_and(|r| r.states.contains(&NodeState::Checked) || r.attr("checked").is_some());
        if want_checked != is_checked {
            Some(plain_click())
        } else {
            None
        }
    } else {
        Some(ActionOp::Type {
            text: value.to_string(),
            clear: true,
        })
    };
    Some((tref, op))
}

/// Type into an async combobox/typeahead, wait for options, and click the matching option.
pub async fn execute_pick(
    tab: &mut EngineTab<'_>,
    target: SnapshotRef,
    value: &str,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
) -> Result<SemanticDiff, ActionDiagnostic> {
    let before_graph = tab.graph().clone();
    let prev_url = tab.url();
    let before = tab.snapshot();
    let open_before: HashSet<u64> = before
        .nodes
        .iter()
        .filter(|n| is_option_popup(n) && !n.is_visually_hidden())
        .map(|n| n.id)
        .collect();
    let _ = tab
        .act(
            target,
            &ActionOp::Type {
                text: value.to_string(),
                clear: true,
            },
            settle_timeout,
            sem_opts,
        )
        .await?;

    let opt_ref = wait_for_widget_ref(tab, sem_opts, |snap| {
        (snap.tab_id == before.tab_id && snap.doc_epoch == before.doc_epoch)
            .then(|| find_option_in_popup(snap, target.node_id, value, Some(&open_before)))
            .flatten()
    })
    .await?
    .ok_or_else(|| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("no combobox option matching '{value}' appeared after typing"),
        target: Some(target),
        blocking_ref: None,
        suggested_ref: None,
    })?;

    let _ = tab
        .act(opt_ref, &plain_click(), settle_timeout, sem_opts)
        .await?;
    let after_snap = tab.snapshot();
    Ok(compute_diff_from_snapshot(
        &after_snap,
        &before_graph,
        tab.graph(),
        &prev_url,
    ))
}

/// Set a native `<input type="date">` or click a matching `[data-date="YYYY-MM-DD"]` calendar cell.
pub async fn execute_set_date(
    tab: &mut EngineTab<'_>,
    target: SnapshotRef,
    iso_date: &str,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
) -> Result<SemanticDiff, ActionDiagnostic> {
    let snap = tab.snapshot();
    let input = snap.nodes.iter().find(|n| n.id == target.node_id);
    if !target.matches_snapshot(&snap) || input.is_none() {
        return Err(widget_error(
            DiagnosticCode::StaleRef,
            target,
            "date input is no longer current",
        ));
    }
    if input.is_some_and(|n| n.tag == "input" && n.attr("type") == Some("date")) {
        return Ok(tab
            .act(
                target,
                &ActionOp::Type {
                    text: iso_date.to_string(),
                    clear: true,
                },
                settle_timeout,
                sem_opts,
            )
            .await?
            .diff);
    }

    let before_graph = tab.graph().clone();
    let prev_url = tab.url();
    let open_before: HashSet<u64> = snap
        .nodes
        .iter()
        .filter(|n| is_calendar_popup(n) && !n.is_visually_hidden())
        .map(|n| n.id)
        .collect();
    let cell = match find_date_target(&snap, target, iso_date) {
        Ok(DateTarget::CalendarCell(cell)) => Some(cell),
        _ => {
            tab.act(target, &plain_click(), settle_timeout, sem_opts)
                .await?;
            wait_for_widget_ref(tab, sem_opts, |after| {
                (after.tab_id == snap.tab_id && after.doc_epoch == snap.doc_epoch)
                    .then(|| {
                        find_calendar_cell(after, target.node_id, iso_date, Some(&open_before))
                    })
                    .flatten()
            })
            .await?
        }
    };
    let cell = cell.ok_or_else(|| {
        widget_error(
            DiagnosticCode::Detached,
            target,
            format!("no active datepicker cell with data-date='{iso_date}'"),
        )
    })?;
    tab.act(cell, &plain_click(), settle_timeout, sem_opts)
        .await?;
    Ok(compute_diff_from_snapshot(
        &tab.snapshot(),
        &before_graph,
        tab.graph(),
        &prev_url,
    ))
}

fn plain_click() -> ActionOp {
    ActionOp::Click {
        modifiers: Vec::new(),
        force: false,
        trial: false,
        button: None,
        click_count: None,
    }
}

fn widget_error(
    code: DiagnosticCode,
    target: SnapshotRef,
    message: impl Into<String>,
) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: Some(target),
        blocking_ref: None,
        suggested_ref: None,
    }
}

async fn wait_for_widget_ref(
    tab: &mut EngineTab<'_>,
    sem_opts: SemanticOptions,
    lookup: impl Fn(&PageSnapshot) -> Option<SnapshotRef>,
) -> Result<Option<SnapshotRef>, ActionDiagnostic> {
    let initial = tab.snapshot();
    let mut ticks = interval(Duration::from_millis(50));
    let deadline = Instant::now() + Duration::from_millis(2000);
    if let Some(found) = lookup(&initial) {
        return Ok(Some(found));
    }
    loop {
        ticks.tick().await;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(None);
        }
        match timeout(remaining, tab.refresh_snapshot_checked(sem_opts)).await {
            Ok(result) => result?,
            Err(_) => return Ok(None),
        }
        let snap = tab.snapshot();
        if snap.tab_id != initial.tab_id || snap.doc_epoch != initial.doc_epoch {
            return Ok(None);
        }
        if let Some(found) = lookup(&snap) {
            return Ok(Some(found));
        }
    }
}

/// Collect items from a paginated or load-more list region up to `limit`.
/// Returns `(items, pages_traversed)`.
pub async fn execute_collect(
    tab: &mut EngineTab<'_>,
    list_region: RegionId,
    limit: Option<usize>,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
) -> Result<(Vec<String>, usize), ActionDiagnostic> {
    let max_items = limit.unwrap_or(50);
    if max_items == 0 {
        return Ok((Vec::new(), 0));
    }
    let root = tab
        .graph()
        .region_entry(list_region)
        .ok_or_else(|| missing_region(list_region))?
        .raw_node_id;
    tab.refresh_snapshot_checked(sem_opts).await?;
    let initial = tab.snapshot();
    let root_ref = initial.node_ref(root);
    let (frame, local_id) = farsite_runtime::split_frame_node_id(root);
    let mut seen = HashSet::new();
    let mut collected = Vec::new();
    let mut page_index = 0usize;
    let mut pages = 0usize;

    for page in 0..20 {
        pages = page + 1;
        // Begin at the top even when the caller has already scrolled this list.
        scroll_list(tab, frame, local_id, true, settle_timeout).await?;
        tab.refresh_snapshot_checked(sem_opts).await?;
        let mut page_added = false;
        for _ in 0..500 {
            let snap = tab.snapshot();
            if snap.tab_id != initial.tab_id
                || snap.doc_epoch != initial.doc_epoch
                || !snap.nodes.iter().any(|n| n.id == root)
            {
                return Err(widget_error(
                    DiagnosticCode::Detached,
                    root_ref,
                    "list container disappeared",
                ));
            }
            for (identity, item) in collect_rows(&snap, root) {
                // Stable record keys can overlap pages; position-based identities restart on Next.
                let identity_page = if identity.starts_with("key:") {
                    0
                } else {
                    page_index
                };
                if seen.insert((identity_page, identity)) {
                    page_added = true;
                    collected.push(item);
                    if collected.len() >= max_items {
                        return Ok((collected, pages));
                    }
                }
            }
            if !scroll_list(tab, frame, local_id, false, settle_timeout).await? {
                break;
            }
            tab.refresh_snapshot_checked(sem_opts).await?;
        }
        if !page_added {
            break;
        }
        let snap = tab.snapshot();
        let Some(next_ref) = find_pagination_trigger_ref(&snap, root) else {
            break;
        };
        let load_more = snap
            .nodes
            .iter()
            .find(|n| n.id == next_ref.node_id)
            .is_some_and(|n| pagination_label(n) == "load more");
        tab.act(next_ref, &plain_click(), settle_timeout, sem_opts)
            .await?;
        if !load_more {
            page_index += 1;
        }
    }
    Ok((collected, pages))
}

// Scroll only a container around the list or a scrollable descendant containing its rows.
// Waiting for rendering allows virtual lists to replace their visible row window.
async fn scroll_list(
    tab: &mut EngineTab<'_>,
    frame: u64,
    local_id: u64,
    reset: bool,
    settle_timeout: Duration,
) -> Result<bool, ActionDiagnostic> {
    let js = format!(
        r#"(async () => {{
        const root = globalThis.__farsiteNodeById({local_id});
        if (!root || !root.isConnected) return false;
        const scrollable = el => el.clientHeight > 0 && el.scrollHeight > el.clientHeight + 1
            && /auto|scroll|overlay/.test(getComputedStyle(el).overflowY);
        const rows = 'li,tr,[role="row"],[role="listitem"],[data-index],[data-row-index],[row-index],[aria-rowindex],[style*="position: absolute"],[style*="position:absolute"]';
        let scroller = root;
        while (scroller && scroller !== document.body && scroller !== document.documentElement && !scrollable(scroller)) {{
            scroller = scroller.parentElement;
        }}
        if (!scroller || scroller === document.body || scroller === document.documentElement) {{
            scroller = Array.from(root.querySelectorAll('*')).find(el => scrollable(el) && el.querySelector(rows));
        }}
        if (!scroller) return false;
        const before = scroller.scrollTop;
        await new Promise(resolve => {{
            // Headless/background tabs can coalesce scroll events across multiple frames.
            // Wait for this step's scroll event before reading the next row window.
            const done = () => {{
                clearTimeout(timer);
                scroller.removeEventListener('scroll', done);
                resolve();
            }};
            const timer = setTimeout(() => {{
                // A throttled renderer may not deliver a native event promptly.
                scroller.dispatchEvent(new Event('scroll'));
                done();
            }}, 1000);
            scroller.addEventListener('scroll', done, {{once: true}});
            scroller.scrollTop = {reset} ? 0 : before + Math.max(1, Math.floor(scroller.clientHeight * 0.8));
            if (scroller.scrollTop === before) done();
        }});
        if (scroller.scrollTop === before) return false;
        await new Promise(resolve => {{
            const timer = setTimeout(resolve, 100);
            requestAnimationFrame(() => requestAnimationFrame(() => {{ clearTimeout(timer); resolve(); }}));
        }});
        return true;
    }})()"#
    );
    let raw = tab.eval_js(&js, Some(frame), settle_timeout).await?;
    Ok(raw.trim() == "true")
}

/// Engine-agnostic dialog dismiss button lookup for `--clear-overlays`.
pub fn find_overlay_dismiss_ref(graph: &SemanticGraph) -> Option<SnapshotRef> {
    for region in graph.regions() {
        if region.summary.kind != RegionKind::Dialog {
            continue;
        }
        for node in &region.nodes {
            if node.role != "button" {
                continue;
            }
            if let Some(name) = &node.name {
                let low = name.to_ascii_lowercase();
                if low.contains("accept")
                    || low.contains("close")
                    || low.contains("dismiss")
                    || low.contains("reject")
                    || low.contains("ok")
                {
                    return Some(node.r#ref);
                }
            }
        }
    }
    None
}

/// Look up a matching option only inside the popup controlled by the target combobox.
pub fn find_option_ref(
    snapshot: &PageSnapshot,
    target_id: u64,
    value: &str,
) -> Option<SnapshotRef> {
    find_option_in_popup(snapshot, target_id, value, None)
}

fn is_option_popup(node: &RawNode) -> bool {
    matches!(node.role.as_str(), "listbox" | "menu")
}

fn find_option_in_popup(
    snapshot: &PageSnapshot,
    target_id: u64,
    value: &str,
    previously_open: Option<&HashSet<u64>>,
) -> Option<SnapshotRef> {
    let target = snapshot.nodes.iter().find(|n| n.id == target_id)?;
    let index = NodeIndex::new(snapshot);
    let scopes = index.popup_scopes(target, is_option_popup, |n| {
        previously_open.is_none_or(|open| !open.contains(&n.id))
    });
    let needle = value.trim().to_ascii_lowercase();
    snapshot
        .nodes
        .iter()
        .filter(|n| {
            n.frame_id == target.frame_id
                && scopes.iter().any(|scope| index.contains(*scope, n.id))
                && index.visible(n)
                && !n.states.contains(&NodeState::Disabled)
                && matches!(
                    n.role.as_str(),
                    "option" | "menuitem" | "menuitemradio" | "menuitemcheckbox"
                )
        })
        .filter_map(|n| {
            let name = n
                .name
                .as_deref()
                .unwrap_or(&n.text)
                .trim()
                .to_ascii_lowercase();
            let text = n.text.trim().to_ascii_lowercase();
            let exact = name == needle || text == needle;
            (exact || name.contains(&needle) || text.contains(&needle)).then_some((!exact, n.id))
        })
        .min_by_key(|(partial, _)| *partial)
        .map(|(_, id)| snapshot.node_ref(id))
}

/// Classification of a `set-date` target inside a [`PageSnapshot`].
pub enum DateTarget {
    NativeDateInput,
    CalendarCell(SnapshotRef),
}

pub fn find_date_target(
    snapshot: &PageSnapshot,
    target: SnapshotRef,
    iso_date: &str,
) -> Result<DateTarget, ActionDiagnostic> {
    let node = snapshot
        .nodes
        .iter()
        .find(|n| n.id == target.node_id)
        .filter(|_| target.matches_snapshot(snapshot))
        .ok_or_else(|| {
            widget_error(
                DiagnosticCode::StaleRef,
                target,
                "date input is no longer current",
            )
        })?;
    if node.tag == "input" && node.attr("type") == Some("date") {
        return Ok(DateTarget::NativeDateInput);
    }
    find_calendar_cell(snapshot, target.node_id, iso_date, None)
        .map(DateTarget::CalendarCell)
        .ok_or_else(|| {
            widget_error(
                DiagnosticCode::Detached,
                target,
                format!("no active datepicker cell with data-date='{iso_date}'"),
            )
        })
}

fn is_calendar_popup(node: &RawNode) -> bool {
    node.role == "dialog" || node.is_modal_top_layer || node.is_popover_open || node.role == "grid"
}

fn find_calendar_cell(
    snapshot: &PageSnapshot,
    target_id: u64,
    iso_date: &str,
    previously_open: Option<&HashSet<u64>>,
) -> Option<SnapshotRef> {
    let target = snapshot.nodes.iter().find(|n| n.id == target_id)?;
    let index = NodeIndex::new(snapshot);
    let scopes = index.popup_scopes(target, is_calendar_popup, |n| {
        previously_open.is_some_and(|open| !open.contains(&n.id))
    });
    let mut cells = snapshot.nodes.iter().filter(|n| {
        n.frame_id == target.frame_id
            && scopes.iter().any(|scope| index.contains(*scope, n.id))
            && n.attr("data-date") == Some(iso_date)
            && index.visible(n)
            && !n.states.contains(&NodeState::Disabled)
    });
    let cell = cells.next()?;
    cells.next().is_none().then(|| snapshot.node_ref(cell.id))
}

// Index ancestry once per lookup, so scope checks do not scan the snapshot for each parent.
struct NodeIndex<'a> {
    snapshot: &'a PageSnapshot,
    by_id: HashMap<u64, &'a RawNode>,
}

impl<'a> NodeIndex<'a> {
    fn new(snapshot: &'a PageSnapshot) -> Self {
        Self {
            snapshot,
            by_id: snapshot.nodes.iter().map(|n| (n.id, n)).collect(),
        }
    }

    fn ancestors(&self, id: u64) -> impl Iterator<Item = &'a RawNode> + '_ {
        std::iter::successors(self.by_id.get(&id).copied(), |n| {
            n.parent_id
                .and_then(|parent| self.by_id.get(&parent).copied())
        })
    }

    fn contains(&self, root: u64, id: u64) -> bool {
        self.ancestors(id).any(|n| n.id == root)
    }

    fn visible(&self, node: &RawNode) -> bool {
        !self.ancestors(node.id).any(RawNode::is_visually_hidden)
    }

    fn popup_scopes(
        &self,
        target: &RawNode,
        is_popup: impl Fn(&RawNode) -> bool,
        fallback: impl Fn(&RawNode) -> bool,
    ) -> Vec<u64> {
        // The ARIA owner can be a wrapper around the focused input.
        let owners = self
            .ancestors(target.id)
            .take_while(|n| !matches!(n.tag.as_str(), "body" | "html"));
        for owner in owners {
            let ids: Vec<_> = [
                owner
                    .aria_controls
                    .as_deref()
                    .or_else(|| owner.attr("aria-controls")),
                owner
                    .aria_owns
                    .as_deref()
                    .or_else(|| owner.attr("aria-owns")),
                owner.attr("popovertarget"),
            ]
            .into_iter()
            .flatten()
            .flat_map(str::split_whitespace)
            .collect();
            if !ids.is_empty() {
                return self
                    .snapshot
                    .nodes
                    .iter()
                    .filter(|n| {
                        n.frame_id == target.frame_id
                            && n.attr("id").is_some_and(|id| ids.contains(&id))
                            && self.visible(n)
                    })
                    .map(|n| n.id)
                    .collect();
            }
        }
        let candidates: Vec<_> = self
            .snapshot
            .nodes
            .iter()
            .filter(|n| {
                n.frame_id == target.frame_id
                    && is_popup(n)
                    && self.visible(n)
                    && !self.contains(n.id, target.id)
            })
            .filter(|n| {
                !self
                    .ancestors(n.id)
                    .skip(1)
                    .any(|a| is_popup(a) && self.visible(a) && !self.contains(a.id, target.id))
            })
            .collect();
        if let Some(id) = target.attr("id") {
            let linked: Vec<_> = candidates
                .iter()
                .filter(|n| {
                    n.attr("aria-labelledby")
                        .is_some_and(|labels| labels.split_whitespace().any(|label| label == id))
                })
                .map(|n| n.id)
                .collect();
            if !linked.is_empty() {
                return linked;
            }
        }
        // Prefer a popup sharing a local widget wrapper, but never treat a page landmark
        // as proof that an unrelated open popup belongs to the input.
        for ancestor in self.ancestors(target.id).take_while(|n| {
            !matches!(
                n.tag.as_str(),
                "body" | "html" | "main" | "form" | "section"
            )
        }) {
            let mut local = candidates
                .iter()
                .filter(|n| self.contains(ancestor.id, n.id));
            if let Some(first) = local.next()
                && local.next().is_none()
                && (fallback(first) || target.states.contains(&NodeState::Expanded))
            {
                return vec![first.id];
            }
        }
        let mut open = candidates.into_iter().filter(|n| fallback(n));
        match (open.next(), open.next()) {
            (Some(first), None) => vec![first.id],
            _ => Vec::new(),
        }
    }
}

fn missing_region(region: RegionId) -> ActionDiagnostic {
    ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("region {region} not found"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

/// Engine-agnostic list item extraction inside a region for `collect`.
pub fn collect_list_items_from_snapshot(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    list_region: RegionId,
) -> Result<Vec<String>, ActionDiagnostic> {
    let root = graph
        .region_entry(list_region)
        .ok_or_else(|| missing_region(list_region))?
        .raw_node_id;
    Ok(collect_rows(snapshot, root)
        .into_iter()
        .map(|(_, text)| text)
        .collect())
}

fn collect_rows(snapshot: &PageSnapshot, root: u64) -> Vec<(String, String)> {
    let index = NodeIndex::new(snapshot);
    let mut children: HashMap<u64, Vec<&RawNode>> = HashMap::new();
    for n in &snapshot.nodes {
        if let Some(parent) = n.parent_id {
            children.entry(parent).or_default().push(n);
        }
    }
    let mut out = Vec::new();
    let mut ordinal = 0;
    let mut stack = children.get(&root).cloned().unwrap_or_default();
    stack.reverse();
    while let Some(n) = stack.pop() {
        let row_index = [
            "aria-rowindex",
            "aria-posinset",
            "data-index",
            "data-row-index",
            "row-index",
        ]
        .into_iter()
        .find_map(|key| n.attr(key));
        let positioned_row = n.attr("style").is_some_and(|style| {
            style
                .split(';')
                .any(|decl| decl.trim().starts_with("position:") && decl.contains("absolute"))
                && style.split(';').any(|decl| {
                    decl.trim().starts_with("top:") || decl.trim().starts_with("transform:")
                })
        });
        let is_item = matches!(n.tag.as_str(), "li" | "tr")
            || matches!(n.role.as_str(), "row" | "listitem")
            || n.attr("class")
                .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "card"))
            || row_index.is_some()
            || positioned_row;
        let in_header = index.ancestors(n.id).any(|a| a.tag == "thead")
            || children
                .get(&n.id)
                .is_some_and(|cs| cs.iter().any(|cell| cell.role == "columnheader"));
        if is_item && !in_header {
            ordinal += 1;
            let index_scope = index
                .ancestors(n.id)
                .skip(1)
                .find(|a| {
                    matches!(a.tag.as_str(), "ul" | "ol" | "table")
                        || matches!(a.role.as_str(), "list" | "grid" | "table")
                })
                .map_or(root, |a| a.id);
            let text = n.text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() && !n.states.contains(&NodeState::Hidden) {
                let identity = ["row-id", "data-row-id", "data-key", "data-id"]
                    .into_iter()
                    .find_map(|key| n.attr(key))
                    .map(|key| format!("key:{key}"))
                    .or_else(|| row_index.map(|i| format!("index:{index_scope}:{i}")))
                    .or_else(|| n.attr("id").map(|id| format!("id:{id}")))
                    .or_else(|| {
                        positioned_row.then(|| {
                            let style = n.attr("style").unwrap_or_default();
                            let position = style
                                .split(';')
                                .find(|decl| {
                                    decl.trim().starts_with("top:")
                                        || decl.trim().starts_with("transform:")
                                })
                                .unwrap_or(style);
                            format!("position:{index_scope}:{}", position.trim())
                        })
                    })
                    .unwrap_or_else(|| format!("ordinal:{ordinal}"));
                out.push((identity, text));
            }
        } else if let Some(cs) = children.get(&n.id) {
            stack.extend(cs.iter().rev().copied());
        }
    }
    out
}

fn pagination_label(n: &RawNode) -> String {
    n.name
        .as_deref()
        .unwrap_or(&n.text)
        .trim()
        .to_ascii_lowercase()
}

/// Find pagination controls inside the target or its nearest associated navigation.
pub fn find_pagination_trigger_ref(snapshot: &PageSnapshot, root: u64) -> Option<SnapshotRef> {
    let index = NodeIndex::new(snapshot);
    let root_node = index.by_id.get(&root)?;
    let candidates: Vec<_> = snapshot
        .nodes
        .iter()
        .filter(|n| {
            if n.frame_id != root_node.frame_id
                || !index.visible(n)
                || n.states.contains(&NodeState::Disabled)
                || !matches!(n.role.as_str(), "button" | "link")
            {
                return false;
            }
            let label = pagination_label(n);
            let carousel = index.ancestors(n.id).any(|a| {
                a.attr("aria-roledescription")
                    .is_some_and(|d| d.eq_ignore_ascii_case("carousel"))
                    || ["class", "id", "aria-label"].iter().any(|key| {
                        a.attr(key)
                            .is_some_and(|v| v.to_ascii_lowercase().contains("carousel"))
                    })
            });
            !carousel && (label == "next" || label == "load more" || label.starts_with("next "))
        })
        .collect();
    if let Some(n) = candidates.iter().find(|n| index.contains(root, n.id)) {
        return Some(snapshot.node_ref(n.id));
    }
    for parent in index
        .ancestors(root)
        .skip(1)
        .take_while(|n| !matches!(n.tag.as_str(), "html" | "body"))
    {
        let mut nearby = candidates.iter().filter(|n| {
            index.contains(parent.id, n.id)
                && index
                    .ancestors(n.id)
                    .any(|a| a.role == "navigation" || a.tag == "nav")
        });
        if let Some(n) = nearby.next() {
            return nearby.next().is_none().then(|| snapshot.node_ref(n.id));
        }
    }
    None
}
