//! Unified cross-engine inspection, semantic queries, audits, assertions, and diagnostics.

use super::diag;
use crate::assertions::{evaluate_assert_with_extras, evaluate_get_prop, evaluate_is_state};
use crate::crawl::enrich_links_report_with_cookies;
use crate::engine_tab::EngineTab;
use crate::page_audit::{
    append_pixel_contrast_violations, diff_memory, read_page_response, run_find_with_adaptive,
    run_security_audit,
};
use crate::session_state::Session;
use farsite_proto::{
    ActionDiagnostic, AssertOp, CoverageOp, DiagnosticCode, EngineKind, FrameOp, GetProp, IpcCommand, IpcRequest, IpcResponse,
    PageSnapshot, SnapshotRef,
};
use farsite_semantic::{
    MASKED_PLACEHOLDER, LiveUiProbe, SemanticGraph, SemanticOptions, audit_snapshot, audit_ui, diff_a11y_reports,
    extract_links_from_snapshot, extract_region, extract_with_schema, find_targets_strict, TextMatcher,
};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::time::Instant;

pub(super) async fn dispatch_inspect_cmd(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    sem_opts: SemanticOptions,
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Map => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if let Err(diagnostic) = tab.refresh_snapshot_if_changed(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let scoped = match frame_scoped_graph(tab.snapshot(), sem_opts, req.options.frame) {
                Ok(g) => g,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let graph = scoped.as_ref().map(|(_, g)| g).unwrap_or_else(|| tab.graph());
            let map = graph.region_map();
            let pairs: Vec<_> = graph
                .regions()
                .iter()
                .map(|r| (r.summary.clone(), r.nodes.clone()))
                .collect();
            let _ = session.region_cache.update_and_diff(&pairs);
            Some(IpcResponse::Map(map))
        }
        IpcCommand::Zoom { region } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if let Err(diagnostic) = tab.refresh_snapshot_if_changed(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let scoped = match frame_scoped_graph(tab.snapshot(), sem_opts, req.options.frame) {
                Ok(g) => g,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let graph = scoped.as_ref().map(|(_, g)| g).unwrap_or_else(|| tab.graph());
            Some(match graph.zoom(*region) {
                Some(view) => IpcResponse::Zoom(view),
                None => IpcResponse::Error {
                    diagnostic: diag(
                        DiagnosticCode::Detached,
                        format!("region {region} not found in current generation"),
                    ),
                },
            })
        }
        IpcCommand::Find(query) => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if let Err(diagnostic) = tab.refresh_snapshot_if_changed(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let snap = tab.snapshot();
            let mut query = query.clone();
            query.frame_id = req.options.frame.or(query.frame_id);
            let hits = match find_targets_strict(&snap, tab.graph(), &query) {
                Ok(hits) => hits,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let allow_heal = !query.strict && query.nth.is_none() && !query.exact
                && query.has_text.is_none() && query.has_not_text.is_none()
                && query.visible_only.is_none() && query.level.is_none()
                && query.checked.is_none() && query.pressed.is_none()
                && query.expanded.is_none() && query.disabled.is_none();
            let value = if query.adaptive_key.is_some() && (allow_heal || !hits.is_empty()) {
                run_find_with_adaptive(&snap, tab.graph(), &query)
            } else {
                json!({
                    "query": query.query,
                    "generation": snap.generation,
                    "hits": hits,
                    "adaptive_key": query.adaptive_key,
                    "adaptive_saved": false,
                    "adaptive_healed": false,
                })
            };
            Some(IpcResponse::Json { value })
        }
        IpcCommand::FindSelector {
            selector,
            xpath,
            limit,
            pierce_shadow,
        } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if engine == EngineKind::Webkit
                && let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await
            {
                return Some(IpcResponse::Error { diagnostic });
            }
            Some(
                match tab
                    .find_by_selector(selector, *xpath, *limit, req.options.frame, *pierce_shadow)
                    .await
                {
                    Ok(mut value) => {
                        if sem_opts.mask_untrusted
                            && let Some(hits) = value["hits"].as_array_mut()
                        {
                            let snap = masked_snapshot(tab.snapshot(), sem_opts);
                            for hit in hits {
                                let target = hit["ref"]
                                    .as_str()
                                    .and_then(|r| r.parse::<SnapshotRef>().ok());
                                if target.is_none_or(|r| target_masked(&snap, r)) {
                                    hit["text"] = json!(MASKED_PLACEHOLDER);
                                    hit["name"] = json!(MASKED_PLACEHOLDER);
                                }
                            }
                        }
                        IpcResponse::Json { value }
                    }
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::Frames => {
            let tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            let eng = tab.engine_name();
            let mut frames = vec![json!({
                "frame_id": 0,
                "url": snap.url,
                "name": "main",
                "is_main": true,
            })];
            for f in &snap.frames {
                if f.frame_id == 0 {
                    continue;
                }
                frames.push(json!({
                    "frame_id": f.frame_id,
                    "parent_frame_id": f.parent_frame_id,
                    "url": f.url,
                    "is_main": false,
                    "offset_x": f.offset_x,
                    "offset_y": f.offset_y,
                }));
            }
            Some(IpcResponse::Json {
                value: json!({ "engine": eng, "frames": frames }),
            })
        }
        IpcCommand::Frame { op } => Some(match op {
            FrameOp::Main => {
                if let Ok(tab) = EngineTab::from_session(session, engine) {
                    let (id, epoch) = (tab.tab_id(), tab.snapshot().doc_epoch);
                    session.set_active_frame_for_tab(id, epoch, 0);
                }
                IpcResponse::Json {
                    value: json!({ "frame_id": 0, "is_main": true }),
                }
            }
            FrameOp::Current => {
                let active = EngineTab::from_session(session, engine).ok()
                    .map(|tab| (tab.tab_id(), tab.snapshot().doc_epoch));
                let frame_id = active.and_then(|(id, epoch)| session.active_frame_for_tab(id, epoch)).unwrap_or(0);
                IpcResponse::Json { value: json!({"frame_id": frame_id, "is_main": frame_id == 0}) }
            }
            FrameOp::Switch { frame_id } => {
                if *frame_id == 0 {
                    if let Ok(tab) = EngineTab::from_session(session, engine) {
                        let (id, epoch) = (tab.tab_id(), tab.snapshot().doc_epoch);
                        session.set_active_frame_for_tab(id, epoch, 0);
                    }
                    IpcResponse::Json {
                        value: json!({ "frame_id": 0, "is_main": true }),
                    }
                } else {
                    let owner = EngineTab::from_session(session, engine).ok()
                        .filter(|tab| tab.snapshot().frames.iter().any(|f| f.frame_id == *frame_id))
                        .map(|tab| (tab.tab_id(), tab.snapshot().doc_epoch));
                    if let Some((tab_id, epoch)) = owner {
                        session.set_active_frame_for_tab(tab_id, epoch, *frame_id);
                        IpcResponse::Json {
                            value: json!({ "frame_id": frame_id, "is_main": false }),
                        }
                    } else {
                        IpcResponse::Error {
                            diagnostic: diag(
                                DiagnosticCode::Detached,
                                format!("frame {frame_id} not found"),
                            ),
                        }
                    }
                }
            }
        }),
        IpcCommand::Get { prop, target } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let before = tab.snapshot();
            if target.is_some_and(|r| !r.matches_snapshot(&before)) {
                return Some(IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::StaleRef, "stale get target"),
                });
            }
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let snap = tab.snapshot();
            if target.is_some() && (before.tab_id != snap.tab_id || before.doc_epoch != snap.doc_epoch) {
                return Some(IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::StaleRef, "get target document changed"),
                });
            }
            let target = target.map(|r| snap.node_ref(r.node_id));
            let snap = if sem_opts.mask_untrusted {
                masked_snapshot(snap, sem_opts)
            } else {
                snap
            };
            if sem_opts.mask_untrusted
                && !matches!(prop, GetProp::Box)
                && target.is_some_and(|r| target_masked(&snap, r))
            {
                return Some(IpcResponse::Json {
                    value: json!({ "prop": prop, "target": target, "value": MASKED_PLACEHOLDER }),
                });
            }
            let (extra_html, extra_styles) = if let Some(tref) = target
                && matches!(prop, GetProp::Html | GetProp::Styles)
            {
                match tab
                    .inspect_node(
                        tref,
                        matches!(prop, GetProp::Styles),
                        matches!(prop, GetProp::Html),
                        false,
                    )
                    .await
                {
                    Ok(v) => (
                        v["html"]
                            .as_str()
                            .or_else(|| v["outer_html"].as_str())
                            .map(ToString::to_string),
                        v.get("styles").cloned(),
                    ),
                    Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
                }
            } else {
                (None, None)
            };
            let masked_graph = sem_opts
                .mask_untrusted
                .then(|| SemanticGraph::from_snapshot(&snap, sem_opts));
            let graph = masked_graph.as_ref().unwrap_or_else(|| tab.graph());
            Some(
                match evaluate_get_prop(prop, target, &snap, graph, extra_html, extra_styles) {
                    Ok(value) => IpcResponse::Json { value },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::Is { state, target } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let before = tab.snapshot();
            if !target.matches_snapshot(&before) || req.options.frame.is_some_and(|frame| frame != farsite_runtime::split_frame_node_id(target.node_id).0) {
                return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::StaleRef, "stale is target") });
            }
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let snap = tab.snapshot();
            if snap.tab_id != before.tab_id || snap.doc_epoch != before.doc_epoch {
                return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::StaleRef, "is target document changed") });
            }
            Some(IpcResponse::Json {
                value: evaluate_is_state(*state, snap.node_ref(target.node_id), &snap),
            })
        }
        IpcCommand::Vitals => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.vitals().await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Read { format } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if sem_opts.mask_untrusted
                && let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await
            {
                return Some(IpcResponse::Error { diagnostic });
            }
            let snap = if sem_opts.mask_untrusted {
                masked_snapshot(tab.snapshot(), sem_opts)
            } else {
                tab.snapshot()
            };
            Some(read_page_response(&snap, *format))
        }
        IpcCommand::Links {
            same_origin,
            check_broken,
            include_sitemap,
        } => {
            let (url, links, cookies) = match EngineTab::from_session(session, engine) {
                Ok(mut tab) => {
                    let snap = tab.snapshot();
                    let links = extract_links_from_snapshot(&snap, *same_origin);
                    let mut cookies = HashMap::new();
                    if *check_broken {
                        for link in &links {
                            if !cookies.contains_key(&link.href) && url::Url::parse(&link.href).is_ok_and(|url| matches!(url.scheme(), "http" | "https")) {
                                match tab.cookies_for_url(&link.href).await {
                                    Ok(pairs) => { cookies.insert(link.href.clone(), pairs); }
                                    Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
                                }
                            }
                        }
                    }
                    (snap.url, links, cookies)
                }
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let net = session.net.clone();
            Some(IpcResponse::Json {
                value: enrich_links_report_with_cookies(&net, &url, links, *check_broken, *include_sitemap, &cookies)
                    .await,
            })
        }
        IpcCommand::AuditSecurity => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            let (exchanges, cookies) = tab.security_inputs().await;
            Some(IpcResponse::Json {
                value: run_security_audit(&snap.url, &snap, &exchanges, &cookies),
            })
        }
        IpcCommand::AuditUi { check_contrast } => {
            let mut tab = match EngineTab::from_session(session, engine) { Ok(t) => t, Err(d) => return Some(IpcResponse::Error { diagnostic: d }) };
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await { return Some(IpcResponse::Error { diagnostic }); }
            let expression = r#"JSON.stringify((()=>{const box=e=>{const r=e.getBoundingClientRect();return{x:r.x,y:r.y,width:r.width,height:r.height}},visible=e=>e.getClientRects().length&&getComputedStyle(e).visibility!=='hidden'&&getComputedStyle(e).display!=='none';const all=[...document.querySelectorAll('body *')];return{scroll_width:document.documentElement.scrollWidth,viewport_width:innerWidth,clipped:all.filter(e=>visible(e)&&e.textContent.trim()&&(e.scrollWidth>e.clientWidth+1||e.scrollHeight>e.clientHeight+1)).slice(0,100).map(box),broken_images:[...document.images].filter(i=>!i.complete||i.naturalWidth===0).slice(0,100).map(box),failed_fonts:[...document.fonts].filter(f=>f.status==='error').map(f=>f.family)}})())"#;
            let raw = match tab.eval_js(expression, None, Duration::from_millis(500)).await { Ok(value) => value, Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }) };
            let probe: LiveUiProbe = match serde_json::from_str(&raw) { Ok(probe) => probe, Err(e) => return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::Detached, format!("invalid UI probe: {e}")) }) };
            let snapshot = tab.snapshot();
            let report = audit_ui(&snapshot, tab.graph(), &probe, *check_contrast);
            Some(IpcResponse::Json { value: serde_json::to_value(report).unwrap_or_default() })
        }
        IpcCommand::Memory {
            set_baseline,
            diff_baseline,
        } => {
            let cur = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                match tab.memory_snapshot().await {
                    Ok(m) => m,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                }
            };
            let diff = if *diff_baseline {
                session
                    .memory_baseline
                    .as_ref()
                    .map(|b| diff_memory(b, &cur))
            } else {
                None
            };
            if *set_baseline {
                session.memory_baseline = Some(cur.clone());
            }
            Some(IpcResponse::Json {
                value: json!({
                    "memory": cur,
                    "baseline_set": set_baseline,
                    "diff": diff,
                }),
            })
        }
        IpcCommand::Assert { op, timeout_ms } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(dispatch_assert(&mut tab, op, timeout_ms.or(req.options.timeout_ms), sem_opts).await)
        }
        IpcCommand::A11y(opts) => {
            let mut report = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                let snap = tab.snapshot();
                let mut rep = audit_snapshot(&snap, opts.wcag);
                if opts.check_pixels {
                    match tab.capture_frame(false, None).await {
                        Ok(frame) if frame.width > 0 && frame.height > 0
                            && frame.rgba.len() == (frame.width as usize).saturating_mul(frame.height as usize).saturating_mul(4) => {
                            append_pixel_contrast_violations(&mut rep, &snap, &frame, opts.wcag);
                        }
                        Ok(_) => return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::Detached, "invalid pixel-check screenshot") }),
                        Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
                    }
                }
                if opts.check_keyboard {
                    rep.violations
                        .extend(farsite_semantic::audit_keyboard_navigation(&snap));
                }
                rep.violation_count = rep.violations.len();
                rep
            };
            let diff = if opts.diff {
                session
                    .last_a11y
                    .as_ref()
                    .map(|prev| diff_a11y_reports(prev, &report))
            } else {
                None
            };
            session.last_a11y = Some(report.clone());
            if let Some(d) = diff {
                return Some(IpcResponse::Json {
                    value: json!({
                        "report": report,
                        "diff": d,
                    }),
                });
            }
            report.violation_count = report.violations.len();
            Some(IpcResponse::Json {
                value: serde_json::to_value(report).unwrap_or_default(),
            })
        }
        IpcCommand::Extract {
            region,
            format,
            schema,
            out,
        } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if sem_opts.mask_untrusted
                && let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await
            {
                return Some(IpcResponse::Error { diagnostic });
            }
            let base_snap = if sem_opts.mask_untrusted {
                masked_snapshot(tab.snapshot(), sem_opts)
            } else {
                tab.snapshot()
            };
            let scoped = match frame_scoped_graph(base_snap.clone(), sem_opts, req.options.frame) {
                Ok(g) => g,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let masked_graph = (scoped.is_none() && sem_opts.mask_untrusted)
                .then(|| SemanticGraph::from_snapshot(&base_snap, sem_opts));
            let (snap, graph) = match (&scoped, &masked_graph) {
                (Some((s, g)), _) => (s, g),
                (None, Some(g)) => (&base_snap, g),
                (None, None) => (&base_snap, tab.graph()),
            };
            let response = if let Some(schema_json) = schema {
                match extract_with_schema(snap, graph, *region, schema_json) {
                    Ok(report) => IpcResponse::Json {
                        value: serde_json::to_value(report).unwrap_or_default(),
                    },
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::Detached, e),
                    },
                }
            } else {
                extract_region(snap, graph, *region, *format)
            };
            if matches!(response, IpcResponse::Error { .. }) {
                return Some(response);
            }
            let export_format = match format {
                farsite_proto::ExtractFormat::Csv => farsite_proto::ExportFormat::Csv,
                farsite_proto::ExtractFormat::Jsonl => farsite_proto::ExportFormat::Jsonl,
                farsite_proto::ExtractFormat::Json => farsite_proto::ExportFormat::Json,
                _ => farsite_proto::ExportFormat::Auto,
            };
            if out.is_none()
                && !matches!(format, farsite_proto::ExtractFormat::Csv | farsite_proto::ExtractFormat::Jsonl)
            {
                return Some(response);
            }
            let rows_from_value = |value: &Value| -> Vec<Value> {
                if let (Some(headers), Some(table_rows)) = (value["headers"].as_array(), value["rows"].as_array()) {
                    return table_rows.iter().map(|row| {
                        let mut object = serde_json::Map::new();
                        if let Some(cells) = row.as_array() {
                            for (header, cell) in headers.iter().zip(cells) {
                                if let Some(header) = header.as_str() { object.insert(header.to_owned(), cell.clone()); }
                            }
                        }
                        Value::Object(object)
                    }).collect();
                }
                if let Some(data) = value.get("data") {
                    return match data { Value::Array(rows) => rows.clone(), Value::Object(_) => vec![data.clone()], _ => vec![json!({"value": data})] };
                }
                if let Some(text) = value.get("text").and_then(Value::as_str) {
                    return text.lines().map(|line| json!({"text": line})).collect();
                }
                match value { Value::Array(rows) => rows.clone(), Value::Object(_) => vec![value.clone()], _ => vec![json!({"value": value})] }
            };
            let rows = match &response {
                IpcResponse::Json { value } => rows_from_value(value),
                IpcResponse::Text { content } => content.lines().map(|line| json!({"text": line})).collect(),
                _ => Vec::new(),
            };
            if let Some(path) = out {
                let format = crate::export::infer_export_format(path, Some(export_format));
                return Some(match crate::export::write_rows_export(path, &rows, format, schema.as_deref()) {
                    Ok(value) => IpcResponse::Json { value },
                    Err(diagnostic) => IpcResponse::Error { diagnostic },
                });
            }
            Some(match crate::export::serialize_rows(&rows, export_format) {
                Ok(content) => IpcResponse::Text { content },
                Err(message) => IpcResponse::Error { diagnostic: diag(DiagnosticCode::InvalidQuery, message) },
            })
        }
        IpcCommand::DomInspect {
            target,
            styles,
            html,
            listeners,
        } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let mut target = *target;
            if sem_opts.mask_untrusted {
                let before = tab.snapshot();
                if !target.matches_snapshot(&before) {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(
                            DiagnosticCode::StaleRef,
                            "stale masked inspection target",
                        ),
                    });
                }
                if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                    return Some(IpcResponse::Error { diagnostic });
                }
                let snap = masked_snapshot(tab.snapshot(), sem_opts);
                if snap.tab_id != before.tab_id || snap.doc_epoch != before.doc_epoch {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::StaleRef, "inspection target document changed"),
                    });
                }
                target = snap.node_ref(target.node_id);
                if target_masked(&snap, target) {
                    return Some(IpcResponse::Json {
                        value: json!({ "ref": target, "text": MASKED_PLACEHOLDER,
                            "name": MASKED_PLACEHOLDER, "outer_html": MASKED_PLACEHOLDER }),
                    });
                }
            }
            Some(
                match tab.inspect_node(target, *styles, *html, *listeners).await {
                    Ok(value) => IpcResponse::Json { value },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::Perf => {
            let sid = session.id.clone();
            let est_mem = session.estimated_mem_bytes();

            let tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(IpcResponse::Json {
                value: tab.perf_metrics(&sid, est_mem),
            })
        }
        IpcCommand::Tail {
            console,
            network,
            errors,
            duration_ms,
            limit,
        } => {
            let (console, network, errors) = if !console && !network && !errors {
                (true, true, true)
            } else {
                (*console, *network, *errors)
            };
            let duration = duration_ms.unwrap_or(1_000).min(15_000);
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let baseline = tab.diagnostics().await;
            let baseline_network = tab.network_history_json(false).await;
            let mut console_seen = if duration == 0 {
                0
            } else {
                baseline["console"].as_array().map_or(0, Vec::len)
            };
            let mut errors_seen = if duration == 0 {
                0
            } else {
                baseline["js_errors"].as_array().map_or(0, Vec::len)
            };
            let mut network_seen = if duration == 0 {
                0
            } else {
                baseline_network.len()
            };
            let mut events = Vec::new();
            let errors_only = errors && !console && !network;
            let mut collect = |diagnostics: Value, requests: Vec<Value>| {
                let logs = diagnostics["console"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let js_errors = diagnostics["js_errors"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let requests_start = network_seen.min(requests.len());
                for entry in logs.iter().skip(console_seen) {
                    if (console || errors_only) && (!errors_only || entry["level"] == "error") {
                        events.push(json!({"type": "console", "event": entry}));
                    }
                }
                for entry in js_errors.iter().skip(errors_seen) {
                    if errors {
                        events.push(json!({"type": "js_error", "event": entry}));
                    }
                }
                for entry in requests.iter().skip(requests_start) {
                    let failed = entry["failed"] == true
                        || entry["status"].as_u64().is_some_and(|status| status >= 400);
                    if (network || errors_only) && (!errors_only || failed) {
                        events.push(json!({"type": "network", "event": entry}));
                    }
                }
                console_seen = logs.len();
                errors_seen = js_errors.len();
                network_seen = requests.len();
            };
            if duration == 0 {
                let mut diagnostics = baseline;
                if let Some(logs) = diagnostics["console"].as_array_mut() {
                    logs.reverse();
                }
                if let Some(errors) = diagnostics["js_errors"].as_array_mut() {
                    errors.reverse();
                }
                let mut requests = baseline_network;
                requests.reverse();
                collect(diagnostics, requests);
            } else {
                let deadline = Instant::now() + Duration::from_millis(duration);
                loop {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    collect(
                        tab.diagnostics().await,
                        tab.network_history_json(false).await,
                    );
                    if Instant::now() >= deadline {
                        break;
                    }
                }
            }
            let filters = json!({"console": console, "network": network, "errors": errors});
            events.truncate(limit.unwrap_or(100));
            let count = events.len();
            Some(IpcResponse::Json {
                value: json!({
                    "events": events, "count": count, "duration_ms": duration, "filters": filters,
                }),
            })
        }
        IpcCommand::Diag => {
            let net = session.net.clone();
            match EngineTab::from_session(session, engine) {
                Ok(mut tab) => Some(IpcResponse::Json {
                    value: tab.diagnostics().await,
                }),
                Err(_) => {
                    let failed: Vec<Value> = net
                        .failed_requests()
                        .into_iter()
                        .map(|e| json!({ "id": e.id, "url": e.final_url, "status": e.status }))
                        .collect();
                    Some(IpcResponse::Json {
                        value: json!({
                            "console": [],
                            "js_errors": [],
                            "failed_requests": failed,
                        }),
                    })
                }
            }
        }
        IpcCommand::Scene { target, limit } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            let (frame, local_id) = if let Some(target) = target {
                let (frame, local_id) = farsite_runtime::split_frame_node_id(target.node_id);
                if !target.matches_snapshot(&snap) || !snap.nodes.iter().any(|node| node.id == target.node_id && node.frame_id == frame)
                    || req.options.frame.is_some_and(|selected| selected != frame)
                {
                    return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::StaleRef, "stale scene target") });
                }
                (frame, local_id)
            } else {
                (req.options.frame.unwrap_or(0), 0)
            };
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let live = tab.snapshot();
            if target.is_some_and(|target| live.tab_id != snap.tab_id || live.doc_epoch != snap.doc_epoch
                || !live.nodes.iter().any(|node| node.id == target.node_id && node.frame_id == frame)) {
                return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::StaleRef, "scene target document changed") });
            }
            let eng_name = tab.engine_name();
            let expr = format!(r#"(() => {{
                const target = {local_id} ? globalThis.__farsiteResolveElement({local_id}) : null;
                if ({local_id} && !target?.isConnected) throw new Error("scene target detached");
                if (typeof globalThis.__farsiteScene === "function") {{
                    const result = globalThis.__farsiteScene(target);
                    if (!result || !Array.isArray(result.nodes)) throw new Error("malformed custom scene");
                    return JSON.stringify({{adapter: result.engine || result.adapter || "custom",
                        count: result.nodes.length, nodes: result.nodes.slice(0, Math.max(1, Math.min(200, {limit} || 64)))}});
                }}
                return globalThis.__farsiteInspectScene({local_id}, {limit});
            }})()"#);
            let out = tab.eval_js(&expr, Some(frame), Duration::from_millis(2000)).await.and_then(|raw| {
                let mut value: Value = serde_json::from_str(&raw)
                    .map_err(|error| diag(DiagnosticCode::Detached, format!("invalid scene result: {error}")))?;
                if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
                    return Err(diag(DiagnosticCode::Detached, format!("scene adapter failed: {error}")));
                }
                let valid_nodes = value["nodes"].as_array().is_some_and(|nodes| {
                    nodes.iter().all(Value::is_object)
                        && value["count"].as_u64().is_some_and(|count| count >= nodes.len() as u64)
                });
                if value["adapter"].as_str().is_none() || !valid_nodes {
                    return Err(diag(DiagnosticCode::Detached, "malformed scene adapter result"));
                }
                value["engine"] = json!(eng_name);
                Ok(value)
            });
            Some(match out {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Coverage { op } => Some(match op {
            CoverageOp::Start { js, css } => {
                if engine != EngineKind::Chrome {
                    return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::Detached, "coverage requires Chrome") });
                }
                let result = match EngineTab::from_session(session, engine) {
                    Ok(mut tab) => tab.coverage_start(*js, *css).await,
                    Err(diagnostic) => Err(diagnostic),
                };
                match result {
                    Ok(()) => {
                        session.coverage_active = true;
                        session.coverage_modes = (*js, *css);
                        IpcResponse::Json {
                            value: json!({"coverage": "started", "engine": "chrome", "js": js, "css": css}),
                        }
                    }
                    Err(diagnostic) => IpcResponse::Error { diagnostic },
                }
            }
            CoverageOp::Stop => {
                if !session.coverage_active {
                    return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::Detached, "coverage is not active") });
                }
                let (js, css) = session.coverage_modes;
                let result = match EngineTab::from_session(session, engine) {
                    Ok(mut tab) => tab.coverage_stop_modes(js, css).await,
                    Err(diagnostic) => Err(diagnostic),
                };
                match result {
                    Ok(value) => {
                        session.coverage_active = false;
                        session.coverage_modes = (false, false);
                        IpcResponse::Json { value }
                    }
                    Err(diagnostic) => IpcResponse::Error { diagnostic },
                }
            }
        }),
        _ => None,
    }
}

