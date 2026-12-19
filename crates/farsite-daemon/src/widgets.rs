//! Unified engine-agnostic composite widget primitives (`fill`, `pick`, `set-date`, `collect`,
//! `--clear-overlays`) operating strictly through the [`EngineTab`] seam across Native, Chrome,
//! Firefox, and WebKit.

use crate::engine_tab::EngineTab;
use farsite_paint::PaintBackend;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, FindQuery, NodeState, PageSnapshot, RegionId,
    RegionKind, SemanticDiff, SnapshotRef,
};
use farsite_semantic::{
    SemanticGraph, SemanticOptions, compute_diff_from_snapshot, find_targets,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// Automatically dismiss blocking modal overlays (`role="dialog"` / `aria-modal="true"`).
/// Returns the number of overlays dismissed.
pub async fn clear_blocking_overlays(
    tab: &mut EngineTab<'_>,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
    paint_backend: PaintBackend,
) -> usize {
    let mut dismissed = 0;
    for _ in 0..4 {
        let Some(btn_ref) = find_overlay_dismiss_ref(tab.graph()) else {
            break;
        };
        if tab
            .act(
                btn_ref,
                &ActionOp::Click,
                settle_timeout,
                sem_opts,
                paint_backend,
            )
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
    paint_backend: PaintBackend,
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
                .act(target_ref, &action, settle_timeout, sem_opts, paint_backend)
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
        let is_checked = raw.is_some_and(|r| {
            r.states.contains(&NodeState::Checked) || r.attr("checked").is_some()
        });
        if want_checked != is_checked {
            Some(ActionOp::Click)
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
    paint_backend: PaintBackend,
) -> Result<SemanticDiff, ActionDiagnostic> {
    let before_graph = tab.graph().clone();
    let prev_url = tab.url();
    let _ = tab
        .act(
            target,
            &ActionOp::Type {
                text: value.to_string(),
                clear: true,
            },
            settle_timeout,
            sem_opts,
            paint_backend,
        )
        .await?;

    let snap = tab.snapshot();
    let opt_ref = find_option_ref(&snap, value).ok_or_else(|| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("no combobox option matching '{value}' appeared after typing"),
        target: Some(target),
        blocking_ref: None,
        suggested_ref: None,
    })?;

    let _ = tab
        .act(
            opt_ref,
            &ActionOp::Click,
            settle_timeout,
            sem_opts,
            paint_backend,
        )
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
    paint_backend: PaintBackend,
) -> Result<SemanticDiff, ActionDiagnostic> {
    let snap = tab.snapshot();
    match find_date_target(&snap, target, iso_date)? {
        DateTarget::NativeDateInput => Ok(tab
            .act(
                target,
                &ActionOp::Type {
                    text: iso_date.to_string(),
                    clear: true,
                },
                settle_timeout,
                sem_opts,
                paint_backend,
            )
            .await?
            .diff),
        DateTarget::CalendarCell(cell_ref) => Ok(tab
            .act(
                cell_ref,
                &ActionOp::Click,
                settle_timeout,
                sem_opts,
                paint_backend,
            )
            .await?
            .diff),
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
    paint_backend: PaintBackend,
) -> Result<(Vec<String>, usize), ActionDiagnostic> {
    let max_items = limit.unwrap_or(50);
    let mut seen = HashSet::new();
    let mut collected = Vec::new();
    let mut pages = 0usize;

    for page in 0..20 {
        pages = page + 1;
        let snap = tab.snapshot();
        let batch = collect_list_items_from_snapshot(&snap, tab.graph(), list_region)?;
        let before_len = collected.len();
        for item in batch {
            if seen.insert(item.clone()) {
                collected.push(item);
                if collected.len() >= max_items {
                    return Ok((collected, pages));
                }
            }
        }
        if collected.len() == before_len && page > 0 {
            break;
        }
        let Some(next_ref) = find_pagination_trigger_ref(&snap) else {
            break;
        };
        if tab
            .act(
                next_ref,
                &ActionOp::Click,
                settle_timeout,
                sem_opts,
                paint_backend,
            )
            .await
            .is_err()
        {
            break;
        }
    }

    Ok((collected, pages))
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

/// Engine-agnostic `[role="option"]` lookup for `pick`.
pub fn find_option_ref(snapshot: &PageSnapshot, value: &str) -> Option<SnapshotRef> {
    let needle = value.to_ascii_lowercase();
    snapshot
        .nodes
        .iter()
        .find(|n| {
            !n.states.contains(&NodeState::Hidden)
                && (n.role == "option" || n.attr("role") == Some("option"))
                && (n.text.to_ascii_lowercase().contains(&needle)
                    || n.name
                        .as_deref()
                        .is_some_and(|nm| nm.to_ascii_lowercase().contains(&needle)))
        })
        .map(|n| SnapshotRef::new(snapshot.generation, n.id))
}

/// Classification of a `set-date` target inside a [`PageSnapshot`].
pub enum DateTarget {
    NativeDateInput,
    CalendarCell(SnapshotRef),
}

/// Engine-agnostic `set-date` target lookup.
pub fn find_date_target(
    snapshot: &PageSnapshot,
    target: SnapshotRef,
    iso_date: &str,
) -> Result<DateTarget, ActionDiagnostic> {
    let node = snapshot
        .nodes
        .iter()
        .find(|n| n.id == target.node_id)
        .ok_or_else(|| ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("ref {target} not found in snapshot"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        })?;
    if node.tag == "input" && node.attr("type") == Some("date") {
        return Ok(DateTarget::NativeDateInput);
    }
    let cell = snapshot
        .nodes
        .iter()
        .find(|n| n.attr("data-date") == Some(iso_date))
        .ok_or_else(|| ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("no calendar button with data-date='{iso_date}' found"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        })?;
    Ok(DateTarget::CalendarCell(SnapshotRef::new(
        snapshot.generation,
        cell.id,
    )))
}

/// Engine-agnostic list item extraction inside a region for `collect`.
pub fn collect_list_items_from_snapshot(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    list_region: RegionId,
) -> Result<Vec<String>, ActionDiagnostic> {
    let entry = graph.region_entry(list_region).ok_or_else(|| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("region {list_region} not found"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    let mut children: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut by_id = HashMap::new();
    for n in &snapshot.nodes {
        by_id.insert(n.id, n);
        if let Some(p) = n.parent_id {
            children.entry(p).or_default().push(n.id);
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![entry.raw_node_id];
    while let Some(id) = stack.pop() {
        if let Some(n) = by_id.get(&id) {
            let parent_is_thead = n
                .parent_id
                .and_then(|pid| by_id.get(&pid))
                .is_some_and(|p| p.tag == "thead");
            let is_item = n.tag == "li"
                || (n.tag == "tr" && !parent_is_thead)
                || n.attr("class")
                    .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "card"));
            if is_item && id != entry.raw_node_id {
                let text: String = n.text.split_whitespace().collect::<Vec<_>>().join(" ");
                if !text.is_empty() {
                    out.push(text);
                }
                continue;
            }
        }
        if let Some(cs) = children.get(&id) {
            for &c in cs.iter().rev() {
                stack.push(c);
            }
        }
    }
    Ok(out)
}

/// Engine-agnostic pagination trigger ("Next" / "Load More") lookup.
pub fn find_pagination_trigger_ref(snapshot: &PageSnapshot) -> Option<SnapshotRef> {
    snapshot
        .nodes
        .iter()
        .find(|n| {
            if n.states.contains(&NodeState::Disabled) || n.states.contains(&NodeState::Hidden) {
                return false;
            }
            if n.role != "button" && n.role != "link" {
                return false;
            }
            let low = n
                .name
                .as_deref()
                .unwrap_or(&n.text)
                .trim()
                .to_ascii_lowercase();
            low == "next" || low == "load more" || low.starts_with("next ")
        })
        .map(|n| SnapshotRef::new(snapshot.generation, n.id))
}
