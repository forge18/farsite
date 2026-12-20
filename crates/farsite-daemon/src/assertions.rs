//! Web-first assertions (`assert`), single-value getters (`get`), boolean state checks (`is`),
//! and PDF margin parsing shared across all three browser engines.

use crate::wait::url_matches_glob;
use farsite_proto::{
    ActionDiagnostic, AssertOp, DiagnosticCode, ExpectationOutcome, FindQuery, GetProp, IsState,
    NodeState, PageSnapshot, RawNode, SnapshotRef,
};
use farsite_semantic::{
    SemanticGraph, audit_snapshot, diff_aria_snapshots, find_targets, render_aria_snapshot_yaml,
};
use serde_json::{Value, json};

pub fn evaluate_assert(
    op: &AssertOp,
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
) -> Result<Value, ActionDiagnostic> {
    match op {
        AssertOp::Text { needle } => {
            let found = snapshot.nodes.iter().any(|n| {
                !n.states.contains(&NodeState::Hidden)
                    && (n.text.contains(needle.as_str())
                        || n.name
                            .as_deref()
                            .is_some_and(|nm| nm.contains(needle.as_str()))
                        || n.value
                            .as_deref()
                            .is_some_and(|v| v.contains(needle.as_str())))
            });
            Ok(json!({
                "passed": found,
                "assert": "text",
                "expected": needle,
                "detail": if found {
                    format!("text \"{needle}\" found")
                } else {
                    format!("text \"{needle}\" not found on {}", snapshot.url)
                },
            }))
        }
        AssertOp::Url { pattern } => {
            let matched = url_matches_glob(&snapshot.url, pattern);
            Ok(json!({
                "passed": matched,
                "assert": "url",
                "expected": pattern,
                "actual": snapshot.url,
                "detail": if matched {
                    format!("url matches \"{pattern}\"")
                } else {
                    format!("url \"{}\" did not match \"{pattern}\"", snapshot.url)
                },
            }))
        }
        AssertOp::Visible { target } => {
            let vis = snapshot.nodes.iter().any(|n| {
                n.id == target.node_id
                    && !n.states.contains(&NodeState::Hidden)
                    && !n.offscreen
                    && n.opacity > 0.0
            });
            Ok(json!({
                "passed": vis,
                "assert": "visible",
                "target": target,
                "detail": if vis {
                    format!("{target} is visible")
                } else {
                    format!("{target} is hidden, offscreen, or detached")
                },
            }))
        }
        AssertOp::Count { query, expected } => {
            let hits = find_targets(
                snapshot,
                graph,
                &FindQuery {
                    query: query.clone(),
                    role: None,
                    region: None,
                    limit: (*expected).saturating_add(50).max(50), ..FindQuery::default() },
            );
            let actual = hits.len();
            let passed = actual == *expected;
            Ok(json!({
                "passed": passed,
                "assert": "count",
                "query": query,
                "expected": expected,
                "actual": actual,
                "detail": format!("matched {actual} target(s) for \"{query}\" (expected {expected})"),
            }))
        }
        AssertOp::A11y {
            max_violations,
            wcag,
        } => {
            let report = audit_snapshot(snapshot, *wcag);
            let passed = report.violation_count <= *max_violations;
            Ok(json!({
                "passed": passed,
                "assert": "a11y",
                "wcag": wcag,
                "max_violations": max_violations,
                "violation_count": report.violation_count,
                "violations": report.violations,
            }))
        }
        AssertOp::Snapshot {
            region,
            baseline,
            update,
        } => {
            let Some(current) = render_aria_snapshot_yaml(graph, *region) else {
                return Err(ActionDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: format!("region {region} not found for ARIA snapshot"),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                });
            };
            let norm = farsite_proto::normalize_os_path(baseline);
            if *update || !norm.exists() {
                if *update {
                    if let Some(parent) = norm.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    std::fs::write(&norm, &current).map_err(|e| ActionDiagnostic {
                        code: DiagnosticCode::Detached,
                        message: format!("failed to write baseline '{}': {e}", norm.display()),
                        target: None,
                        blocking_ref: None,
                        suggested_ref: None,
                    })?;
                    return Ok(json!({
                        "passed": true,
                        "assert": "snapshot",
                        "updated": true,
                        "baseline": farsite_proto::format_display_path(&norm),
                    }));
                }
                return Err(ActionDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: format!(
                        "snapshot baseline '{}' does not exist (re-run with --update to create)",
                        norm.display()
                    ),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                });
            }
            let expected = std::fs::read_to_string(&norm).map_err(|e| ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("failed to read baseline '{}': {e}", norm.display()),
                target: None,
                blocking_ref: None,
                suggested_ref: None,
            })?;
            let diff = diff_aria_snapshots(&expected, &current);
            Ok(json!({
                "passed": diff.matched,
                "assert": "snapshot",
                "region": region,
                "baseline": farsite_proto::format_display_path(&norm),
                "diff": diff.diff_lines,
            }))
        }
        AssertOp::Value { target, expected } => {
            let actual = snapshot
                .nodes
                .iter()
                .find(|n| n.id == target.node_id)
                .and_then(|n| n.value.clone())
                .unwrap_or_default();
            let passed = actual == *expected;
            Ok(json!({
                "passed": passed,
                "assert": "value",
                "target": target,
                "expected": expected,
                "actual": actual,
            }))
        }
        AssertOp::Attr {
            target,
            name,
            expected,
        } => {
            let actual = snapshot
                .nodes
                .iter()
                .find(|n| n.id == target.node_id)
                .and_then(|n| n.attr(name).map(ToString::to_string));
            let passed = match expected {
                Some(want) => actual.as_deref() == Some(want.as_str()),
                None => actual.is_some(),
            };
            Ok(json!({
                "passed": passed,
                "assert": "attr",
                "target": target,
                "name": name,
                "expected": expected,
                "actual": actual,
            }))
        }
        AssertOp::Css {
            target,
            property,
            expected,
        } => {
            let actual = snapshot
                .nodes
                .iter()
                .find(|n| n.id == target.node_id)
                .and_then(|n| {
                    n.attr("style").and_then(|st| {
                        st.split(';').find_map(|decl| {
                            let (k, v) = decl.split_once(':')?;
                            k.trim()
                                .eq_ignore_ascii_case(property)
                                .then(|| v.trim().to_string())
                        })
                    })
                })
                .unwrap_or_default();
            let passed = actual.eq_ignore_ascii_case(expected.trim());
            Ok(json!({
                "passed": passed,
                "assert": "css",
                "target": target,
                "property": property,
                "expected": expected,
                "actual": actual,
            }))
        }
        AssertOp::Checked { target } => {
            let checked = snapshot
                .nodes
                .iter()
                .find(|n| n.id == target.node_id)
                .is_some_and(|n| n.states.contains(&NodeState::Checked));
            Ok(json!({
                "passed": checked,
                "assert": "checked",
                "target": target,
                "actual": checked,
            }))
        }
        AssertOp::Enabled { target } => {
            let enabled = snapshot
                .nodes
                .iter()
                .find(|n| n.id == target.node_id)
                .is_some_and(|n| !n.states.contains(&NodeState::Disabled));
            Ok(json!({
                "passed": enabled,
                "assert": "enabled",
                "target": target,
                "actual": enabled,
            }))
        }
        AssertOp::Title { pattern } => {
            let matched = url_matches_glob(&snapshot.title, pattern);
            Ok(json!({
                "passed": matched,
                "assert": "title",
                "expected": pattern,
                "actual": snapshot.title,
            }))
        }
        AssertOp::Vitals {
            lcp_ms,
            cls,
            inp_ms,
            fcp_ms,
            ttfb_ms,
        } => {
            let fallback = crate::page_audit::grade_vitals(
                json!({ "cls": 0.0 }),
                snapshot.engine,
                &snapshot.url,
            );
            Ok(crate::page_audit::evaluate_vitals_assert(
                &fallback, *lcp_ms, *cls, *inp_ms, *fcp_ms, *ttfb_ms,
            ))
        }
        AssertOp::RouteHits {
            url_pattern,
            expected,
        } => Ok(json!({
            "passed": *expected == 0,
            "assert": "route_hits",
            "url_pattern": url_pattern,
            "expected": expected,
            "actual": 0,
        })),
        AssertOp::Not { inner } => {
            let mut res = evaluate_assert(inner, snapshot, graph)?;
            let was = res["passed"].as_bool().unwrap_or(false);
            res["passed"] = Value::Bool(!was);
            res["negated"] = Value::Bool(true);
            Ok(res)
        }
    }
}