/// Redact both untrusted nodes and aggregate text on their ancestors. The semantic graph
/// also detects suspicious accessible labels, which need the same treatment in raw views.
pub(super) fn masked_snapshot(mut snap: PageSnapshot, options: SemanticOptions) -> PageSnapshot {
    let graph = SemanticGraph::from_snapshot(&snap, options);
    let mut masked: HashSet<u64> = snap
        .nodes
        .iter()
        .filter(|n| n.untrusted_content)
        .map(|n| n.id)
        .collect();
    masked.extend(
        graph
            .regions()
            .iter()
            .flat_map(|r| &r.nodes)
            .filter(|n| n.name.as_deref() == Some(MASKED_PLACEHOLDER))
            .map(|n| n.r#ref.node_id),
    );
    let parents: HashMap<_, _> = snap.nodes.iter().map(|n| (n.id, n.parent_id)).collect();
    for id in masked.clone() {
        let mut parent = parents.get(&id).copied().flatten();
        while let Some(id) = parent {
            if !masked.insert(id) {
                break;
            }
            parent = parents.get(&id).copied().flatten();
        }
    }
    for node in &mut snap.nodes {
        if masked.contains(&node.id) {
            node.text = MASKED_PLACEHOLDER.into();
            node.name = Some(MASKED_PLACEHOLDER.into());
            node.value = node.value.as_ref().map(|_| MASKED_PLACEHOLDER.into());
            for aria in [
                &mut node.aria_controls, &mut node.aria_owns, &mut node.aria_activedescendant,
                &mut node.aria_describedby, &mut node.aria_errormessage,
            ] {
                if aria.is_some() {
                    *aria = Some(MASKED_PLACEHOLDER.into());
                }
            }
            for (key, value) in &mut node.attrs {
                if !matches!(
                    key.as_str(),
                    "role" | "aria-modal" | "contenteditable" | "type"
                ) {
                    *value = MASKED_PLACEHOLDER.into();
                }
            }
        }
    }
    snap
}

fn target_masked(snap: &PageSnapshot, target: SnapshotRef) -> bool {
    snap.nodes
        .iter()
        .find(|n| n.id == target.node_id)
        .is_none_or(|n| n.text == MASKED_PLACEHOLDER)
}

/// Refresh only within the original document; a ref must never retarget after navigation.
async fn dispatch_assert(
    tab: &mut EngineTab<'_>,
    op: &AssertOp,
    timeout_ms: Option<u64>,
    sem_opts: SemanticOptions,
) -> IpcResponse {
    let before = tab.snapshot();
    let mut op = op.clone();
    if let Some(target) = assertion_ref(&mut op)
        && !target.matches_snapshot(&before)
    {
        return IpcResponse::Error {
            diagnostic: diag(DiagnosticCode::StaleRef, format!("stale assertion target {target}")),
        };
    }
    let deadline = timeout_ms.filter(|ms| *ms > 0)
        .map(|ms| Instant::now() + Duration::from_millis(ms));
    let mut last = None;
    loop {
        let attempt = async {
            tab.refresh_snapshot_checked(sem_opts).await?;
            let snapshot = tab.snapshot();
            if let Some(target) = assertion_ref(&mut op) {
                if snapshot.tab_id != before.tab_id || snapshot.doc_epoch != before.doc_epoch {
                    return Err(diag(DiagnosticCode::StaleRef, "assertion target document changed"));
                }
                *target = snapshot.node_ref(target.node_id);
            }
            evaluate_live_assert(tab, &op, &snapshot).await
        };
        let result = if let Some(deadline) = deadline {
            match tokio::time::timeout_at(deadline, attempt).await {
                Ok(result) => result,
                Err(_) => return last.unwrap_or_else(|| IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::SettleTimeout, "assertion timed out"),
                }),
            }
        } else {
            attempt.await
        };
        let response = match result {
            Ok(value) if value["passed"] == true => return IpcResponse::Json { value },
            Ok(value) => IpcResponse::Json { value },
            Err(diagnostic) if diagnostic.code == DiagnosticCode::Detached => {
                IpcResponse::Error { diagnostic }
            }
            Err(diagnostic) => return IpcResponse::Error { diagnostic },
        };
        let Some(deadline) = deadline else { return response; };
        if Instant::now() >= deadline {
            return response;
        }
        last = Some(response);
        tokio::time::sleep_until((Instant::now() + Duration::from_millis(50)).min(deadline)).await;
    }
}

