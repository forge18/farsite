//! Deterministic wait-condition evaluation (`--ref`, `--url`, `--text`, `--fn`, `--network-idle`, `--request`, `--response`, `--any`).

use crate::engine_tab::EngineTab;
use crate::session_state::Session;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, IpcResponse, NodeState, PageSnapshot, RegionKind,
    RegionId, SnapshotRef, WaitElementState, WaitSpec,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde_json::json;
use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChangeStatus {
    WaitingForChange,
    Settling { changed_at: Instant, remaining_ms: u64 },
    Settled { changed_at: Instant },
}

pub struct RegionChangeTracker {
    region: Option<RegionId>,
    baseline_fp: u64,
    last_fp: u64,
    changed_at: Option<Instant>,
    stable_since: Option<Instant>,
    pub baseline_graph: SemanticGraph,
    pub baseline_url: String,
}

impl RegionChangeTracker {
    pub fn new(region: Option<RegionId>, snapshot: &PageSnapshot, graph: &SemanticGraph) -> Self {
        let baseline_fp = region_fingerprint(region, snapshot, graph);
        Self {
            region,
            baseline_fp,
            last_fp: baseline_fp,
            changed_at: None,
            stable_since: None,
            baseline_graph: graph.clone(),
            baseline_url: snapshot.url.clone(),
        }
    }

    pub fn observe(&mut self, now: Instant, snap: &PageSnapshot, graph: &SemanticGraph, settle_ms: u64) -> ChangeStatus {
        let fp = region_fingerprint(self.region, snap, graph);
        if fp == self.baseline_fp && self.changed_at.is_none() {
            return ChangeStatus::WaitingForChange;
        }
        if self.changed_at.is_none() {
            self.changed_at = Some(now);
            self.last_fp = fp;
            self.stable_since = Some(now);
        } else if fp != self.last_fp {
            self.last_fp = fp;
            self.stable_since = Some(now);
        }
        let changed_at = self.changed_at.expect("change timestamp set above");
        let stable_since = self.stable_since.expect("stable timestamp set above");
        let elapsed = now.saturating_duration_since(stable_since);
        let settle = Duration::from_millis(settle_ms);
        if elapsed >= settle {
            ChangeStatus::Settled { changed_at }
        } else {
            ChangeStatus::Settling {
                changed_at,
                remaining_ms: settle.saturating_sub(elapsed).as_millis() as u64,
            }
        }
    }
}

fn region_fingerprint(region: Option<RegionId>, snapshot: &PageSnapshot, graph: &SemanticGraph) -> u64 {
    let region_ids = region.and_then(|id| graph.region_entry(id)).map(|entry| {
        let mut ids = HashSet::from([entry.raw_node_id]);
        loop {
            let before = ids.len();
            for node in &snapshot.nodes {
                if node.parent_id.is_some_and(|parent| ids.contains(&parent)) { ids.insert(node.id); }
            }
            if before == ids.len() { break; }
        }
        ids
    });
    let mut nodes: Vec<_> = snapshot.nodes.iter().filter(|node| {
        match &region_ids {
            Some(ids) => ids.contains(&node.id),
            None => region.is_none() && !node.states.contains(&NodeState::Hidden),
        }
    }).collect();
    nodes.sort_by_key(|node| node.id);
    let content: Vec<_> = nodes.iter().map(|node| (
        node.id, &node.tag, &node.role, &node.name, &node.value, &node.text, &node.states,
    )).collect();
    let mut hasher = DefaultHasher::new();
    serde_json::to_vec(&content).unwrap_or_default().hash(&mut hasher);
    hasher.finish()
}

pub struct WaitProbe<'a> {
    pub snapshot: &'a PageSnapshot,
    pub graph: &'a SemanticGraph,
    pub fn_result_truthy: Option<bool>,
    pub in_flight_requests: usize,
    pub network_events: &'a [(String, u16)],
}

/// Outcome of evaluating a [`WaitSpec`] at a single point in time.
#[derive(Debug, Clone)]
pub struct WaitEval {
    pub satisfied: bool,
    pub matched_by: Vec<String>,
    pub pending: Vec<String>,
}

