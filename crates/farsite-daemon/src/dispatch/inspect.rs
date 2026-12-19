//! Unified cross-engine inspection, semantic queries, audits, assertions, and diagnostics.

use super::{diag, engine_label};
use crate::assertions::{evaluate_assert_with_extras, evaluate_get_prop, evaluate_is_state};
use crate::crawl::enrich_links_report;
use crate::engine_tab::EngineTab;
use crate::page_audit::{
    append_pixel_contrast_violations, diff_memory, extract_snapshot_region, read_page_response,
    run_find_with_adaptive, run_security_audit,
};
use crate::session_state::Session;
use farsite_paint::PaintBackend;
use farsite_proto::{
    CoverageOp, DiagnosticCode, EngineKind, FrameOp, GetProp, IpcCommand, IpcRequest, IpcResponse,
};
use farsite_semantic::{
    ExtractedContent, SemanticOptions, audit_snapshot, diff_a11y_reports,
    extract_links_from_snapshot, extract_region, extract_with_schema,
};
use serde_json::{Value, json};

pub(super) async fn dispatch_inspect_cmd(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    sem_opts: SemanticOptions,
    paint_backend: PaintBackend,
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Map => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if sem_opts.mask_untrusted {
                tab.refresh_snapshot(sem_opts).await;
            }
            let map = tab.graph().region_map();
            let pairs: Vec<_> = tab
                .graph()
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
            if sem_opts.mask_untrusted {
                tab.refresh_snapshot(sem_opts).await;
            }
            Some(match tab.graph().zoom(*region) {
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
            if sem_opts.mask_untrusted {
                tab.refresh_snapshot(sem_opts).await;
            }
            let snap = tab.snapshot();
            let value = run_find_with_adaptive(&snap, tab.graph(), query);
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
            Some(
                match tab
                    .find_by_selector(selector, *xpath, *limit, req.options.frame, *pierce_shadow)
                    .await
                {
                    Ok(value) => IpcResponse::Json { value },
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
                session.active_frame = None;
                IpcResponse::Json {
                    value: json!({ "frame_id": 0, "is_main": true }),
                }
            }
            FrameOp::Current => IpcResponse::Json {
                value: json!({
                    "frame_id": session.active_frame.unwrap_or(0),
                    "is_main": session.active_frame.unwrap_or(0) == 0,
                }),
            },
            FrameOp::Switch { frame_id } => {
                if *frame_id == 0 {
                    session.active_frame = None;
                    IpcResponse::Json {
                        value: json!({ "frame_id": 0, "is_main": true }),
                    }
                } else {
                    let exists = EngineTab::from_session(session, engine).is_ok_and(|t| {
                        t.snapshot().frames.iter().any(|f| f.frame_id == *frame_id)
                    });
                    if exists {
                        session.active_frame = Some(*frame_id);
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
            let (extra_html, extra_styles) = if let Some(tref) = target
                && matches!(prop, GetProp::Html | GetProp::Styles)
            {
                match tab
                    .inspect_node(
                        *tref,
                        matches!(prop, GetProp::Styles),
                        matches!(prop, GetProp::Html),
                        false,
                    )
                    .await
                {
                    Ok(v) => (
                        v["outer_html"].as_str().map(ToString::to_string),
                        v.get("styles").cloned(),
                    ),
                    Err(_) => (None, None),
                }
            } else {
                (None, None)
            };
            let snap = tab.snapshot();
            Some(
                match evaluate_get_prop(prop, *target, &snap, tab.graph(), extra_html, extra_styles) {
                    Ok(value) => IpcResponse::Json { value },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::Is { state, target } => {
            let tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            Some(IpcResponse::Json {
                value: evaluate_is_state(*state, *target, &snap),
            })
        }
        IpcCommand::Vitals => {
            let net = session.net.clone();
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.vitals(&net).await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Read { format } => {
            let tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            Some(read_page_response(&snap, *format))
        }
        IpcCommand::Links {
            same_origin,
            check_broken,
            include_sitemap,
        } => {
            let (url, links) = match EngineTab::from_session(session, engine) {
                Ok(tab) => {
                    let snap = tab.snapshot();
                    let l = extract_links_from_snapshot(&snap, *same_origin);
                    (snap.url, l)
                }
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let net = session.net.clone();
            Some(IpcResponse::Json {
                value: enrich_links_report(&net, &url, links, *check_broken, *include_sitemap).await,
            })
        }
        IpcCommand::AuditSecurity => {
            let net = session.net.clone();
            let p_cookies = session.partitioned_cookies.clone();
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            let (exchanges, cookies) = tab.security_inputs(&net, &p_cookies).await;
            Some(IpcResponse::Json {
                value: run_security_audit(&snap.url, &snap, &exchanges, &cookies),
            })
        }
        IpcCommand::Memory {
            set_baseline,
            diff_baseline,
        } => {
            let est_mem = session.estimated_mem_bytes();
            let native_tabs = session.tabs.len() as u64;
            let cur = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                match tab.memory_snapshot(est_mem, native_tabs).await {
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
        IpcCommand::Assert { op } => {
            let net = session.net.clone();
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let vitals = tab.vitals(&net).await.ok();
            let hits = tab.route_hits(&net, None).await;
            let snap = tab.snapshot();
            Some(
                match evaluate_assert_with_extras(op, &snap, tab.graph(), vitals.as_ref(), &hits) {
                    Ok(value) => IpcResponse::Json { value },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::A11y(opts) => {
            let mut report = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                let snap = tab.snapshot();
                let mut rep = audit_snapshot(&snap, opts.wcag);
                if opts.check_pixels
                    && let Ok(frame) = tab.capture_frame(paint_backend, false, None).await
                {
                    append_pixel_contrast_violations(&mut rep, &snap, &frame, opts.wcag);
                }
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
        } => {
            let tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            if let Some(schema_json) = schema {
                return Some(
                    match extract_with_schema(&snap, tab.graph(), *region, schema_json) {
                        Ok(report) => IpcResponse::Json {
                            value: serde_json::to_value(report).unwrap_or_default(),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::Detached, e),
                        },
                    },
                );
            }
            Some(match tab {
                EngineTab::Native(t) => {
                    match extract_region(&t.doc.borrow(), &t.graph, *region, *format) {
                        Ok(ExtractedContent::Markdown(content)) => IpcResponse::Text { content },
                        Ok(ExtractedContent::Json(value)) => IpcResponse::Json { value },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::Detached, e.to_string()),
                        },
                    }
                }
                _ => extract_snapshot_region(&snap, tab.graph(), *region, *format),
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
            Some(
                match tab.inspect_node(*target, *styles, *html, *listeners).await {
                    Ok(value) => IpcResponse::Json { value },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::Perf => {
            let sid = session.id.clone();
            let est_mem = session.estimated_mem_bytes();
            let net = session.net.clone();
            let tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(IpcResponse::Json {
                value: tab.perf_metrics(&sid, est_mem, &net),
            })
        }
        IpcCommand::Diag => {
            let net = session.net.clone();
            match EngineTab::from_session(session, engine) {
                Ok(mut tab) => Some(IpcResponse::Json {
                    value: tab.diagnostics(&net).await,
                }),
                Err(_) if matches!(engine, EngineKind::Native | EngineKind::Auto) => {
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
                Err(d) => Some(IpcResponse::Error { diagnostic: d }),
            }
        }
        IpcCommand::Scene { target, limit } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let local_id = target
                .map(|t| farsite_runtime::split_frame_node_id(t.node_id).1)
                .unwrap_or(0);
            let out = match tab {
                EngineTab::Native(_) => {
                    let custom = tab
                        .eval_js(
                            "(typeof globalThis.__farsiteScene === 'function') ? JSON.stringify(globalThis.__farsiteScene()) : ''",
                            None,
                            std::time::Duration::from_millis(500),
                        )
                        .await
                        .ok()
                        .and_then(|raw| (!raw.is_empty()).then(|| serde_json::from_str::<Value>(&raw).ok()).flatten());
                    if let Some(custom_val) = custom {
                        let nodes = if custom_val.is_array() {
                            custom_val
                        } else if let Some(arr) = custom_val.get("nodes").or_else(|| custom_val.get("entities")) {
                            arr.clone()
                        } else {
                            json!([custom_val])
                        };
                        let count = nodes.as_array().map_or(0, Vec::len);
                        Ok(json!({ "adapter": "custom", "count": count, "nodes": nodes, "engine": "native" }))
                    } else {
                        let snap = tab.snapshot();
                        let nodes: Vec<Value> = snap
                            .nodes
                            .iter()
                            .filter(|n| {
                                matches!(
                                    n.tag.as_str(),
                                    "svg" | "rect" | "circle" | "ellipse" | "path" | "polygon" | "line" | "text" | "canvas"
                                )
                            })
                            .take(*limit)
                            .map(|n| {
                                json!({
                                    "id": n.id,
                                    "name": n.name.as_deref().filter(|s| !s.is_empty()).unwrap_or(&n.tag),
                                    "kind": n.tag,
                                    "rect": n.rect,
                                    "interactive": !n.listeners.is_empty(),
                                    "data": null,
                                })
                            })
                            .collect();
                        let adapter = if nodes.is_empty() { "none" } else { "svg" };
                        Ok(json!({ "adapter": adapter, "count": nodes.len(), "nodes": nodes, "engine": "native" }))
                    }
                }
                _ => {
                    let eng_name = tab.engine_name();
                    let expr = format!(
                        "globalThis.__farsiteInspectScene ? globalThis.__farsiteInspectScene({local_id}, {limit}) : JSON.stringify({{adapter:'none',count:0,nodes:[]}})"
                    );
                    tab.eval_js(&expr, None, std::time::Duration::from_millis(2000))
                        .await
                        .map(|raw| {
                            let mut v: Value = serde_json::from_str(&raw)
                                .unwrap_or_else(|_| json!({ "adapter": "none", "count": 0, "nodes": [] }));
                            v["engine"] = json!(eng_name);
                            v
                        })
                }
            };
            Some(match out {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Coverage { op } => Some(match op {
            CoverageOp::Start { js, css } => {
                session.coverage_active = true;
                match EngineTab::from_session(session, engine) {
                    Ok(mut tab) => match tab.coverage_start(*js, *css).await {
                        Ok(()) => IpcResponse::Json {
                            value: json!({
                                "coverage": "started",
                                "engine": tab.engine_name(),
                                "js": js,
                                "css": css,
                            }),
                        },
                        Err(d) => IpcResponse::Error { diagnostic: d },
                    },
                    Err(_) if !matches!(engine, EngineKind::Chrome) => IpcResponse::Json {
                        value: json!({
                            "coverage": "started",
                            "engine": engine_label(engine),
                            "js": js,
                            "css": css,
                        }),
                    },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                }
            }
            CoverageOp::Stop => {
                session.coverage_active = false;
                match EngineTab::from_session(session, engine) {
                    Ok(mut tab) => match tab.coverage_stop().await {
                        Ok(value) => IpcResponse::Json { value },
                        Err(d) => IpcResponse::Error { diagnostic: d },
                    },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                }
            }
        }),
        _ => None,
    }
}