fn assertion_ref(op: &mut AssertOp) -> Option<&mut SnapshotRef> {
    match op {
        AssertOp::Visible { target }
        | AssertOp::Value { target, .. }
        | AssertOp::AccessibleName { target, .. }
        | AssertOp::AccessibleDescription { target, .. }
        | AssertOp::Attr { target, .. }
        | AssertOp::Css { target, .. }
        | AssertOp::Class { target, .. }
        | AssertOp::Focused { target }
        | AssertOp::Editable { target }
        | AssertOp::Checked { target }
        | AssertOp::Enabled { target } => Some(target),
        AssertOp::Not { inner } => assertion_ref(inner),
        _ => None,
    }
}

async fn evaluate_live_assert(
    tab: &mut EngineTab<'_>,
    op: &AssertOp,
    snapshot: &PageSnapshot,
) -> Result<Value, ActionDiagnostic> {
    let mut inner = op;
    let mut negations = 0;
    while let AssertOp::Not { inner: next } = inner {
        inner = next;
        negations += 1;
    }
    let mut value = if let AssertOp::Value { target, expected } = inner {
        let node = snapshot.nodes.iter().find(|node| node.id == target.node_id)
            .ok_or_else(|| diag(DiagnosticCode::Detached, format!("ref {target} is detached")))?;
        let actual = if node.value.is_none() && matches!(node.tag.as_str(), "input" | "textarea" | "select") {
            let (frame, local) = farsite_runtime::split_frame_node_id(target.node_id);
            let expression = format!(
                "(() => {{const el = globalThis.__farsiteResolveElement({local}); if (!el?.isConnected) throw new Error('target detached'); return JSON.stringify(el.value === '' ? '' : el.type === 'password' ? '[REDACTED]' : el.value ?? null);}})()"
            );
            let raw = eval_in_target_frame(tab, frame, &expression).await?;
            serde_json::from_str::<Option<String>>(&raw)
                .map_err(|error| diag(DiagnosticCode::Detached, error.to_string()))?
        } else {
            node.value.clone()
        };
        let matcher = TextMatcher::new(expected).map_err(|message| diag(DiagnosticCode::InvalidQuery, message))?;
        json!({"passed": actual.as_deref().is_some_and(|value| matcher.matches(value)), "assert": "value", "target": target, "expected": expected, "actual": actual})
    } else if let AssertOp::Css { target, property, expected } = inner {
        let matcher = TextMatcher::new(expected)
            .map_err(|message| diag(DiagnosticCode::InvalidQuery, message))?;
        if !snapshot.nodes.iter().any(|node| node.id == target.node_id) {
            return Err(diag(DiagnosticCode::Detached, format!("ref {target} is detached")));
        }
        let (frame, local) = farsite_runtime::split_frame_node_id(target.node_id);
        let property_json = json!(property);
        let expression = format!(
            "(() => {{ const el = globalThis.__farsiteResolveElement({local}); return JSON.stringify(el?.isConnected ? getComputedStyle(el).getPropertyValue({property_json}) : null); }})()"
        );
        let raw = eval_in_target_frame(tab, frame, &expression).await?;
        let actual: Option<String> = serde_json::from_str(&raw)
            .map_err(|error| diag(DiagnosticCode::Detached, error.to_string()))?;
        let actual = actual.ok_or_else(|| diag(DiagnosticCode::Detached, format!("ref {target} is detached")))?;
        json!({
            "passed": matcher.matches(&actual),
            "assert": "css",
            "target": target,
            "property": property,
            "expected": expected,
            "actual": actual,
        })
    } else {
        let vitals = if matches!(inner, AssertOp::Vitals { .. }) {
            tab.vitals().await.ok()
        } else {
            None
        };
        let hits = if matches!(inner, AssertOp::RouteHits { .. }) {
            tab.route_hits(None).await
        } else {
            Default::default()
        };
        evaluate_assert_with_extras(inner, snapshot, tab.graph(), vitals.as_ref(), &hits)?
    };
    if negations > 0 {
        value["passed"] = json!((value["passed"] == true) ^ (negations % 2 == 1));
        value["negated"] = json!(true);
    }
    Ok(value)
}

/// WebKit's generic eval seam uses the main frame; its native frame API handles child refs.
pub(super) async fn eval_in_target_frame(
    tab: &mut EngineTab<'_>,
    frame: u64,
    expression: &str,
) -> Result<String, ActionDiagnostic> {
    match tab {
        EngineTab::WebKit(tab) => tab.eval_in_frame(frame, expression).await
            .map_err(|error| diag(DiagnosticCode::Detached, error.to_string())),
        _ => tab.eval_js(expression, Some(frame), Duration::from_millis(500)).await,
    }
}

fn frame_scoped_graph(
    mut snap: PageSnapshot,
    sem_opts: SemanticOptions,
    frame: Option<u64>,
) -> Result<Option<(PageSnapshot, SemanticGraph)>, ActionDiagnostic> {
    let Some(frame_id) = frame else {
        return Ok(None);
    };
    if frame_id != 0 && !snap.frames.iter().any(|f| f.frame_id == frame_id) {
        return Err(diag(
            DiagnosticCode::Detached,
            format!("frame {frame_id} not found"),
        ));
    }
    snap.nodes.retain(|node| node.frame_id == frame_id);
    let graph = SemanticGraph::from_snapshot(&snap, sem_opts);
    Ok(Some((snap, graph)))
}