/// Evaluate `AssertOp` with live vitals and route-hit counts supplied by the active engine.
pub fn evaluate_assert_with_extras(
    op: &AssertOp,
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    vitals: Option<&Value>,
    route_hits: &std::collections::BTreeMap<String, usize>,
) -> Result<Value, ActionDiagnostic> {
    match op {
        AssertOp::Vitals {
            lcp_ms,
            cls,
            inp_ms,
            fcp_ms,
            ttfb_ms,
        } => {
            let fallback = crate::page_audit::grade_vitals(
                json!({ "cls": 0.0 }),
                snapshot.engine,
                &snapshot.url,
            );
            let v = vitals.unwrap_or(&fallback);
            Ok(crate::page_audit::evaluate_vitals_assert(
                v, *lcp_ms, *cls, *inp_ms, *fcp_ms, *ttfb_ms,
            ))
        }
        AssertOp::RouteHits {
            url_pattern,
            expected,
        } => {
            let actual = route_hits.get(url_pattern).copied().unwrap_or(0);
            let passed = actual == *expected;
            Ok(json!({
                "passed": passed,
                "assert": "route_hits",
                "url_pattern": url_pattern,
                "expected": expected,
                "actual": actual,
                "detail": format!("route '{url_pattern}' matched {actual} time(s) (expected {expected})"),
            }))
        }
        AssertOp::Not { inner } => {
            let mut res = evaluate_assert_with_extras(inner, snapshot, graph, vitals, route_hits)?;
            let was = res["passed"].as_bool().unwrap_or(false);
            res["passed"] = Value::Bool(!was);
            res["negated"] = Value::Bool(true);
            Ok(res)
        }
        other => evaluate_assert(other, snapshot, graph),
    }
}