/// Evaluate all configured conditions in `spec`.
/// When `spec.any` is true, any single satisfied condition wins (race mode).
/// When `spec.any` is false, all configured conditions must hold simultaneously.
pub fn evaluate_wait(spec: &WaitSpec, probe: &WaitProbe<'_>) -> WaitEval {
    evaluate_wait_with_idle(spec, probe, probe.in_flight_requests == 0, probe.network_events, None)
}

fn evaluate_wait_with_idle(
    spec: &WaitSpec,
    probe: &WaitProbe<'_>,
    idle: bool,
    response_events: &[(String, u16)],
    change_status: Option<&ChangeStatus>,
) -> WaitEval {
    let mut matched = Vec::new();
    let mut pending = Vec::new();
    let mut total = 0usize;

    if let Some(target) = spec.target {
        total += 1;
        let desired = spec.state.unwrap_or(WaitElementState::Visible);
        if check_ref_state(probe.snapshot, probe.graph, target, desired) {
            matched.push(format!("ref:{target}:{desired:?}"));
        } else {
            pending.push(format!("ref:{target}:{desired:?}"));
        }
    }

    if let Some(ref pattern) = spec.url {
        total += 1;
        if url_matches_glob(&probe.snapshot.url, pattern) {
            matched.push(format!("url:{pattern}"));
        } else {
            pending.push(format!("url:{pattern}"));
        }
    }

    if let Some(ref needle) = spec.text {
        total += 1;
        let found = probe.snapshot.nodes.iter().any(|n| {
            !n.states.contains(&NodeState::Hidden)
                && (n.text.contains(needle.as_str())
                    || n.name
                        .as_deref()
                        .is_some_and(|nm| nm.contains(needle.as_str()))
                    || n.value
                        .as_deref()
                        .is_some_and(|v| v.contains(needle.as_str())))
        });
        if found {
            matched.push(format!("text:{needle}"));
        } else {
            pending.push(format!("text:{needle}"));
        }
    }

    if let Some(ref expr) = spec.fn_expr {
        total += 1;
        if probe.fn_result_truthy == Some(true) {
            matched.push(format!("fn:{expr}"));
        } else {
            pending.push(format!("fn:{expr}"));
        }
    }

    if spec.network_idle {
        total += 1;
        if idle {
            matched.push("network_idle".to_string());
        } else {
            pending.push(format!("network_idle(in_flight={})", probe.in_flight_requests));
        }
    }

    if let Some(ref pat) = spec.request_url {
        total += 1;
        if probe.network_events.iter().any(|(u, _)| url_matches_glob(u, pat)) {
            matched.push(format!("request:{pat}"));
        } else {
            pending.push(format!("request:{pat}"));
        }
    }

    if let Some(ref pat) = spec.response_url {
        total += 1;
        let hit = response_events.iter().any(|(u, st)| {
            *st > 0
                && url_matches_glob(u, pat)
                && spec.response_status.is_none_or(|want| *st == want)
        });
        if hit {
            matched.push(format!("response:{pat}"));
        } else {
            pending.push(format!("response:{pat}"));
        }
    }

    if spec.changed {
        total += 1;
        match change_status {
            Some(ChangeStatus::Settled { .. }) => matched.push("changed".to_string()),
            Some(ChangeStatus::Settling { remaining_ms, .. }) => {
                pending.push(format!("changed:settling(remaining_ms={remaining_ms})"));
            }
            Some(ChangeStatus::WaitingForChange) | None => pending.push("changed:waiting".to_string()),
        }
    }

    let satisfied = if total == 0 {
        false
    } else if spec.any {
        !matched.is_empty()
    } else {
        pending.is_empty()
    };

    WaitEval {
        satisfied,
        matched_by: matched,
        pending,
    }
}

/// Poll a wait using only network requests observed after its initial cursor.
pub async fn dispatch_wait(
    session: &mut Session,
    engine: EngineKind,
    spec: &WaitSpec,
    sem_opts: SemanticOptions,
) -> IpcResponse {
    dispatch_wait_in_frame(session, engine, spec, sem_opts, None).await
}

