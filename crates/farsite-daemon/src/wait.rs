//! Deterministic wait-condition evaluation (`--ref`, `--url`, `--text`, `--fn`, `--network-idle`, `--request`, `--response`, `--any`).

use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, NodeState, PageSnapshot, RegionKind, SnapshotRef,
    WaitElementState, WaitSpec,
};
use farsite_semantic::SemanticGraph;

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
        if probe.in_flight_requests == 0 {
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
        let hit = probe.network_events.iter().any(|(u, st)| {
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

    let satisfied = if total == 0 {
        true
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

fn check_ref_state(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    target: SnapshotRef,
    desired: WaitElementState,
) -> bool {
    let raw = snapshot.nodes.iter().find(|n| n.id == target.node_id);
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
    fn url_glob_matches_wildcards_and_substrings() {
        assert!(url_matches_glob("https://app.test/checkout/done?id=9", "**/checkout/done*"));
        assert!(url_matches_glob("https://app.test/dashboard", "/dashboard"));
        assert!(!url_matches_glob("https://app.test/login", "**/checkout/*"));
    }
}