/// Evaluate `farsite get <prop> [@ref]` against a unified `PageSnapshot` (shared across all 4 engines).
pub fn evaluate_get_prop(
    prop: &GetProp,
    target: Option<SnapshotRef>,
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    extra_html: Option<String>,
    extra_styles: Option<Value>,
) -> Result<Value, ActionDiagnostic> {
    let find_node = || -> Result<&farsite_proto::RawNode, ActionDiagnostic> {
        let tref = target.ok_or_else(|| ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: "this `get` property requires a target `@g:e` ref".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        })?;
        snapshot
            .nodes
            .iter()
            .find(|n| n.id == tref.node_id)
            .ok_or_else(|| ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("target {tref} not found in current snapshot"),
                target: Some(tref),
                blocking_ref: None,
                suggested_ref: None,
            })
    };
    match prop {
        GetProp::Title => Ok(json!({ "prop": "title", "value": snapshot.title })),
        GetProp::Url => Ok(json!({ "prop": "url", "value": snapshot.url })),
        GetProp::Count { query } => {
            let hits = find_targets(
                snapshot,
                graph,
                &FindQuery {
                    query: query.clone(),
                    limit: usize::MAX,
                    ..FindQuery::default()
                },
            );
            Ok(json!({ "prop": "count", "query": query, "value": hits.len() }))
        }
        GetProp::Text => {
            let n = find_node()?;
            let val = if !n.text.is_empty() {
                n.text.clone()
            } else {
                n.name.clone().unwrap_or_default()
            };
            Ok(json!({ "prop": "text", "target": target, "value": val }))
        }
        GetProp::Value => {
            let n = find_node()?;
            let is_pw = n.tag.eq_ignore_ascii_case("input")
                && n.attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("password"));
            let val = match n.value.as_deref() {
                Some(v) if !v.is_empty() && is_pw => "[REDACTED]".to_string(),
                Some(v) => v.to_string(),
                None => String::new(),
            };
            Ok(json!({ "prop": "value", "target": target, "value": val }))
        }
        GetProp::Attr { name } => {
            let n = find_node()?;
            let is_pw = n.tag.eq_ignore_ascii_case("input")
                && n.attr("type")
                    .is_some_and(|t| t.eq_ignore_ascii_case("password"));
            let attr_val = if is_pw && name.eq_ignore_ascii_case("value")
                && (n.value.as_deref().is_some_and(|v| !v.is_empty()) || n.attr(name).is_some_and(|v| !v.is_empty()))
            { Some("[REDACTED]") } else { n.attr(name) };
            Ok(json!({ "prop": "attr", "name": name, "target": target, "value": attr_val }))
        }
        GetProp::Box => {
            let n = find_node()?;
            Ok(json!({ "prop": "box", "target": target, "value": n.rect }))
        }
        GetProp::Html => {
            let n = find_node()?;
            let html = extra_html.unwrap_or_else(|| format!("<{}>{}</{}>", n.tag, n.text, n.tag));
            Ok(json!({ "prop": "html", "target": target, "value": html }))
        }
        GetProp::Styles => {
            let n = find_node()?;
            let styles = extra_styles.unwrap_or_else(|| json!({ "inline": n.attr("style").unwrap_or("") }));
            Ok(json!({ "prop": "styles", "target": target, "value": styles }))
        }
    }
}

