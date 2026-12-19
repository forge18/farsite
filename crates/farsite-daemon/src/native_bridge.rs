//! Bridge routing the 7 Native engine lifecycle commands (`Open`, `Tabs`, `Tab`,
//! `Checkpoint`, `Fork`, `Rewind`, `StorageStateLoad`) symmetrically with `chrome_bridge`,
//! `firefox_bridge`, and `webkit_bridge`.

use crate::checkpoint::{capture_checkpoint, instantiate_from_checkpoint, sync_session_storage};
use crate::chrome_bridge::{ChromeHost, handle_chrome_request};
use crate::native_tab::{Tab, create_native_tab};
use crate::profiles::ResolvedProfile;
use crate::session_state::Session;
use crate::widgets::clear_blocking_overlays;
use farsite_dom::SimDocument;
use farsite_js::{JsEngine, QuickJsEngine};
use farsite_paint::PaintBackend;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, IpcCommand, IpcRequest, IpcResponse, TabOp,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

#[allow(clippy::too_many_arguments)]
pub async fn handle_native_request(
    chrome_host: &mut ChromeHost,
    session: &mut Session,
    req: IpcRequest,
    default_viewport: (u32, u32),
    settle_timeout: Duration,
    paint_backend: PaintBackend,
    max_tabs: usize,
    max_mem: usize,
) -> IpcResponse {
        // Preload `--state <auth.json>` before opening if provided.
        if let Some(ref st_path) = req.options.state_path
            && let IpcCommand::Open { ref url, .. } = req.command
        {
            let norm = farsite_proto::normalize_os_path(st_path);
            if let Ok(raw) = std::fs::read_to_string(&norm)
                && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&raw)
            {
                if let Some(arr) = parsed.get("cookies").and_then(|v| v.as_array()) {
                    let origin_fallback = parsed.get("origin").and_then(|v| v.as_str()).unwrap_or(url);
                    for c in arr {
                        if let (Some(n), Some(v)) = (
                            c.get("name").and_then(|x| x.as_str()),
                            c.get("value").and_then(|x| x.as_str()),
                        ) {
                            let target_url = c.get("url").and_then(|x| x.as_str()).unwrap_or(origin_fallback);
                            session.net.import_cookie(target_url, n, v);
                        }
                    }
                }
                if let Some(obj) = parsed.get("local_storage").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(val) = v.as_str() {
                            session.local_storage.insert(k.clone(), val.to_string());
                        }
                    }
                }
                if let Some(obj) = parsed.get("session_storage").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(val) = v.as_str() {
                            session.session_storage.insert(k.clone(), val.to_string());
                        }
                    }
                }
            }
        }

        let sem_opts = SemanticOptions {
            mask_untrusted: req.options.mask_untrusted,
            scope_active_modal: false,
            collapse_repeating: false,
        };

        // Async navigation (`open`)
        if let IpcCommand::Open { url, headed } = &req.command {
            let profile = ResolvedProfile::from_options(
                req.options.profile,
                req.options.device.as_deref(),
                default_viewport,
            )
            .with_landscape(req.options.landscape)
            .with_granted_permissions(&req.options.grant_permissions);
            session.net.set_default_headers(profile.http_headers());
            let (net, init_local, init_session, init_scripts) = (
                session.net.clone(),
                session.local_storage.clone(),
                session.session_storage.clone(),
                session.init_scripts.clone(),
            );
            let resp = match net.get(url).await {
                Ok(r) => r,
                Err(farsite_net::NetError::PolicyBlocked(reason)) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::BlockedByGuardrail, reason),
                    };
                }
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, format!("fetch failed: {e}")),
                    };
                }
            };
            let html = crate::native_tab::response_to_html(&resp);
            let doc = Rc::new(RefCell::new(SimDocument::from_html_with_dpr(
                &html,
                &resp.final_url,
                profile.viewport.0,
                profile.viewport.1,
                profile.dpr,
                Some(profile.ua_css),
            )));
            let mut js = match QuickJsEngine::new(Rc::clone(&doc), net) {
                Ok(engine) => engine,
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("JS runtime init failed: {e}"),
                        ),
                    };
                }
            };
            for (k, v) in init_local {
                js.set_local_storage(k, v);
            }
            for (k, v) in init_session {
                js.set_session_storage(k, v);
            }
            let _ = js.eval(&profile.bootstrap_js());
            for script in &init_scripts {
                let _ = js.eval(script);
            }
            js.run_inline_scripts();

            let empty_snap = farsite_proto::PageSnapshot {
                url: resp.final_url.clone(),
                title: String::new(),
                generation: 1,
                engine: EngineKind::Native,
                viewport: profile.viewport,
                frames: Vec::new(),
                nodes: Vec::new(),
                dirty_ids: Vec::new(),
                removed_refs: Vec::new(),
                active_dialog: None,
            };
            let initial_graph = SemanticGraph::from_snapshot(&empty_snap, sem_opts);
            let mut tab = Tab::new(0, doc, js, initial_graph, *headed, profile);
            tab.last_http_status = Some(resp.status);
            tab.apply_dialog_js();
            let _ = tab.settle(settle_timeout).await;
            tab.refresh_graph_with_options(sem_opts);

            // Auto-escalation: when `--engine auto` hits WebGL/WebGPU, hand off seamlessly to Chrome!
            if req.options.engine == EngineKind::Auto && tab.js.needs_webgl_escalation() {
                let mut escalated = req.clone();
                escalated.options.engine = EngineKind::Chrome;
                session.local_storage.extend(tab.js.local_storage_snapshot());
                session
                    .session_storage
                    .extend(tab.js.session_storage_snapshot());
                return handle_chrome_request(
                    chrome_host,
                    session,
                    escalated,
                    default_viewport,
                    settle_timeout,
                    max_tabs,
                )
                .await;
            }

            if req.options.clear_overlays {
                clear_blocking_overlays(
                    &mut crate::engine_tab::EngineTab::Native(&mut tab),
                    settle_timeout,
                    sem_opts,
                    paint_backend,
                )
                .await;
                tab.refresh_graph_with_options(sem_opts);
            }
            let map = tab.graph.region_map();


            if session.total_tab_count() >= max_tabs {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        format!(
                            "session '{}' reached max_tabs_per_session ({max_tabs}); close the session or reuse a tab",
                            session.id
                        ),
                    ),
                };
            }
            let tab_id = session.alloc_tab_id();
            tab.id = tab_id;

            let projected_mem = session.estimated_mem_bytes() + tab.estimated_mem_bytes();
            if projected_mem > max_mem {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        format!(
                            "session '{}' exceeded memory cap ({projected_mem} > {max_mem} bytes)",
                            session.id
                        ),
                    ),
                };
            }
            session.tabs.insert(tab_id, tab);
            session.active_tab = Some(tab_id);
            return IpcResponse::Map(map);
        }



        match req.command {
            IpcCommand::Tabs => {
                let active = session.active_tab;
                let tabs: Vec<serde_json::Value> = session
                    .tabs
                    .values()
                    .map(|t| {
                        let d = t.doc.borrow();
                        serde_json::json!({
                            "id": t.id,
                            "url": d.url(),
                            "title": d.title(),
                            "generation": d.generation(),
                            "attached": t.attached,
                            "active": active == Some(t.id),
                        })
                    })
                    .collect();
                IpcResponse::Json {
                    value: serde_json::json!({ "session": session.id, "tabs": tabs }),
                }
            }
            IpcCommand::Tab { op } => match op {
                TabOp::List => {
                    let active = session.active_tab;
                    let tabs: Vec<serde_json::Value> = session
                        .tabs
                        .values()
                        .map(|t| {
                            let d = t.doc.borrow();
                            serde_json::json!({
                                "id": t.id,
                                "engine": "native",
                                "url": d.url(),
                                "title": d.title(),
                                "generation": d.generation(),
                                "attached": t.attached,
                                "active": active == Some(t.id),
                            })
                        })
                        .collect();
                    IpcResponse::Json {
                        value: serde_json::json!({
                            "session": session.id,
                            "active_tab": active,
                            "tabs": tabs,
                        }),
                    }
                }
                TabOp::New { url } => {
                    if session.total_tab_count() >= max_tabs {
                        return IpcResponse::Error {
                            diagnostic: diag_err(
                                DiagnosticCode::BlockedByGuardrail,
                                format!(
                                    "session '{}' reached max_tabs_per_session ({max_tabs})",
                                    session.id
                                ),
                            ),
                        };
                    }
                    let target_url = if url.is_empty() {
                        "about:blank".to_string()
                    } else {
                        url
                    };
                    let profile = ResolvedProfile::from_options(
                        req.options.profile,
                        req.options.device.as_deref(),
                        default_viewport,
                    )
                    .with_landscape(req.options.landscape)
                    .with_granted_permissions(&req.options.grant_permissions);
                    match create_native_tab(
                        session.net.clone(),
                        &target_url,
                        profile,
                        false,
                        session.local_storage.clone(),
                        session.session_storage.clone(),
                        &session.clipboard,
                        &session.init_scripts,
                        sem_opts,
                        settle_timeout,
                    )
                    .await
                    {
                        Ok(mut tab) => {
                            let new_id = session.alloc_tab_id();
                            tab.id = new_id;
                            let map = tab.graph.region_map();
                            session.tabs.insert(new_id, tab);
                            session.active_tab = Some(new_id);
                            IpcResponse::Json {
                                value: serde_json::json!({
                                    "tab_id": new_id,
                                    "engine": "native",
                                    "url": map.url,
                                    "title": map.title,
                                    "generation": map.generation,
                                    "regions": map.regions.len(),
                                }),
                            }
                        }
                        Err(d) => IpcResponse::Error { diagnostic: d },
                    }
                }
                TabOp::Switch { tab } => {
                    if let Some(t) = session.tabs.get(&tab) {
                        session.active_tab = Some(tab);
                        let map = t.graph.region_map();
                        IpcResponse::Json {
                            value: serde_json::json!({
                                "switched_to": tab,
                                "url": map.url,
                                "title": map.title,
                                "generation": map.generation,
                            }),
                        }
                    } else {
                        IpcResponse::Error {
                            diagnostic: diag_err(
                                DiagnosticCode::Detached,
                                format!("tab {tab} not found in session '{}'", session.id),
                            ),
                        }
                    }
                }
                TabOp::Close { tab } => {
                    let target_id = tab.or(session.active_tab);
                    let Some(tid) = target_id else {
                        return IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, "no active tab to close"),
                        };
                    };
                    if session.tabs.remove(&tid).is_none() {
                        return IpcResponse::Error {
                            diagnostic: diag_err(
                                DiagnosticCode::Detached,
                                format!("tab {tid} not found"),
                            ),
                        };
                    }
                    if session.active_tab == Some(tid) {
                        session.active_tab = session.tabs.keys().next_back().copied();
                    }
                    IpcResponse::Json {
                        value: serde_json::json!({
                            "closed_tab": tid,
                            "active_tab": session.active_tab,
                            "remaining_tabs": session.tabs.len(),
                        }),
                    }
                }
            },
            IpcCommand::Checkpoint { name } => match session.active_tab_ref() {
                Ok(tab) => {
                    let cp = capture_checkpoint(tab, name.clone());
                    let url = cp.url.clone();
                    session.checkpoints.insert(name.clone(), cp);
                    IpcResponse::Json {
                        value: serde_json::json!({ "checkpoint": name, "url": url }),
                    }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
            IpcCommand::Fork { name } => {
                let Some(cp) = session.checkpoints.get(&name).cloned() else {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("checkpoint '{name}' not found"),
                        ),
                    };
                };
                let new_tab_id = session.alloc_tab_id();
                let net = session.net.clone();
                match instantiate_from_checkpoint(&cp, new_tab_id, net, settle_timeout).await {
                    Ok(tab) => {
                        let map = tab.graph.region_map();
                        session.tabs.insert(new_tab_id, tab);
                        session.active_tab = Some(new_tab_id);
                        IpcResponse::Json {
                            value: serde_json::json!({
                                "forked_from": name,
                                "tab_id": new_tab_id,
                                "url": map.url,
                                "regions": map.regions.len(),
                            }),
                        }
                    }
                    Err(d) => IpcResponse::Error { diagnostic: d },
                }
            }
            IpcCommand::Rewind { name } => {
                let Some(cp) = session.checkpoints.get(&name).cloned() else {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("checkpoint '{name}' not found"),
                        ),
                    };
                };
                let tab_id = session.active_tab.unwrap_or_else(|| session.alloc_tab_id());
                let net = session.net.clone();
                match instantiate_from_checkpoint(&cp, tab_id, net, settle_timeout).await {
                    Ok(tab) => {
                        let map = tab.graph.region_map();
                        sync_session_storage(session, &cp);
                        session.tabs.insert(tab_id, tab);
                        session.active_tab = Some(tab_id);
                        IpcResponse::Map(map)
                    }
                    Err(d) => IpcResponse::Error { diagnostic: d },
                }
            }
            IpcCommand::StorageStateLoad { path } => {
                let raw = match std::fs::read_to_string(&path) {
                    Ok(s) => s,
                    Err(e) => {
                        return IpcResponse::Error {
                            diagnostic: diag_err(
                                DiagnosticCode::Detached,
                                format!("failed to read storage state: {e}"),
                            ),
                        };
                    }
                };
                let parsed: serde_json::Value = match serde_json::from_str(&raw) {
                    Ok(v) => v,
                    Err(e) => {
                        return IpcResponse::Error {
                            diagnostic: diag_err(
                                DiagnosticCode::Detached,
                                format!("invalid storage state JSON: {e}"),
                            ),
                        };
                    }
                };
                if let Some(arr) = parsed.get("cookies").and_then(|v| v.as_array()) {
                    let fallback_url = session
                        .active_tab_mut()
                        .map(|t| t.doc.borrow().url().to_string())
                        .ok()
                        .or_else(|| parsed.get("origin").and_then(|v| v.as_str()).map(ToString::to_string));
                    for c in arr {
                        if let (Some(n), Some(v)) = (
                            c.get("name").and_then(|x| x.as_str()),
                            c.get("value").and_then(|x| x.as_str()),
                        ) && let Some(target_url) = c
                            .get("url")
                            .and_then(|x| x.as_str())
                            .or(fallback_url.as_deref())
                        {
                            session.net.import_cookie(target_url, n, v);
                        }
                    }
                }
                if let Some(obj) = parsed.get("local_storage").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(s) = v.as_str() {
                            session.local_storage.insert(k.clone(), s.to_string());
                            if let Ok(tab) = session.active_tab_mut() {
                                tab.js.set_local_storage(k.clone(), s.to_string());
                            }
                        }
                    }
                }
                if let Some(obj) = parsed.get("session_storage").and_then(|v| v.as_object()) {
                    for (k, v) in obj {
                        if let Some(s) = v.as_str() {
                            session.session_storage.insert(k.clone(), s.to_string());
                            if let Ok(tab) = session.active_tab_mut() {
                                tab.js.set_session_storage(k.clone(), s.to_string());
                            }
                        }
                    }
                }
                IpcResponse::Text {
                    content: format!("loaded storage state from {path}"),
                }
            }
            _ => unreachable!(),
        }
}

fn diag_err(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}
