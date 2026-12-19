//! Unified page auditing & content intelligence module:
//! Core Web Vitals grading/assertions, JS heap/detached-DOM memory baseline diffs,
//! Security/CSP/HSTS/mixed-content/CORS/cookie auditing, pixel-level WCAG contrast checks,
//! Readability Markdown formatting, and standalone adaptive self-healing locators.

use farsite_cache::AdaptiveStore;
use farsite_paint::RenderedFrame;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, ExtractFormat, FindHit, FindQuery, IpcResponse,
    NodeState, PageSnapshot, ReadFormat, RegionId, RegionKind, RegionSummary, SemanticNode,
    SnapshotRef, WcagLevel,
};
use farsite_semantic::{
    A11yReport, A11ySeverity, A11yViolation, SemanticGraph, extract_readability, find_targets,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MemorySnapshot {
    pub engine: String,
    pub dom_nodes: u64,
    #[serde(default)]
    pub tracked_live_nodes: u64,
    #[serde(default)]
    pub detached_dom_nodes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_heap_used_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_heap_total_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_heap_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub js_event_listeners: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process_rss_kb: Option<u64>,
}

pub fn diff_memory(baseline: &MemorySnapshot, current: &MemorySnapshot) -> Value {
    let delta_dom = current.dom_nodes as i64 - baseline.dom_nodes as i64;
    let delta_detached = current.detached_dom_nodes as i64 - baseline.detached_dom_nodes as i64;
    let delta_heap = match (current.js_heap_used_bytes, baseline.js_heap_used_bytes) {
        (Some(c), Some(b)) => Some(c as i64 - b as i64),
        _ => None,
    };
    let delta_listeners = match (current.js_event_listeners, baseline.js_event_listeners) {
        (Some(c), Some(b)) => Some(c as i64 - b as i64),
        _ => None,
    };
    let leak_suspected = delta_detached > 0
        || delta_heap.is_some_and(|d| d > 5 * 1024 * 1024)
        || delta_listeners.is_some_and(|d| d > 50);
    json!({
        "delta_dom_nodes": delta_dom,
        "delta_detached_dom_nodes": delta_detached,
        "delta_js_heap_used_bytes": delta_heap,
        "delta_js_event_listeners": delta_listeners,
        "leak_suspected": leak_suspected,
    })
}

pub fn grade_vitals(raw: Value, engine: EngineKind, url: &str) -> Value {
    let lcp = raw.get("lcp_ms").and_then(Value::as_f64);
    let cls = raw.get("cls").and_then(Value::as_f64);
    let inp = raw.get("inp_ms").and_then(Value::as_f64);
    let fcp = raw.get("fcp_ms").and_then(Value::as_f64);
    let ttfb = raw.get("ttfb_ms").and_then(Value::as_f64);
    let dcl = raw.get("dom_content_loaded_ms").and_then(Value::as_f64);
    let load = raw.get("load_ms").and_then(Value::as_f64);

    let grade_band = |val: Option<f64>, good: f64, poor: f64| -> &'static str {
        match val {
            None => "unavailable",
            Some(v) if v <= good => "good",
            Some(v) if v <= poor => "needs_improvement",
            Some(_) => "poor",
        }
    };

    json!({
        "engine": format!("{engine:?}").to_ascii_lowercase(),
        "url": url,
        "lcp_ms": lcp,
        "cls": cls,
        "inp_ms": inp,
        "fcp_ms": fcp,
        "ttfb_ms": ttfb,
        "dom_content_loaded_ms": dcl,
        "load_ms": load,
        "grades": {
            "lcp": grade_band(lcp, 2500.0, 4000.0),
            "cls": grade_band(cls, 0.1, 0.25),
            "inp": grade_band(inp, 200.0, 500.0),
            "fcp": grade_band(fcp, 1800.0, 3000.0),
            "ttfb": grade_band(ttfb, 800.0, 1800.0),
        }
    })
}