/// Evaluate `farsite is visible|enabled|checked @ref` against a unified `PageSnapshot`.
pub fn evaluate_is_state(
    state: IsState,
    target: SnapshotRef,
    snapshot: &PageSnapshot,
) -> Value {
    let node = snapshot.nodes.iter().find(|n| n.id == target.node_id);
    let value = match state {
        IsState::Visible => node.is_some_and(|n| !n.is_visually_hidden()),
        IsState::Enabled => node.is_some_and(|n| !n.states.contains(&NodeState::Disabled)),
        IsState::Checked => node.is_some_and(|n| n.states.contains(&NodeState::Checked)),
    };
    json!({
        "state": state,
        "target": target,
        "value": value,
    })
}

/// Parse a PDF margin string (e.g. `"0.5in"`, `"12mm"`, `"1cm"`, `"20px"`, `"36pt"`) into points.
pub fn parse_margin_pt(spec: &str) -> f32 {
    farsite_runtime::parse_margin_pt(spec)
}

/// Evaluate inline `--expect <expr>` postconditions after an action completes.
///
/// Supported expressions:
/// - `url~<substring>` — current URL contains `<substring>`
/// - `url=<exact_or_glob>` — current URL matches `<exact_or_glob>`
/// - `text~<substring>` — visible text/name/value contains `<substring>`
/// - `!text~<substring>` — visible text/name/value does NOT contain `<substring>`
/// - `title~<substring>` — page title contains `<substring>`
/// - `selector=<css>` — at least one visible node matches simple CSS (`tag`, `#id`, `.class`, `[attr]`, `[attr=val]`)
/// - `net-ok:<url_sub>` — recorded network events contain `<url_sub>` with HTTP 2xx/3xx
/// - `no-net-error` — no recorded network event has HTTP status >= 400
pub fn evaluate_expectations(
    exprs: &[String],
    snapshot: &PageSnapshot,
    _graph: &SemanticGraph,
    net_events: &[(String, u16)],
) -> Vec<ExpectationOutcome> {
    exprs
        .iter()
        .map(|raw| evaluate_one_expectation(raw, snapshot, net_events))
        .collect()
}

fn evaluate_one_expectation(
    raw: &str,
    snapshot: &PageSnapshot,
    net_events: &[(String, u16)],
) -> ExpectationOutcome {
    let expr = raw.trim();
    if let Some(sub) = expr.strip_prefix("url~") {
        let passed = snapshot.url.contains(sub);
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed,
            detail: if passed {
                format!("url contains \"{sub}\"")
            } else {
                format!("url \"{}\" does not contain \"{sub}\"", snapshot.url)
            },
        };
    }
    if let Some(pat) = expr.strip_prefix("url=") {
        let passed = snapshot.url == pat || url_matches_glob(&snapshot.url, pat);
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed,
            detail: if passed {
                format!("url matches \"{pat}\"")
            } else {
                format!("url \"{}\" did not match \"{pat}\"", snapshot.url)
            },
        };
    }
    if let Some(sub) = expr.strip_prefix("!text~") {
        let found = snapshot_contains_visible_text(snapshot, sub);
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed: !found,
            detail: if !found {
                format!("text \"{sub}\" is absent")
            } else {
                format!("unexpected text \"{sub}\" still visible")
            },
        };
    }
    if let Some(sub) = expr.strip_prefix("text~") {
        let found = snapshot_contains_visible_text(snapshot, sub);
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed: found,
            detail: if found {
                format!("text \"{sub}\" found")
            } else {
                format!("text \"{sub}\" not found on {}", snapshot.url)
            },
        };
    }
    if let Some(sub) = expr.strip_prefix("title~") {
        let passed = snapshot.title.contains(sub);
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed,
            detail: if passed {
                format!("title contains \"{sub}\"")
            } else {
                format!("title \"{}\" does not contain \"{sub}\"", snapshot.title)
            },
        };
    }
    if let Some(sel) = expr.strip_prefix("selector=") {
        let matched = snapshot
            .nodes
            .iter()
            .any(|n| !n.is_visually_hidden() && node_matches_simple_css(n, sel));
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed: matched,
            detail: if matched {
                format!("visible node matched \"{sel}\"")
            } else {
                format!("no visible node matched \"{sel}\"")
            },
        };
    }
    if let Some(url_sub) = expr.strip_prefix("net-ok:") {
        let matched = net_events
            .iter()
            .find(|(u, st)| u.contains(url_sub) && (200..400).contains(st));
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed: matched.is_some(),
            detail: match matched {
                Some((u, st)) => format!("{u} returned HTTP {st}"),
                None => format!("no 2xx/3xx network response matching \"{url_sub}\""),
            },
        };
    }
    if expr.eq_ignore_ascii_case("no-net-error") {
        let failed = net_events.iter().find(|(_, st)| *st >= 400);
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed: failed.is_none(),
            detail: match failed {
                None => "no HTTP >= 400 responses".to_string(),
                Some((u, st)) => format!("network error HTTP {st} on {u}"),
            },
        };
    }
    ExpectationOutcome {
        expr: expr.to_string(),
        passed: false,
        detail: "unsupported --expect syntax (use url~, url=, text~, !text~, title~, selector=, net-ok:<sub, or no-net-error)".to_string(),
    }
}

