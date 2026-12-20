//! Web-first assertions (`assert`), single-value getters (`get`), boolean state checks (`is`),
//! and PDF margin parsing shared across all three browser engines.

use crate::engine_tab::EngineTab;
use crate::wait::url_matches_glob;
use farsite_proto::{
    ActionDiagnostic, AssertOp, DiagnosticCode, ExpectationOutcome, FindQuery, GetProp, IsState,
    NodeState, PageSnapshot, RawNode, SnapshotRef,
};
use farsite_semantic::{
    SemanticGraph, TextMatcher, audit_snapshot, diff_aria_snapshots, find_targets, render_aria_snapshot_yaml,
};
use serde_json::{Value, json};

pub fn evaluate_assert(
    op: &AssertOp,
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
) -> Result<Value, ActionDiagnostic> {
    match op {
        AssertOp::Text { needle } | AssertOp::TextRegex { pattern: needle } => {
            let matcher = if matches!(op, AssertOp::TextRegex { .. }) {
                TextMatcher::regex(needle)
            } else {
                TextMatcher::new(needle)
            }.map_err(invalid_pattern)?;
            let found = snapshot_matches_visible_text(snapshot, &matcher);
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
            let node = assertion_target(snapshot, *target)?;
            let vis = !node.is_visually_hidden();
            Ok(json!({
                "passed": vis,
                "assert": "visible",
                "target": target,
                "detail": if vis {
                    format!("{target} is visible")
                } else {
                    format!("{target} is hidden or offscreen")
                },
            }))
        }
        AssertOp::Count { query, expected } => {
            let mut query_spec = FindQuery {
                query: query.clone(),
                limit: usize::MAX,
                ..FindQuery::default()
            };
            // Preserve normal semantic search matches (roles, attributes and names) and
            // count matching non-interactive DOM content without the presentation limit.
            let mut matched: std::collections::HashSet<_> = find_targets(snapshot, graph, &query_spec)
                .into_iter().map(|hit| hit.r#ref.node_id).collect();
            query_spec.include_non_interactive = true;
            matched.extend(find_targets(snapshot, graph, &query_spec)
                .into_iter().map(|hit| hit.r#ref.node_id));
            let actual = matched.len();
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
            let node = assertion_target(snapshot, *target)?;
            let actual = node.value.as_deref();
            let matcher = TextMatcher::new(expected).map_err(invalid_pattern)?;
            let passed = actual.is_some_and(|value| matcher.matches(value));
            Ok(json!({
                "passed": passed,
                "assert": "value",
                "target": target,
                "expected": expected,
                "actual": actual,
            }))
        }
        AssertOp::AccessibleName { target, expected } => {
            let node = assertion_target(snapshot, *target)?;
            let actual = node.name.as_deref().unwrap_or_default();
            let matcher = TextMatcher::new(expected).map_err(invalid_pattern)?;
            Ok(json!({"passed": matcher.matches(actual), "assert": "accessible_name",
                "target": target, "expected": expected, "actual": actual}))
        }
        AssertOp::AccessibleDescription { target, expected } => {
            let node = assertion_target(snapshot, *target)?;
            let actual = accessible_description(snapshot, node);
            let matcher = TextMatcher::new(expected).map_err(invalid_pattern)?;
            Ok(json!({"passed": matcher.matches(&actual), "assert": "accessible_description",
                "target": target, "expected": expected, "actual": actual}))
        }
        AssertOp::Attr {
            target,
            name,
            expected,
        } => {
            let node = assertion_target(snapshot, *target)?;
            let actual = node.attr(name);
            let passed = match expected {
                Some(want) => {
                    let matcher = TextMatcher::new(want).map_err(invalid_pattern)?;
                    actual.is_some_and(|value| matcher.matches(value))
                }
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
        AssertOp::Css { target, .. } => {
            assertion_target(snapshot, *target)?;
            Err(ActionDiagnostic {
                code: DiagnosticCode::InvalidQuery,
                message: "CSS assertions require a live computed style".into(),
                target: Some(*target),
                blocking_ref: None,
                suggested_ref: None,
            })
        }
        AssertOp::Class { target, class_name, exact } => {
            let node = assertion_target(snapshot, *target)?;
            let actual = node.attr("class").unwrap_or_default();
            let passed = if *exact {
                actual.split_ascii_whitespace().eq(class_name.split_ascii_whitespace())
            } else {
                class_name.split_ascii_whitespace().all(|name| {
                    actual.split_ascii_whitespace().any(|token| token == name)
                })
            };
            Ok(json!({
                "passed": passed,
                "assert": "class",
                "target": target,
                "expected": class_name,
                "actual": actual,
                "exact": exact,
            }))
        }
        AssertOp::Focused { target } => {
            let focused = assertion_target(snapshot, *target)?.states.contains(&NodeState::Focused);
            Ok(json!({
                "passed": focused,
                "assert": "focused",
                "target": target,
                "actual": focused,
            }))
        }
        AssertOp::Editable { target } => {
            let editable = is_editable(assertion_target(snapshot, *target)?);
            Ok(json!({
                "passed": editable,
                "assert": "editable",
                "target": target,
                "actual": editable,
            }))
        }
        AssertOp::Checked { target } => {
            let checked = assertion_target(snapshot, *target)?.states.contains(&NodeState::Checked);
            Ok(json!({
                "passed": checked,
                "assert": "checked",
                "target": target,
                "actual": checked,
            }))
        }
        AssertOp::Enabled { target } => {
            let enabled = !assertion_target(snapshot, *target)?.states.contains(&NodeState::Disabled);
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

fn accessible_description(snapshot: &PageSnapshot, node: &RawNode) -> String {
    if let Some(ids) = node.aria_describedby.as_deref() {
        let descriptions: Vec<_> = ids.split_ascii_whitespace().filter_map(|id| {
            snapshot.nodes.iter().find(|candidate| candidate.attr("id") == Some(id))
                .map(|candidate| candidate.text.trim()).filter(|text| !text.is_empty())
        }).collect();
        if !descriptions.is_empty() { return descriptions.join(" "); }
    }
    node.attr("aria-description").filter(|text| !text.is_empty())
        .or_else(|| node.attr("title")).unwrap_or_default().to_owned()
}

fn assertion_target(snapshot: &PageSnapshot, target: SnapshotRef) -> Result<&RawNode, ActionDiagnostic> {
    if !target.matches_snapshot(snapshot) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::StaleRef,
            message: format!("ref {target} is stale (current document t{}:d{}:g{})",
                snapshot.tab_id, snapshot.doc_epoch, snapshot.generation),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }
    snapshot.nodes.iter().find(|node| node.id == target.node_id).ok_or_else(|| detached_assertion(target))
}

fn detached_assertion(target: SnapshotRef) -> ActionDiagnostic {
    ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("ref {target} is detached or no longer exists"),
        target: Some(target),
        blocking_ref: None,
        suggested_ref: None,
    }
}

fn invalid_pattern(message: String) -> ActionDiagnostic {
    ActionDiagnostic {
        code: DiagnosticCode::InvalidQuery,
        message,
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

fn is_editable(node: &RawNode) -> bool {
    if node.states.iter().any(|state| matches!(state, NodeState::Disabled | NodeState::Readonly | NodeState::Inert))
        || node.attr("disabled").is_some() || node.attr("readonly").is_some()
        || node.attr("aria-readonly") == Some("true")
    {
        return false;
    }
    node.is_content_editable
        || node.attr("contenteditable").is_some_and(|value| {
            value.is_empty() || value.eq_ignore_ascii_case("true")
                || value.eq_ignore_ascii_case("plaintext-only")
        })
        || matches!(node.tag.as_str(), "textarea" | "select")
        || (node.tag == "input" && !matches!(
            node.attr("type").unwrap_or("text").to_ascii_lowercase().as_str(),
            "button" | "submit" | "reset" | "image" | "hidden" | "file" | "checkbox" | "radio"
        ))
}

/// Evaluate assertions with live engine data, querying arbitrary CSS properties by
/// DOM identity rather than parsing the inline style attribute.
pub async fn evaluate_assert_with_computed_style(
    op: &AssertOp,
    snapshot: &PageSnapshot,
    tab: &mut EngineTab<'_>,
    vitals: Option<&Value>,
    route_hits: &std::collections::BTreeMap<String, usize>,
) -> Result<Value, ActionDiagnostic> {
    let mut inner = op;
    let mut negated = false;
    let mut has_not = false;
    while let AssertOp::Not { inner: nested } = inner {
        inner = nested;
        negated = !negated;
        has_not = true;
    }
    let AssertOp::Css { target, property, expected } = inner else {
        return evaluate_assert_with_extras(op, snapshot, tab.graph(), vitals, route_hits);
    };
    let node = assertion_target(snapshot, *target)?;
    let (_, local_id) = farsite_runtime::split_frame_node_id(target.node_id);
    let property_json = serde_json::to_string(property).expect("strings always serialize");
    let expression = format!(
        "(()=>{{const el=globalThis.__farsiteNodeById({local_id});\
        return JSON.stringify(el && el.isConnected ? getComputedStyle(el).getPropertyValue({property_json}) : null);}})()"
    );
    let raw = match tab {
        EngineTab::WebKit(tab) => tab.eval_in_frame(node.frame_id, &expression).await
            .map_err(|error| ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: error.to_string(),
                target: Some(*target),
                blocking_ref: None,
                suggested_ref: None,
            })?,
        tab => tab.eval_js(&expression, Some(node.frame_id), std::time::Duration::ZERO).await?,
    };
    let actual = serde_json::from_str::<String>(&raw).map_err(|_| detached_assertion(*target))?;
    let passed = actual == expected.trim();
    let mut result = json!({
        "passed": passed ^ negated,
        "assert": "css",
        "target": target,
        "property": property,
        "expected": expected,
        "actual": actual,
    });
    if has_not {
        result["negated"] = Value::Bool(true);
    }
    Ok(result)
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
        assertion_target(snapshot, tref)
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
            let html = extra_html.ok_or_else(|| detached_assertion(snapshot.node_ref(n.id)))?;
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
    let node = target.matches_snapshot(snapshot).then(|| snapshot.nodes.iter().find(|n| n.id == target.node_id)).flatten();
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
        let failed = net_events.iter().find(|(_, st)| *st == 0 || *st >= 400);
        return ExpectationOutcome {
            expr: expr.to_string(),
            passed: failed.is_none(),
            detail: match failed {
                None => "no failed or HTTP >= 400 responses".to_string(),
                Some((u, 0)) => format!("network failure (status 0) on {u}"),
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

fn snapshot_matches_visible_text(snapshot: &PageSnapshot, matcher: &TextMatcher<'_>) -> bool {
    use std::collections::{HashMap, HashSet};
    let by_id: HashMap<_, _> = snapshot.nodes.iter().map(|node| (node.id, node)).collect();
    let mut hidden = HashSet::new();
    let mut visible_text: HashMap<_, _> = HashMap::new();
    // Raw text contains descendant text, including visually hidden descendants.
    // Remove each outermost hidden subtree's text from its visible ancestors.
    for node in &snapshot.nodes {
        if !node.states.contains(&NodeState::Hidden) && node.opacity > 0.0 {
            continue;
        }
        let mut parent = node.parent_id;
        let mut ancestors = Vec::new();
        while let Some(ancestor) = parent.and_then(|id| by_id.get(&id).copied()) {
            if ancestors.len() >= 512 { break; }
            if ancestor.states.contains(&NodeState::Hidden) || ancestor.opacity <= 0.0 {
                hidden.insert(node.id);
                break;
            }
            ancestors.push(ancestor);
            parent = ancestor.parent_id;
        }
        if !hidden.contains(&node.id) && !node.text.is_empty() {
            for ancestor in ancestors {
                let text = visible_text.entry(ancestor.id).or_insert_with(|| ancestor.text.clone());
                *text = text.replacen(&node.text, "", 1);
            }
        }
        hidden.insert(node.id);
    }
    snapshot.nodes.iter().any(|node| {
        let mut parent = Some(node.id);
        let mut depth = 0;
        while let Some(id) = parent {
            if hidden.contains(&id) || depth >= 512 {
                return false;
            }
            parent = by_id.get(&id).and_then(|ancestor| ancestor.parent_id);
            depth += 1;
        }
        let text = visible_text.get(&node.id).map_or(node.text.as_str(), String::as_str);
        matcher.contains(text, true)
            || node.name.as_deref().is_some_and(|name| matcher.contains(name, true))
            || node.value.as_deref().is_some_and(|value| matcher.contains(value, true))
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

#[cfg(test)]
mod assertion_tests {
    //! Prevent success on a missing ref or text hidden by its ancestor.
    use super::*;
    use farsite_semantic::SemanticOptions;

    fn fixture() -> PageSnapshot {
        serde_json::from_value(json!({
            "url": "about:blank", "title": "", "engine": "chrome",
            "generation": 2, "tab_id": 3, "doc_epoch": 4, "viewport": [800, 600],
            "nodes": [{
                "id": 1, "tag": "input", "role": "textbox", "opacity": 1.0,
                "offscreen": false, "untrusted_content": false
            }]
        })).unwrap()
    }

    #[test]
    fn empty_value_cannot_pass_for_detached_or_stale_target() {
        let snapshot = fixture();
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        for (target, code) in [
            (snapshot.node_ref(9), DiagnosticCode::Detached),
            (SnapshotRef::new(1, 1), DiagnosticCode::StaleRef),
            (SnapshotRef { tab_id: Some(9), ..snapshot.node_ref(1) }, DiagnosticCode::StaleRef),
        ] {
            let value = AssertOp::Value { target, expected: String::new() };
            assert_eq!(evaluate_assert(&value, &snapshot, &graph).unwrap_err().code, code);
            let negated = AssertOp::Not { inner: Box::new(value) };
            assert_eq!(evaluate_assert(&negated, &snapshot, &graph).unwrap_err().code, code);
        }
    }

    #[test]
    fn missing_value_is_not_an_empty_value() {
        let mut snapshot = fixture();
        let target = snapshot.node_ref(1);
        let op = AssertOp::Value { target, expected: String::new() };
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        let missing = evaluate_assert(&op, &snapshot, &graph).unwrap();
        assert_eq!(missing["passed"], false);
        assert!(missing["actual"].is_null());
        snapshot.nodes[0].value = Some(String::new());
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        let empty = evaluate_assert(&op, &snapshot, &graph).unwrap();
        assert_eq!(empty["passed"], true);
        assert_eq!(empty["actual"], "");
    }

    #[test]
    fn count_includes_noninteractive_content() {
        let mut snapshot = fixture();
        let node = &mut snapshot.nodes[0];
        node.tag = "span".into();
        node.role = "generic".into();
        node.text = "Repeated".into();
        let mut another = node.clone();
        another.id = 2;
        snapshot.nodes.push(another);
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        let op = AssertOp::Count { query: "Repeated".into(), expected: 2 };
        assert_eq!(evaluate_assert(&op, &snapshot, &graph).unwrap()["actual"], 2);
    }

    #[test]
    fn accessible_name_uses_the_snapshot_name() {
        let mut snapshot = fixture();
        snapshot.nodes[0].name = Some("Save draft".into());
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        let op = AssertOp::AccessibleName { target: snapshot.node_ref(1), expected: "Save draft".into() };
        assert_eq!(evaluate_assert(&op, &snapshot, &graph).unwrap()["passed"], true);
    }

    #[test]
    fn accessible_description_resolves_describedby_text() {
        let mut snapshot = fixture();
        snapshot.nodes[0].aria_describedby = Some("hint".into());
        let mut hint = snapshot.nodes[0].clone();
        hint.id = 2;
        hint.attrs = vec![("id".into(), "hint".into())];
        hint.text = "Saved locally".into();
        snapshot.nodes.push(hint);
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        let op = AssertOp::AccessibleDescription { target: snapshot.node_ref(1), expected: "Saved locally".into() };
        assert_eq!(evaluate_assert(&op, &snapshot, &graph).unwrap()["passed"], true);
    }

    #[test]
    fn regex_text_skips_hidden_subtrees_and_their_aggregate_text() {
        let mut snapshot = fixture();
        snapshot.nodes[0].text = "Ready Secret 42".into();
        let mut child = snapshot.nodes[0].clone();
        child.id = 2;
        child.parent_id = Some(1);
        child.text = "Secret 42".into();
        child.opacity = 0.0;
        snapshot.nodes.push(child);
        let graph = SemanticGraph::from_snapshot(&snapshot, SemanticOptions::default());
        for (needle, expected) in [("/secret \\d+/i", false), ("/ready/i", true)] {
            let op = AssertOp::Text { needle: needle.into() };
            assert_eq!(evaluate_assert(&op, &snapshot, &graph).unwrap()["passed"], expected);
        }
    }
}