pub fn evaluate_vitals_assert(
    vitals: &Value,
    lcp_ms: Option<f64>,
    cls: Option<f64>,
    inp_ms: Option<f64>,
    fcp_ms: Option<f64>,
    ttfb_ms: Option<f64>,
) -> Value {
    let mut checks: Vec<Value> = Vec::new();
    let mut all_passed = true;

    let mut check = |metric: &str, max_opt: Option<f64>| {
        if let Some(limit) = max_opt {
            let actual = vitals.get(metric).and_then(Value::as_f64);
            let ok = actual.is_some_and(|v| v <= limit);
            if !ok {
                all_passed = false;
            }
            checks.push(json!({
                "metric": metric,
                "actual": actual,
                "max": limit,
                "passed": ok,
            }));
        }
    };
    check("lcp_ms", lcp_ms);
    check("cls", cls);
    check("inp_ms", inp_ms);
    check("fcp_ms", fcp_ms);
    check("ttfb_ms", ttfb_ms);

    json!({
        "passed": all_passed,
        "assert": "vitals",
        "checks": checks,
        "vitals": vitals,
    })
}

pub fn run_find_with_adaptive(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    query: &FindQuery,
) -> Value {
    let mut hits: Vec<FindHit> = find_targets(snapshot, graph, query);
    let mut adaptive_saved = false;
    let mut adaptive_healed = false;
    if let Some(ref key) = query.adaptive_key {
        let store_path = AdaptiveStore::default_path();
        let mut store = AdaptiveStore::load(&store_path);
        let pairs: Vec<(RegionSummary, Vec<SemanticNode>)> = graph
            .regions()
            .iter()
            .map(|r| (r.summary.clone(), r.nodes.clone()))
            .collect();
        if let Some(first) = hits.first() {
            if store
                .record_ref(&snapshot.url, key, first.r#ref, snapshot, &pairs)
                .is_some()
            {
                let _ = store.save(&store_path);
                adaptive_saved = true;
            }
        } else if let Some(healed) = store.heal(&snapshot.url, key, snapshot, &pairs) {
            hits.push(healed);
            adaptive_healed = true;
        }
    }
    json!({
        "query": query.query,
        "generation": snapshot.generation,
        "hits": hits,
        "adaptive_key": query.adaptive_key,
        "adaptive_saved": adaptive_saved,
        "adaptive_healed": adaptive_healed,
    })
}

pub fn record_adaptive_target(
    key: &str,
    target: SnapshotRef,
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
) {
    let store_path = AdaptiveStore::default_path();
    let mut store = AdaptiveStore::load(&store_path);
    let pairs: Vec<(RegionSummary, Vec<SemanticNode>)> = graph
        .regions()
        .iter()
        .map(|r| (r.summary.clone(), r.nodes.clone()))
        .collect();
    if store
        .record_ref(&snapshot.url, key, target, snapshot, &pairs)
        .is_some()
    {
        let _ = store.save(&store_path);
    }
}

pub fn heal_adaptive_target(
    key: &str,
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
) -> Option<SnapshotRef> {
    let store_path = AdaptiveStore::default_path();
    let store = AdaptiveStore::load(&store_path);
    let pairs: Vec<(RegionSummary, Vec<SemanticNode>)> = graph
        .regions()
        .iter()
        .map(|r| (r.summary.clone(), r.nodes.clone()))
        .collect();
    store
        .heal(&snapshot.url, key, snapshot, &pairs)
        .map(|h| h.r#ref)
}

pub fn read_page_response(snapshot: &PageSnapshot, format: ReadFormat) -> farsite_proto::IpcResponse {
    let report = extract_readability(snapshot, format);
    match format {
        ReadFormat::Json => farsite_proto::IpcResponse::Json {
            value: serde_json::to_value(report).unwrap_or_default(),
        },
        ReadFormat::Md | ReadFormat::Text => farsite_proto::IpcResponse::Text {
            content: report.content,
        },
    }
}

#[derive(Debug, Clone)]
pub struct SecurityExchange {
    pub url: String,
    pub status: u16,
    pub response_headers: Vec<(String, String)>,
}

#[derive(Debug, Clone)]
pub struct SecurityCookie {
    pub name: String,
    pub http_only: bool,
    pub secure: bool,
    pub same_site: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecurityFinding {
    pub id: String,
    pub severity: String,
    pub category: String,
    pub message: String,
    pub evidence: String,
    pub remediation: String,
}

pub fn run_security_audit(
    page_url: &str,
    snapshot: &PageSnapshot,
    exchanges: &[SecurityExchange],
    cookies: &[SecurityCookie],
) -> Value {
    let mut findings: Vec<SecurityFinding> = Vec::new();
    let is_https = page_url.starts_with("https://");
    let is_local = page_url.contains("://127.0.0.1")
        || page_url.contains("://localhost")
        || page_url.contains("://[::1]");

    if !is_https && page_url.starts_with("http://") {
        findings.push(SecurityFinding {
            id: "transport-no-https".into(),
            severity: if is_local { "info" } else { "high" }.into(),
            category: "transport".into(),
            message: "Page served over unencrypted HTTP".into(),
            evidence: page_url.to_string(),
            remediation: "Serve over HTTPS and redirect HTTP to HTTPS.".into(),
        });
    }

    // Locate main document response headers (most recent matching URL or first exchange).
    let main_headers: &[(String, String)] = exchanges
        .iter()
        .rev()
        .find(|e| e.url == page_url || page_url.starts_with(&e.url))
        .or_else(|| exchanges.first())
        .map(|e| e.response_headers.as_slice())
        .unwrap_or(&[]);

    let hdr = |name: &str| -> Option<&str> {
        main_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };

    // Content-Security-Policy
    match hdr("content-security-policy") {
        None => findings.push(SecurityFinding {
            id: "header-missing-csp".into(),
            severity: "high".into(),
            category: "headers".into(),
            message: "Missing Content-Security-Policy header".into(),
            evidence: "no Content-Security-Policy header on document response".into(),
            remediation: "Set a strict Content-Security-Policy header without 'unsafe-inline' or 'unsafe-eval'.".into(),
        }),
        Some(csp) => {
            let low = csp.to_ascii_lowercase();
            if low.contains("'unsafe-inline'") || low.contains("'unsafe-eval'") {
                findings.push(SecurityFinding {
                    id: "header-weak-csp".into(),
                    severity: "medium".into(),
                    category: "headers".into(),
                    message: "Content-Security-Policy permits unsafe-inline or unsafe-eval".into(),
                    evidence: csp.to_string(),
                    remediation: "Replace unsafe-inline/unsafe-eval with nonces or hashes.".into(),
                });
            }
        }
    }

    // Strict-Transport-Security
    if is_https {
        match hdr("strict-transport-security") {
            None => findings.push(SecurityFinding {
                id: "header-missing-hsts".into(),
                severity: "medium".into(),
                category: "headers".into(),
                message: "Missing Strict-Transport-Security (HSTS) header on HTTPS page".into(),
                evidence: page_url.to_string(),
                remediation: "Set Strict-Transport-Security: max-age=31536000; includeSubDomains.".into(),
            }),
            Some(hsts) => {
                let max_age = parse_hsts_max_age(hsts).unwrap_or(0);
                if max_age < 15_552_000 {
                    findings.push(SecurityFinding {
                        id: "header-weak-hsts".into(),
                        severity: "low".into(),
                        category: "headers".into(),
                        message: "HSTS max-age is below 180 days".into(),
                        evidence: hsts.to_string(),
                        remediation: "Increase HSTS max-age to at least 31536000.".into(),
                    });
                }
            }
        }
    }

    if !hdr("x-content-type-options")
        .is_some_and(|v| v.to_ascii_lowercase().contains("nosniff"))
    {
        findings.push(SecurityFinding {
            id: "header-missing-nosniff".into(),
            severity: "low".into(),
            category: "headers".into(),
            message: "Missing X-Content-Type-Options: nosniff header".into(),
            evidence: "header absent or not 'nosniff'".into(),
            remediation: "Send X-Content-Type-Options: nosniff on all responses.".into(),
        });
    }

    let has_frame_guard = hdr("x-frame-options").is_some()
        || hdr("content-security-policy")
            .is_some_and(|v| v.to_ascii_lowercase().contains("frame-ancestors"));
    if !has_frame_guard {
        findings.push(SecurityFinding {
            id: "header-missing-clickjacking-guard".into(),
            severity: "medium".into(),
            category: "headers".into(),
            message: "Missing clickjacking protection (X-Frame-Options or CSP frame-ancestors)".into(),
            evidence: "neither X-Frame-Options nor CSP frame-ancestors set".into(),
            remediation: "Add Content-Security-Policy: frame-ancestors 'none' (or X-Frame-Options: DENY).".into(),
        });
    }

    if hdr("referrer-policy").is_none() {
        findings.push(SecurityFinding {
            id: "header-missing-referrer-policy".into(),
            severity: "low".into(),
            category: "headers".into(),
            message: "Missing Referrer-Policy header".into(),
            evidence: "header absent".into(),
            remediation: "Set Referrer-Policy: strict-origin-when-cross-origin or no-referrer.".into(),
        });
    }

    // Mixed content checks on HTTPS pages (network exchanges + DOM resource elements).
    if is_https {
        for ex in exchanges {
            if ex.url.starts_with("http://") {
                findings.push(SecurityFinding {
                    id: "mixed-content-network".into(),
                    severity: "high".into(),
                    category: "mixed_content".into(),
                    message: "HTTPS page loaded an insecure HTTP subresource".into(),
                    evidence: ex.url.clone(),
                    remediation: "Serve all subresources over HTTPS.".into(),
                });
            }
        }
        for node in &snapshot.nodes {
            let tag = node.tag.to_ascii_lowercase();
            let attr_url = match tag.as_str() {
                "script" | "img" | "iframe" | "video" | "audio" | "source" => node.attr("src"),
                "link" => node.attr("href"),
                _ => None,
            };
            if let Some(u) = attr_url
                && u.trim().starts_with("http://")
            {
                findings.push(SecurityFinding {
                    id: "mixed-content-dom".into(),
                    severity: "high".into(),
                    category: "mixed_content".into(),
                    message: format!("HTTPS page references HTTP <{tag}> resource"),
                    evidence: u.trim().to_string(),
                    remediation: "Upgrade resource URL to https://.".into(),
                });
            }
        }
    }

    // Permissive CORS checks across all exchanges.
    for ex in exchanges {
        let acao = ex
            .response_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-origin"))
            .map(|(_, v)| v.trim());
        let acac = ex
            .response_headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("access-control-allow-credentials"))
            .map(|(_, v)| v.trim().eq_ignore_ascii_case("true"))
            .unwrap_or(false);
        if acao == Some("*") && acac {
            findings.push(SecurityFinding {
                id: "cors-wildcard-with-credentials".into(),
                severity: "high".into(),
                category: "cors".into(),
                message: "Response combines Access-Control-Allow-Origin: * with Allow-Credentials: true".into(),
                evidence: ex.url.clone(),
                remediation: "Specify an explicit trusted origin when Allow-Credentials is true.".into(),
            });
        }
    }

    // Cookie flag checks.
    for c in cookies {
        if !c.http_only {
            findings.push(SecurityFinding {
                id: "cookie-missing-httponly".into(),
                severity: "medium".into(),
                category: "cookies".into(),
                message: format!("Cookie '{}' is missing HttpOnly flag", c.name),
                evidence: format!("cookie={}", c.name),
                remediation: "Set HttpOnly on session/auth cookies to mitigate XSS theft.".into(),
            });
        }
        if is_https && !c.secure {
            findings.push(SecurityFinding {
                id: "cookie-missing-secure".into(),
                severity: "high".into(),
                category: "cookies".into(),
                message: format!("Cookie '{}' is missing Secure flag on HTTPS origin", c.name),
                evidence: format!("cookie={}", c.name),
                remediation: "Set Secure on all cookies issued over HTTPS.".into(),
            });
        }
        let ss = c.same_site.as_deref().unwrap_or("").to_ascii_lowercase();
        if ss.is_empty() {
            findings.push(SecurityFinding {
                id: "cookie-missing-samesite".into(),
                severity: "low".into(),
                category: "cookies".into(),
                message: format!("Cookie '{}' has no explicit SameSite attribute", c.name),
                evidence: format!("cookie={}", c.name),
                remediation: "Set SameSite=Lax or SameSite=Strict.".into(),
            });
        } else if ss == "none" && !c.secure {
            findings.push(SecurityFinding {
                id: "cookie-samesite-none-insecure".into(),
                severity: "high".into(),
                category: "cookies".into(),
                message: format!("Cookie '{}' uses SameSite=None without Secure", c.name),
                evidence: format!("cookie={}", c.name),
                remediation: "Always pair SameSite=None with Secure.".into(),
            });
        }
    }

    let high = findings.iter().filter(|f| f.severity == "high").count();
    let medium = findings.iter().filter(|f| f.severity == "medium").count();
    let low = findings.iter().filter(|f| f.severity == "low").count();
    let info = findings.iter().filter(|f| f.severity == "info").count();
    let penalty = (high * 20 + medium * 10 + low * 4).min(100);
    let score = 100usize.saturating_sub(penalty);
    let grade = match score {
        90..=100 => "A",
        80..=89 => "B",
        70..=79 => "C",
        60..=69 => "D",
        _ => "F",
    };

    json!({
        "url": page_url,
        "score": score,
        "grade": grade,
        "summary": {
            "total": findings.len(),
            "high": high,
            "medium": medium,
            "low": low,
            "info": info,
        },
        "findings": findings,
    })
}

fn parse_hsts_max_age(hsts: &str) -> Option<u64> {
    for part in hsts.split(';') {
        let p = part.trim();
        if let Some(val) = p
            .to_ascii_lowercase()
            .strip_prefix("max-age=")
        {
            return val.trim_matches('"').parse::<u64>().ok();
        }
    }
    None
}

pub fn append_pixel_contrast_violations(
    report: &mut A11yReport,
    snapshot: &PageSnapshot,
    frame: &RenderedFrame,
    wcag: WcagLevel,
) {
    let min_ratio = match wcag {
        WcagLevel::Aa => 4.5_f64,
        WcagLevel::Aaa => 7.0_f64,
    };
    let generation = snapshot.generation;
    let w = frame.width as usize;
    let h = frame.height as usize;
    if w == 0 || h == 0 || frame.rgba.len() < w * h * 4 {
        return;
    }

    for node in &snapshot.nodes {
        if node.states.contains(&NodeState::Hidden) || node.text.trim().is_empty() {
            continue;
        }
        if !matches!(
            node.role.as_str(),
            "button" | "link" | "heading" | "textbox" | "checkbox" | "radio"
        ) {
            continue;
        }
        let Some(rect) = node.rect else {
            continue;
        };
        if rect.width < 4.0 || rect.height < 4.0 {
            continue;
        }
        let inset = if rect.width >= 12.0 && rect.height >= 12.0 {
            3.0
        } else {
            1.0
        };
        let x0 = ((rect.x + inset).max(0.0) as usize).min(w.saturating_sub(1));
        let y0 = ((rect.y + inset).max(0.0) as usize).min(h.saturating_sub(1));
        let x1 = ((rect.x + rect.width - inset).floor().max(0.0) as usize).min(w);
        let y1 = ((rect.y + rect.height - inset).floor().max(0.0) as usize).min(h);
        if x1 <= x0 || y1 <= y0 {
            continue;
        }

        let mut min_lum = 1.0_f64;
        let mut max_lum = 0.0_f64;
        let step_x = ((x1 - x0) / 48).max(1);
        let step_y = ((y1 - y0) / 24).max(1);
        let mut samples = 0usize;
        for y in (y0..y1).step_by(step_y) {
            for x in (x0..x1).step_by(step_x) {
                let idx = (y * w + x) * 4;
                let lum = relative_luminance(
                    frame.rgba[idx],
                    frame.rgba[idx + 1],
                    frame.rgba[idx + 2],
                );
                if lum < min_lum {
                    min_lum = lum;
                }
                if lum > max_lum {
                    max_lum = lum;
                }
                samples += 1;
            }
        }
        if samples < 4 {
            continue;
        }
        // Only flag when two distinct foreground/background tones exist (avoids flagging solid empty boxes)
        let ratio = (max_lum + 0.05) / (min_lum + 0.05);
        if ratio > 1.02 && ratio < min_ratio {
            report.violations.push(A11yViolation {
                rule: "color-contrast".into(),
                severity: A11ySeverity::Serious,
                wcag: match wcag {
                    WcagLevel::Aa => "1.4.3 AA".into(),
                    WcagLevel::Aaa => "1.4.6 AAA".into(),
                },
                target: Some(SnapshotRef::new(generation, node.id)),
                tag: Some(node.tag.clone()),
                message: format!(
                    "rendered pixel contrast ratio is {ratio:.2}:1 (minimum {min_ratio:.1}:1)"
                ),
            });
        }
    }
    report.violation_count = report.violations.len();
}

fn relative_luminance(r: u8, g: u8, b: u8) -> f64 {
    fn channel(v: u8) -> f64 {
        let s = f64::from(v) / 255.0;
        if s <= 0.03928 {
            s / 12.92
        } else {
            ((s + 0.055) / 1.055).powf(2.4)
        }
    }
    0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b)
}

/// Engine-agnostic structured region extraction from a [`PageSnapshot`] and [`SemanticGraph`].
pub(crate) fn extract_snapshot_region(
    snap: &PageSnapshot,
    graph: &SemanticGraph,
    region: RegionId,
    format: ExtractFormat,
) -> IpcResponse {
    let Some(entry) = graph.region_entry(region) else {
        return IpcResponse::Error {
            diagnostic: ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("unknown region {region}"),
                target: None,
                blocking_ref: None,
                suggested_ref: None,
            },
        };
    };
    let root_id = entry.raw_node_id;
    let by_id: std::collections::HashMap<u64, _> = snap.nodes.iter().map(|n| (n.id, n)).collect();
    let root_text = by_id
        .get(&root_id)
        .map(|n| n.text.clone())
        .unwrap_or_default();

    match format {
        ExtractFormat::Md => IpcResponse::Text { content: root_text },
        ExtractFormat::Json | ExtractFormat::Table => {
            if entry.summary.kind == RegionKind::Table {
                let mut children: std::collections::HashMap<u64, Vec<u64>> =
                    std::collections::HashMap::new();
                for n in &snap.nodes {
                    if let Some(p) = n.parent_id {
                        children.entry(p).or_default().push(n.id);
                    }
                }
                let mut headers = Vec::new();
                let mut rows = Vec::new();
                let mut stack = vec![root_id];
                while let Some(id) = stack.pop() {
                    if let Some(n) = by_id.get(&id)
                        && n.tag == "tr"
                    {
                        let cells: Vec<String> = children
                            .get(&id)
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|cid| by_id.get(&cid))
                            .filter(|c| c.tag == "td" || c.tag == "th")
                            .map(|c| c.text.clone())
                            .collect();
                        let is_header = children.get(&id).is_some_and(|cs| {
                            cs.iter()
                                .all(|c| by_id.get(c).is_some_and(|x| x.tag == "th"))
                        });
                        if is_header && headers.is_empty() {
                            headers = cells;
                        } else if !cells.is_empty() {
                            rows.push(cells);
                        }
                        continue;
                    }
                    if let Some(cs) = children.get(&id) {
                        for &c in cs.iter().rev() {
                            stack.push(c);
                        }
                    }
                }
                IpcResponse::Json {
                    value: json!({ "headers": headers, "rows": rows }),
                }
            } else {
                IpcResponse::Json {
                    value: json!({
                        "region": entry.summary,
                        "text": root_text,
                        "nodes": entry.nodes,
                    }),
                }
            }
        }
    }
}