fn snapshot_contains_visible_text(snapshot: &PageSnapshot, needle: &str) -> bool {
    snapshot.nodes.iter().any(|n| {
        !n.is_visually_hidden()
            && (n.text.contains(needle)
                || n.name.as_deref().is_some_and(|nm| nm.contains(needle))
                || n.value.as_deref().is_some_and(|v| v.contains(needle)))
    })
}

fn node_matches_simple_css(node: &RawNode, selector: &str) -> bool {
    let sel = selector.trim();
    if sel.is_empty() {
        return false;
    }
    if let Some(inner) = sel.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        if let Some((attr, raw_val)) = inner.split_once('=') {
            let val = raw_val.trim().trim_matches('"').trim_matches('\'');
            return node.attr(attr.trim()).is_some_and(|v| v == val);
        }
        return node.attr(inner.trim()).is_some();
    }
    if let Some(id) = sel.strip_prefix('#') {
        return node.attr("id") == Some(id);
    }
    if let Some(cls) = sel.strip_prefix('.') {
        return node
            .attr("class")
            .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == cls));
    }
    if let Some((tag, id)) = sel.split_once('#') {
        return node.tag.eq_ignore_ascii_case(tag) && node.attr("id") == Some(id);
    }
    if let Some((tag, cls)) = sel.split_once('.') {
        return node.tag.eq_ignore_ascii_case(tag)
            && node
                .attr("class")
                .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == cls));
    }
    node.tag.eq_ignore_ascii_case(sel)
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{EngineKind, Rect};

    #[test]
    fn evaluate_expectations_covers_all_predicates() {
        let node = RawNode {
            id: 2, parent_id: Some(1), frame_id: 0, tag: "div".into(), role: "generic".into(),
            name: None, value: None, attrs: vec![("id".into(), "msg".into()), ("class".into(), "ok".into())],
            text: "Saved draft".into(), states: Vec::new(),
            rect: Some(Rect { x: 0.0, y: 0.0, width: 80.0, height: 20.0 }),
            occluded_by: None, listeners: Vec::new(), opacity: 1.0, offscreen: false, untrusted_content: false,
            aria_level: None, aria_controls: None, aria_owns: None, aria_activedescendant: None,
            aria_describedby: None, aria_errormessage: None, is_modal_top_layer: false,
            is_popover_open: false, is_content_editable: false,
        };
        let snap = PageSnapshot {
            url: "https://app.test/items/42".into(), title: "Item 42".into(), generation: 1, tab_id: 0, doc_epoch: 0,
            engine: EngineKind::Chrome, viewport: (800, 600), frames: Vec::new(),
            nodes: vec![node], dirty_ids: Vec::new(), removed_refs: Vec::new(), active_dialog: None,
        };
        let graph = SemanticGraph::from_snapshot(&snap, Default::default());
        let net = vec![("https://app.test/api/save".into(), 200u16)];
        let exprs = vec![
            "url~/items/42".into(), "url=https://app.test/items/*".into(), "text~Saved".into(),
            "!text~Error".into(), "title~Item 42".into(), "selector=div.ok".into(),
            "net-ok:/api/save".into(), "no-net-error".into(), "bad-op".into(),
        ];
        let out = evaluate_expectations(&exprs, &snap, &graph, &net);
        assert!(out[..8].iter().all(|o| o.passed));
        assert!(!out[8].passed);
    }
}