pub(crate) async fn dispatch_wait_in_frame(
    session: &mut Session,
    engine: EngineKind,
    spec: &WaitSpec,
    sem_opts: SemanticOptions,
    frame: Option<u64>,
) -> IpcResponse {
    let invalid = spec.state.is_some() && spec.target.is_none()
        || spec.response_status.is_some_and(|status| !(100..=599).contains(&status))
        || spec.response_status.is_some() && spec.response_url.is_none()
        || [&spec.url, &spec.text, &spec.fn_expr, &spec.request_url, &spec.response_url]
            .into_iter().flatten().any(|value| value.trim().is_empty())
        || spec.timeout_ms == 0
        || (spec.region.is_some() || spec.settle_ms > 0) && !spec.changed;
    if invalid {
        return IpcResponse::Error {
            diagnostic: crate::dispatch::diag(DiagnosticCode::InvalidQuery, "invalid wait conditions"),
        };
    }
    let mut deadline_diagnostic = crate::dispatch::diag(
        DiagnosticCode::SettleTimeout, format!("wait timed out after {}ms", spec.timeout_ms),
    );
    let mut last_pending = Vec::new();
    let result = tokio::time::timeout(
        Duration::from_millis(spec.timeout_ms),
        poll_wait(session, engine, spec, sem_opts, frame, &mut deadline_diagnostic, &mut last_pending),
    ).await;
    match result {
        Ok(resp) => resp,
        Err(_) => {
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                let diag_fut = async {
                    let diag = tab.diagnostics().await;
                    let js_errors: Vec<String> = diag["js_errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| {
                            v.as_str()
                                .map(str::to_string)
                                .or_else(|| v["message"].as_str().map(str::to_string))
                        })
                        .collect();
                    let last_failed = tab.last_failed_request().await;
                    let snap = tab.snapshot();
                    build_wait_timeout_diagnostic(
                        spec,
                        &last_pending,
                        &snap.url,
                        tab.graph(),
                        &js_errors,
                        last_failed.as_deref(),
                        snap.active_dialog.as_deref(),
                    )
                };
                if let Ok(enriched) = tokio::time::timeout(Duration::from_millis(250), diag_fut).await {
                    deadline_diagnostic = enriched;
                }
            }
            IpcResponse::Error { diagnostic: deadline_diagnostic }
        }
    }
}

async fn poll_wait(
    session: &mut Session,
    engine: EngineKind,
    spec: &WaitSpec,
    sem_opts: SemanticOptions,
    frame: Option<u64>,
    deadline_diagnostic: &mut ActionDiagnostic,
    last_pending: &mut Vec<String>,
) -> IpcResponse {
    if spec.target.is_none()
        && spec.url.is_none()
        && spec.text.is_none()
        && spec.fn_expr.is_none()
        && !spec.network_idle
        && spec.request_url.is_none()
        && spec.response_url.is_none()
        && !spec.changed
    {
        return IpcResponse::Error {
            diagnostic: ActionDiagnostic {
                code: DiagnosticCode::InvalidQuery,
                message: "wait requires at least one condition".into(),
                target: None,
                blocking_ref: None,
                suggested_ref: None,
            },
        };
    }
    let mut tab = match EngineTab::from_session(session, engine) {
        Ok(tab) => tab,
        Err(diagnostic) => return IpcResponse::Error { diagnostic },
    };
    let start = Instant::now();
    let initial = tab.snapshot();
    let target = spec.target;
    if target.is_some_and(|target| !target.matches_snapshot(&initial)
        || frame.is_some_and(|frame| farsite_runtime::split_frame_node_id(target.node_id).0 != frame))
    {
        return IpcResponse::Error {
            diagnostic: crate::dispatch::diag(DiagnosticCode::StaleRef, "wait target identity mismatch"),
        };
    }
    let frame = frame.or_else(|| target.map(|target| farsite_runtime::split_frame_node_id(target.node_id).0));
    let mut baseline_snapshot = initial.clone();
    if let Some(frame) = frame {
        if let Some(info) = baseline_snapshot.frames.iter().find(|info| info.frame_id == frame) {
            baseline_snapshot.url = info.url.clone();
        }
        baseline_snapshot.nodes.retain(|node| node.frame_id == frame);
    }
    let mut change_tracker = RegionChangeTracker::new(spec.region, &baseline_snapshot, tab.graph());
    // Use the highest existing request ID as the cursor because browser histories
    // are bounded and can drop their first entry as a new request is recorded.
    let initial_records = tab.network_event_records().await;
    let net_cursor = initial_records.iter().map(|entry| entry.0).max().unwrap_or(0);
    let pending_at_start: std::collections::HashSet<_> = initial_records.iter()
        .filter(|(_, _, status, failed)| *status == 0 && !failed)
        .map(|entry| entry.0).collect();
    let mut last_cursor = net_cursor;
    let initially_idle = if engine == EngineKind::Webkit {
        pending_at_start.is_empty()
    } else {
        tab.in_flight_count() == 0
    };
    let mut idle_since = initially_idle.then_some(Instant::now());
    loop {
        if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
            return IpcResponse::Error { diagnostic };
        }
        let fn_truthy = match spec.fn_expr.as_deref() {
            Some(expr) => Some(
                tab.eval_js(expr, frame, Duration::from_millis(250))
                    .await
                    .map(|raw| js_eval_is_truthy(&raw))
                    .unwrap_or(false),
            ),
            None => None,
        };
        let records = tab.network_event_records().await;
        let cursor = records.iter().map(|entry| entry.0).max().unwrap_or(last_cursor).max(last_cursor);
        let network_events: Vec<_> = records.iter().filter(|entry| entry.0 > net_cursor)
            .map(|(_, url, status, _)| (url.clone(), *status)).collect();
        let response_events: Vec<_> = records.iter()
            .filter(|(id, _, status, _)| *status > 0
                && (*id > net_cursor || pending_at_start.contains(id)))
            .map(|(_, url, status, _)| (url.clone(), *status)).collect();
        let in_flight_requests = if engine == EngineKind::Webkit {
            records.iter().filter(|(_, _, status, failed)| *status == 0 && !failed).count()
        } else {
            tab.in_flight_count()
        };
        let now = Instant::now();
        if in_flight_requests != 0 {
            idle_since = None;
        } else if cursor != last_cursor || idle_since.is_none() {
            idle_since = Some(now);
        }
        last_cursor = cursor;
        let idle =
            idle_since.is_some_and(|since| now.duration_since(since) >= Duration::from_millis(500));
        let mut snapshot = tab.snapshot();
        if target.is_some() && (snapshot.tab_id != initial.tab_id || snapshot.doc_epoch != initial.doc_epoch) {
            return IpcResponse::Error {
                diagnostic: crate::dispatch::diag(DiagnosticCode::StaleRef, "wait target document changed"),
            };
        }
        if let Some(frame) = frame {
            if frame != 0 {
                let Some(info) = snapshot.frames.iter().find(|info| info.frame_id == frame) else {
                    return IpcResponse::Error {
                        diagnostic: crate::dispatch::diag(DiagnosticCode::Detached, "wait frame disappeared"),
                    };
                };
                if target.is_some() && initial.frames.iter().find(|info| info.frame_id == frame)
                    .is_none_or(|original| original.url != info.url)
                {
                    return IpcResponse::Error {
                        diagnostic: crate::dispatch::diag(DiagnosticCode::StaleRef, "wait target frame navigated"),
                    };
                }
                snapshot.url = info.url.clone();
            }
            snapshot.nodes.retain(|node| node.frame_id == frame);
        }
        let mut current_spec = spec.clone();
        current_spec.target = target.map(|target| snapshot.node_ref(target.node_id));
        let probe = WaitProbe {
            snapshot: &snapshot,
            graph: tab.graph(),
            fn_result_truthy: fn_truthy,
            in_flight_requests,
            network_events: &network_events,
        };
        let change_status = spec.changed.then(|| change_tracker.observe(now, &snapshot, tab.graph(), spec.settle_ms));
        let eval = evaluate_wait_with_idle(&current_spec, &probe, idle, &response_events, change_status.as_ref());
        if eval.satisfied {
            let mut value = json!({
                    "satisfied": true, "any": spec.any, "matched_by": eval.matched_by,
                    "elapsed_ms": now.duration_since(start).as_millis() as u64,
                    "url": snapshot.url, "generation": tab.generation(),
                });
            if let Some(ChangeStatus::Settled { changed_at }) = change_status.as_ref() {
                value["changed_at_ms"] = json!(changed_at.saturating_duration_since(start).as_millis() as u64);
                let diff = farsite_semantic::compute_diff_from_snapshot(
                    &snapshot, &change_tracker.baseline_graph, tab.graph(), &change_tracker.baseline_url,
                );
                let mut added = diff.added;
                let mut updated = diff.updated;
                let mut removed = diff.removed;
                if let Some(region) = spec.region {
                    added.retain(|node| node.region_id == region);
                    updated.retain(|node| node.region_id == region);
                    let ids: HashSet<_> = change_tracker.baseline_graph.region_entry(region)
                        .into_iter().flat_map(|entry| entry.nodes.iter().map(|node| node.r#ref.node_id)).collect();
                    removed.retain(|target| ids.contains(&target.node_id));
                }
                value["diff"] = json!({"added": added, "updated": updated, "removed": removed, "no_effect": diff.no_effect});
            }
            return IpcResponse::Json { value };
        }
        *last_pending = eval.pending.clone();
        *deadline_diagnostic = build_wait_timeout_diagnostic(
            spec,
            &eval.pending,
            &snapshot.url,
            tab.graph(),
            &[],
            None,
            snapshot.active_dialog.as_deref(),
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

fn check_ref_state(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    target: SnapshotRef,
    desired: WaitElementState,
) -> bool {
    if !target.matches_snapshot(snapshot) {
        return false;
    }
    let frame_id = farsite_runtime::split_frame_node_id(target.node_id).0;
    let raw = snapshot.nodes.iter().find(|n| n.id == target.node_id && n.frame_id == frame_id);
    let _sem = graph
        .regions()
        .iter()
        .flat_map(|r| r.nodes.iter())
        .find(|n| n.r#ref.node_id == target.node_id);

    match desired {
        WaitElementState::Detached => raw.is_none(),
        WaitElementState::Visible => raw.is_some_and(|n| {
            !n.states.contains(&NodeState::Hidden) && !n.offscreen && n.opacity > 0.0
        }),
        WaitElementState::Hidden => raw.is_none_or(|n| {
            n.states.contains(&NodeState::Hidden) || n.offscreen || n.opacity <= 0.0
        }),
    }
}

/// Glob matching supporting `*` (wildcard) and substring fallback when no `*` is present.
pub fn url_matches_glob(url: &str, pattern: &str) -> bool {
    if !pattern.contains('*') {
        return url.contains(pattern);
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = url;
    for (i, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if i == 0 && !pattern.starts_with('*') {
            if let Some(after) = rest.strip_prefix(part) {
                rest = after;
            } else {
                return false;
            }
        } else if i == parts.len() - 1 && !pattern.ends_with('*') {
            return rest.ends_with(part);
        } else if let Some(pos) = rest.find(part) {
            rest = &rest[pos + part.len()..];
        } else {
            return false;
        }
    }
    true
}

/// Build an actionable root-cause timeout diagnostic explaining WHY a wait timed out.
pub fn build_wait_timeout_diagnostic(
    spec: &WaitSpec,
    pending: &[String],
    current_url: &str,
    graph: &SemanticGraph,
    js_errors: &[String],
    last_failed_request: Option<&str>,
    last_dialog: Option<&str>,
) -> ActionDiagnostic {
    let mut clues = Vec::new();
    clues.push(format!("url={current_url}"));
    if !pending.is_empty() {
        clues.push(format!("unmet=[{}]", pending.join(", ")));
    }
    if let Some(req) = last_failed_request {
        clues.push(format!("last_failed_http={req}"));
    }
    if let Some(err) = js_errors.last() {
        let short = truncate_str(err, 140);
        clues.push(format!("last_js_error=\"{short}\""));
    }
    if let Some(dlg) = last_dialog {
        let short = truncate_str(dlg, 100);
        clues.push(format!("last_dialog=\"{short}\""));
    }
    let active_dialogs: Vec<String> = graph
        .regions()
        .iter()
        .filter(|r| r.summary.kind == RegionKind::Dialog)
        .map(|r| {
            r.summary
                .label
                .clone()
                .unwrap_or_else(|| r.summary.id.to_string())
        })
        .collect();
    if !active_dialogs.is_empty() {
        clues.push(format!("open_dialogs=[{}]", active_dialogs.join(", ")));
    }
    ActionDiagnostic {
        code: DiagnosticCode::SettleTimeout,
        message: format!(
            "wait timed out after {}ms ({})",
            spec.timeout_ms,
            clues.join("; ")
        ),
        target: spec.target,
        blocking_ref: None,
        suggested_ref: None,
    }
}

/// Parse JS evaluation result into a boolean truthiness value.
pub fn js_eval_is_truthy(raw: &str) -> bool {
    let trimmed = raw.trim();
    !matches!(
        trimmed,
        "" | "false" | "0" | "null" | "undefined" | "NaN" | "\"\""
    )
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push_str("...");
            break;
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detached_wait_rejects_a_reference_from_another_document() {
        let snapshot = PageSnapshot {
            url: "https://example.test/".into(),
            title: String::new(),
            generation: 2,
            tab_id: 5,
            doc_epoch: 3,
            engine: EngineKind::Chrome,
            viewport: (1280, 720),
            frames: vec![],
            nodes: vec![],
            dirty_ids: vec![],
            removed_refs: vec![],
            active_dialog: None,
        };
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        let valid = snapshot.node_ref(1);
        let other = SnapshotRef { tab_id: Some(6), ..valid };
        assert!(check_ref_state(&snapshot, &graph, valid, WaitElementState::Detached));
        assert!(!check_ref_state(&snapshot, &graph, other, WaitElementState::Detached));
    }

    #[test]
    fn url_glob_matches_wildcards_and_substrings() {
        assert!(url_matches_glob("https://app.test/checkout/done?id=9", "**/checkout/done*"));
        assert!(url_matches_glob("https://app.test/dashboard", "/dashboard"));
        assert!(!url_matches_glob("https://app.test/login", "**/checkout/*"));
    }

    fn snapshot_with_text(text: &str) -> PageSnapshot {
        serde_json::from_value(json!({
            "url":"https://example.test/", "title":"", "generation":1, "tab_id":1, "doc_epoch":1,
            "engine":"chrome", "viewport":[800,600], "nodes":[{
                "id":1, "parent_id":null, "frame_id":0, "tag":"div", "role":"generic",
                "name":null, "value":null, "attrs":[], "text":text, "states":[], "rect":null,
                "occluded_by":null, "listeners":[], "opacity":1.0, "offscreen":false, "untrusted_content":false
            }]
        })).unwrap()
    }

    #[test]
    fn region_change_waits_resets_settle_timer_and_then_settles() {
        let before = snapshot_with_text("before");
        let graph = SemanticGraph::from_snapshot(&before, SemanticOptions::default());
        let mut tracker = RegionChangeTracker::new(None, &before, &graph);
        let start = Instant::now();
        assert_eq!(tracker.observe(start, &before, &graph, 100), ChangeStatus::WaitingForChange);
        let first = snapshot_with_text("first");
        assert!(matches!(tracker.observe(start + Duration::from_millis(10), &first, &graph, 100), ChangeStatus::Settling { remaining_ms: 100, .. }));
        let second = snapshot_with_text("settled");
        assert!(matches!(tracker.observe(start + Duration::from_millis(90), &second, &graph, 100), ChangeStatus::Settling { remaining_ms: 100, .. }));
        assert!(matches!(tracker.observe(start + Duration::from_millis(189), &second, &graph, 100), ChangeStatus::Settling { remaining_ms: 1, .. }));
        assert!(matches!(tracker.observe(start + Duration::from_millis(190), &second, &graph, 100), ChangeStatus::Settled { changed_at } if changed_at == start + Duration::from_millis(10)));
    }
}
