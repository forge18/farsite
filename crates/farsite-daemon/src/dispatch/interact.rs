//! Unified cross-engine user interactions, waits, navigation, scripts, widgets, speech, and recipes.

use super::{diag, engine_label, resolve_tag_text};
use crate::engine_tab::EngineTab;
use crate::guardrails::check_snapshot_action_guardrail;
use crate::js_shims::{
    build_tag_inject_js, sw_js_expression, ws_js_expression,
};
use crate::page_audit::{heal_adaptive_target, record_adaptive_target};
use crate::profiles::{resolve_device_preset, supported_device_presets};
use crate::session_state::Session;
use crate::speech::{build_speech_emit_js, synthesize_speech_wav};
use crate::trace::{export_recipe_to_path, record_step_from_graph, replay_recipe_from_path};
use crate::widgets::{
    clear_blocking_overlays, collect_list_items_from_snapshot, execute_collect_detailed,
    execute_fill_with_popups, execute_pick_with_popups, execute_set_date_with_popups, CollectReport,
};
use farsite_proto::{
    ActionOp, DiagnosticCode, EmulateConfig, EngineKind, InitScriptOp, IpcCommand, IpcRequest, IpcResponse,
    NodeState, SnapshotRef,
};
use farsite_runtime::KeyDispatchMode;
use farsite_semantic::{SemanticOptions, compute_diff_from_snapshot};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::{Duration, Instant};

fn overlay_emulate_config(mut base: EmulateConfig, overrides: &EmulateConfig) -> EmulateConfig {
    base.viewport = overrides.viewport.or(base.viewport);
    base.dpr = overrides.dpr.or(base.dpr);
    base.is_mobile = overrides.is_mobile.or(base.is_mobile);
    base.has_touch = overrides.has_touch.or(base.has_touch);
    base.user_agent = overrides.user_agent.clone().or(base.user_agent);
    base.locale = overrides.locale.clone().or(base.locale);
    base.timezone = overrides.timezone.clone().or(base.timezone);
    base.geolocation = overrides.geolocation.or(base.geolocation);
    base.offline = overrides.offline.or(base.offline);
    base.landscape = overrides.landscape.or(base.landscape);
    base.color_scheme = overrides.color_scheme.clone().or(base.color_scheme);
    base.reduced_motion = overrides.reduced_motion.or(base.reduced_motion);
    base.throttle = overrides.throttle.clone().or(base.throttle);
    if !overrides.grant_permissions.is_empty() {
        base.grant_permissions.clone_from(&overrides.grant_permissions);
    }
    base.clear_permissions = overrides.clear_permissions;
    base.prefers_contrast = overrides.prefers_contrast.clone().or(base.prefers_contrast);
    base.forced_colors = overrides.forced_colors.clone().or(base.forced_colors);
    base.media = overrides.media.clone().or(base.media);
    base.cpu_throttle = overrides.cpu_throttle.or(base.cpu_throttle);
    base
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn dispatch_interact_cmd(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    sem_opts: SemanticOptions,
    settle_timeout: Duration,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Window { op } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.window_op(op).await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Mouse { .. } | IpcCommand::Touch { .. } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let result = match &req.command {
                IpcCommand::Mouse { op } => tab.mouse(op).await,
                IpcCommand::Touch { op } => tab.touch(op).await,
                _ => unreachable!(),
            };
            if result.is_ok() {
                if let Err(diagnostic) = tab.settle(settle_timeout).await {
                    return Some(IpcResponse::Error { diagnostic });
                }
                if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                    return Some(IpcResponse::Error { diagnostic });
                }
            }
            let popups = tab.drain_popups().await;
            let popup = EngineTab::open_popup_targets(session, popups, max_tabs, default_viewport).await;
            Some(match result {
                Ok(mut value) => {
                    if let Some(id) = popup {
                        value["popup_opened"] = json!(id);
                    }
                    IpcResponse::Json { value }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::FileChooser { op } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.file_chooser(op).await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::ScrollPage { dx, dy, target } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let res = if let Some(t) = target {
                let snapshot = tab.snapshot();
                if !t.matches_snapshot(&snapshot) || !snapshot.nodes.iter().any(|node| node.id == t.node_id) {
                    return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::StaleRef, format!("stale scroll ref {t}")) });
                }
                let (frame, local_id) = farsite_runtime::split_frame_node_id(t.node_id);
                {
                    let expr = format!(
                        "globalThis.__farsiteScrollContainer ? globalThis.__farsiteScrollContainer({local_id}, {dx}, {dy}) : JSON.stringify({{ok:false,error:'scroll helper unavailable'}})"
                    );
                    tab.eval_js(&expr, Some(frame), Duration::from_millis(500))
                        .await
                        .map(|raw| {
                            serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw }))
                        })
                }
            } else {
                tab.scroll_page(*dx, *dy).await
            };
            Some(match res {
                Ok(value) => {
                    if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                        return Some(IpcResponse::Error { diagnostic });
                    }
                    IpcResponse::Json { value }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::ScrollIntoView { target } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.scroll_into_view(*target).await {
                Ok(value) => {
                    if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                        return Some(IpcResponse::Error { diagnostic });
                    }
                    IpcResponse::Json { value }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Highlight { target } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.highlight(*target).await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::AddStyleTag { content, path } => {
            let text = match resolve_tag_text(content.as_deref(), path.as_deref(), "style") {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let js = build_tag_inject_js("style", &text);
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.eval_js(&js, None, settle_timeout).await {
                Ok(_) => IpcResponse::Json {
                    value: json!({ "injected": "style", "bytes": text.len() }),
                },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::AddScriptTag { content, path } => {
            let text = match resolve_tag_text(content.as_deref(), path.as_deref(), "script") {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let js = build_tag_inject_js("script", &text);
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let res = tab.eval_js(&js, None, settle_timeout).await;
            Some(match res {
                Ok(_) => IpcResponse::Json {
                    value: json!({ "injected": "script", "bytes": text.len() }),
                },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Clock { op } => Some(match session.apply_clock_operation(engine, op, settle_timeout).await {
            Ok(value) => IpcResponse::Json { value },
            Err(diagnostic) => IpcResponse::Error { diagnostic },
        }),
        IpcCommand::Sw { op } => {
            let js = sw_js_expression(op);
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.eval_js(&js, None, settle_timeout).await {
                Ok(raw) => IpcResponse::Json {
                    value: serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "result": raw })),
                },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Ws { op } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if let farsite_proto::WsOp::Wait {
                pattern,
                timeout_ms,
            } = op
            {
                let pat_json = serde_json::to_string(pattern).unwrap_or_else(|_| "\"\"".into());
                let expr = format!("globalThis.__farsiteWs.hasMatch({pat_json})");
                let start = Instant::now();
                let deadline = start + Duration::from_millis((*timeout_ms).max(1));
                loop {
                    if let Ok(raw) = tab.eval_js(&expr, None, Duration::from_millis(250)).await
                        && raw.trim() != "null"
                        && let Ok(val) = serde_json::from_str::<Value>(&raw)
                        && !val.is_null()
                    {
                        return Some(IpcResponse::Json {
                            value: json!({
                                "matched": true,
                                "pattern": pattern,
                                "elapsed_ms": start.elapsed().as_millis() as u64,
                                "message": val,
                            }),
                        });
                    }
                    if Instant::now() >= deadline {
                        return Some(IpcResponse::Error {
                            diagnostic: diag(
                                DiagnosticCode::SettleTimeout,
                                format!(
                                    "ws wait timed out after {timeout_ms}ms waiting for '{pattern}'"
                                ),
                            ),
                        });
                    }
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
            let js = ws_js_expression(op).unwrap_or_else(|| "null".into());
            Some(match tab.eval_js(&js, None, settle_timeout).await {
                Ok(raw) => {
                    if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                        return Some(IpcResponse::Error { diagnostic });
                    }
                    IpcResponse::Json {
                        value: serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw })),
                    }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Speech {
            transcript,
            interim,
            confidence,
            lang,
            wav_out,
        } => {
            if let Some(out) = wav_out {
                let norm = farsite_proto::normalize_os_path(out);
                if let Err(e) = synthesize_speech_wav(transcript, &norm) {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::Detached, e),
                    });
                }
            }
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let before = tab.graph().clone();
            let prev_url = tab.url();
            let js = build_speech_emit_js(transcript, *interim, *confidence, lang.as_deref());
            if let Err(d) = tab.eval_js(&js, None, settle_timeout).await {
                return Some(IpcResponse::Error { diagnostic: d });
            }
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let after_snap = tab.snapshot();
            let diff = compute_diff_from_snapshot(&after_snap, &before, tab.graph(), &prev_url);
            Some(IpcResponse::Diff {
                diff,
                diagnostic: None,
            })
        }
        IpcCommand::Attach { tab } => Some(
            match EngineTab::set_tab_attached_by_id(session, engine, *tab, true) {
                Ok(content) => IpcResponse::Text { content },
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
        ),
        IpcCommand::Detach { tab } => Some(
            match EngineTab::set_tab_attached_by_id(session, engine, *tab, false) {
                Ok(content) => IpcResponse::Text { content },
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
        ),
        IpcCommand::Goto { url } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(
                match tab.navigate_to(url, settle_timeout, sem_opts).await {
                    Ok(map) => IpcResponse::Map(map),
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::Back | IpcCommand::Forward | IpcCommand::Reload => {
            let delta = match req.command {
                IpcCommand::Back => -1,
                IpcCommand::Forward => 1,
                _ => 0,
            };

            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(
                match tab.navigate_history(delta, settle_timeout, sem_opts).await {
                    Ok(map) => IpcResponse::Map(map),
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::SetContent { html } => Some(
            match EngineTab::set_content_in_session(session, engine, html, sem_opts).await {
                Ok(map) => IpcResponse::Map(map),
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
        ),
        IpcCommand::Eval { expression } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let result = tab.eval_js(expression, req.options.frame, settle_timeout).await;
            if result.is_ok()
                && let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await
            {
                return Some(IpcResponse::Error { diagnostic });
            }
            let popups = tab.drain_popups().await;
            EngineTab::open_popup_targets(session, popups, max_tabs, default_viewport).await;
            Some(match result {
                Ok(content) => IpcResponse::Text { content },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::InitScript { op } => Some(match op {
            InitScriptOp::Add { script } => {
                for mut tab in EngineTab::all_tabs(session) {
                    if let Err(diagnostic) = tab.add_init_script_checked(script).await {
                        return Some(IpcResponse::Error { diagnostic });
                    }
                }
                session.init_scripts.push(script.clone());
                let count = session.init_scripts.len();
                IpcResponse::Json {
                    value: json!({ "added": true, "count": count, "engine": engine_label(engine) }),
                }
            }
            InitScriptOp::List => IpcResponse::Json {
                value: json!({
                    "scripts": session.init_scripts,
                    "count": session.init_scripts.len(),
                }),
            },
            InitScriptOp::Clear => {
                let clocks = session.tab_clock.clone();
                for mut tab in EngineTab::all_tabs(session) {
                    if let Err(diagnostic) = tab.clear_init_scripts_checked().await {
                        return Some(IpcResponse::Error { diagnostic });
                    }
                    if let Some(ts) = clocks.get(&tab.tab_id()) {
                        let script = format!("globalThis.__farsiteInitialClock={{frozen:true,nowMs:{ts}}};globalThis.__farsiteClock?.freeze({ts});");
                        if let Err(diagnostic) = tab.add_init_script_checked(&script).await {
                            return Some(IpcResponse::Error { diagnostic });
                        }
                    }
                }
                session.init_scripts.clear();
                IpcResponse::Json {
                    value: json!({ "cleared": true, "count": 0 }),
                }
            }
        }),
        IpcCommand::Emulate(cfg) => {
            let resolved = if let Some(name) = cfg.device.as_deref() {
                let Some(mut profile) = resolve_device_preset(name) else {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(
                            DiagnosticCode::InvalidQuery,
                            format!(
                                "unknown device preset '{name}'; supported presets: {}",
                                supported_device_presets().join(", ")
                            ),
                        ),
                    });
                };
                if let Some(landscape) = cfg.landscape {
                    profile.set_landscape(landscape);
                }
                overlay_emulate_config(profile.to_emulate_config(), cfg)
            } else {
                cfg.clone()
            };
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let status = tab.emulation_status(&resolved);
            if status["emulated"] == false {
                return Some(IpcResponse::Json { value: status });
            }
            // Do not install marker variables that claim to emulate unsupported fields.
            let mut supported = serde_json::to_value(&resolved).expect("emulation serializes");
            if let Some(fields) = supported.as_object_mut() {
                for name in status["unsupported"].as_array().into_iter().flatten() {
                    if let Some(name) = name.as_str() {
                        fields.remove(name);
                    }
                }
            }
            let supported = serde_json::from_value(supported).expect("valid emulation config");
            let id = tab.tab_id();
            Some(match tab.emulate(&supported, sem_opts).await {
                Ok(_) => {
                    session.set_tab_emulation(id, &supported);
                    IpcResponse::Json { value: status }
                },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Dialog { action, prompt } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let id = tab.tab_id();
            tab.set_dialog_policy(*action, prompt.clone()).await;
            session.set_tab_dialog_policy(id, *action, prompt.clone());
            Some(IpcResponse::Json {
                value: json!({ "action": action, "prompt": prompt }),
            })
        }
        IpcCommand::WebAuthn { op } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.webauthn(op).await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Press { key } | IpcCommand::KeyDown { key } | IpcCommand::KeyUp { key } => {
            let mode = match req.command {
                IpcCommand::Press { .. } => KeyDispatchMode::Press,
                IpcCommand::KeyDown { .. } => KeyDispatchMode::Down,
                _ => KeyDispatchMode::Up,
            };
            let (res, popups) = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                let res = tab.press_page_key(key, mode, settle_timeout, sem_opts).await;
                (res, tab.drain_popups().await)
            };
            let popup = EngineTab::open_popup_targets(session, popups, max_tabs, default_viewport).await;
            Some(match res {
                Ok((mut diff, diagnostic)) => {
                    diff.popup_opened = popup;
                    IpcResponse::Diff { diff, diagnostic }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::TypeFocused { text } => {
            let res = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                tab.type_focused(text, settle_timeout, sem_opts).await
            };
            Some(match res {
                Ok(IpcResponse::Diff { diff, diagnostic }) => {
                    IpcResponse::Diff { diff, diagnostic }
                }
                Ok(other) => other,
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Act {
            target,
            action,
            adaptive_key,
        } => Some(
            Box::pin(dispatch_act(
                session,
                engine,
                req,
                *target,
                action,
                adaptive_key.as_deref(),
                sem_opts,
                settle_timeout,
                max_tabs,
                default_viewport,
            ))
            .await,
        ),
        IpcCommand::Fill { form, fields } => {
            let mut popups = Vec::new();
            let res = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                execute_fill_with_popups(&mut tab, *form, fields, settle_timeout, sem_opts, &mut popups).await
            };
            let popup = EngineTab::open_popup_targets(session, popups, max_tabs, default_viewport).await;
            Some(match res {
                Ok(mut diff) => {
                    diff.popup_opened = popup;
                    IpcResponse::Diff { diff, diagnostic: None }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }

        IpcCommand::Pick { target, value } => {
            let mut popups = Vec::new();
            let res = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                execute_pick_with_popups(&mut tab, *target, value, settle_timeout, sem_opts, &mut popups).await
            };
            let popup = EngineTab::open_popup_targets(session, popups, max_tabs, default_viewport).await;
            Some(match res {
                Ok(mut diff) => {
                    diff.popup_opened = popup;
                    IpcResponse::Diff { diff, diagnostic: None }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }

        IpcCommand::SetDate { target, iso_date } => {
            let mut popups = Vec::new();
            let res = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                execute_set_date_with_popups(&mut tab, *target, iso_date, settle_timeout, sem_opts, &mut popups).await
            };
            let popup = EngineTab::open_popup_targets(session, popups, max_tabs, default_viewport).await;
            Some(match res {
                Ok(mut diff) => {
                    diff.popup_opened = popup;
                    IpcResponse::Diff { diff, diagnostic: None }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }

        IpcCommand::Collect { list, limit, out, format, schema, scroll_all, next_ref, max_pages } => {
            let mut popups = Vec::new();
            let result = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                if !scroll_all && next_ref.is_none() {
                    let allow_mutate = !req.options.dry_run && !req.options.confirm_writes;
                    execute_collect_detailed(&mut tab, *list, *limit, settle_timeout, sem_opts, allow_mutate, &mut popups).await
                } else {
                    async {
                        let initial = tab.snapshot();
                        let (next_role, next_name) = if let Some(target) = next_ref {
                            let Some(node) = initial.nodes.iter().find(|node| node.id == target.node_id)
                                .filter(|_| target.matches_snapshot(&initial)) else {
                                return Err(diag(DiagnosticCode::StaleRef, format!("stale next ref {target}")));
                            };
                            (Some(node.role.clone()), Some(node.name.as_deref().unwrap_or(&node.text).trim().to_string()))
                        } else { (None, None) };
                        let max_items = limit.unwrap_or(50);
                        if max_items == 0 {
                            return Ok(CollectReport { items: Vec::new(), pages_traversed: 0, complete: false, stop_reason: "item_limit" });
                        }
                        let mut items = Vec::new();
                        let mut seen = HashSet::new();
                        let mut pages = 0;
                        let mut complete = false;
                        let mut stop_reason = "page_limit";
                        for page in 0..max_pages.unwrap_or(10).clamp(1, 50) {
                            tab.refresh_snapshot_checked(sem_opts).await?;
                            let snapshot = tab.snapshot();
                            let rows = collect_list_items_from_snapshot(&snapshot, tab.graph(), *list)?;
                            pages = page + 1;
                            let before = items.len();
                            for item in rows {
                                let key = serde_json::to_string(&item).unwrap_or_default();
                                if seen.insert(key) {
                                    items.push(item);
                                    if items.len() == max_items {
                                        complete = false;
                                        stop_reason = "item_limit";
                                        return Ok(CollectReport { items, pages_traversed: pages, complete, stop_reason });
                                    }
                                }
                            }
                            if items.len() == before {
                                complete = false;
                                stop_reason = "no_progress";
                                break;
                            }
                            if *scroll_all {
                                let Some(root) = tab.graph().region_entry(*list).map(|entry| entry.raw_node_id) else {
                                    return Err(diag(DiagnosticCode::Detached, format!("list region {list} disappeared")));
                                };
                                let (frame, local_id) = farsite_runtime::split_frame_node_id(root);
                                let expression = format!(r#"(()=>{{const root=globalThis.__farsiteNodeById({local_id});if(!root)return JSON.stringify({{moved:false}});const wait=moved=>moved?new Promise(r=>requestAnimationFrame(()=>setTimeout(()=>r(JSON.stringify({{moved:true}})),0))):JSON.stringify({{moved:false}});const can=e=>e.clientHeight>0&&e.scrollHeight>e.clientHeight+1&&/auto|scroll|overlay/.test(getComputedStyle(e).overflowY);let el=root;while(el&&el!==document.body&&el!==document.documentElement&&!can(el))el=el.parentElement;if(!el||el===document.body||el===document.documentElement)el=Array.from(root.querySelectorAll('*')).find(can);if(el){{const before=el.scrollTop;el.scrollBy(0,Math.max(el.clientHeight,1));return wait(el.scrollTop>before)}}const before=window.scrollY;window.scrollBy(0,Math.max(window.innerHeight,1));return wait(window.scrollY>before)}})()"#);
                                let raw = tab.eval_js(&expression, Some(frame), settle_timeout).await?;
                                let moved = serde_json::from_str::<Value>(&raw).ok().and_then(|value| value["moved"].as_bool()).unwrap_or(false);
                                if !moved {
                                    complete = true;
                                    stop_reason = "end_of_list";
                                    break;
                                }
                                tab.settle(settle_timeout).await?;
                            } else if let (Some(role), Some(name)) = (&next_role, &next_name) {
                                let next = tab.snapshot().nodes.into_iter().find(|node| {
                                    node.role == *role
                                        && node.name.as_deref().unwrap_or(&node.text).trim() == name
                                        && !node.states.contains(&NodeState::Disabled)
                                        && node.attr("disabled").is_none()
                                        && node.attr("aria-disabled").is_none_or(|value| !value.eq_ignore_ascii_case("true"))
                                });
                                let Some(next) = next else {
                                    complete = true;
                                    stop_reason = "end_of_list";
                                    break;
                                };
                                let action = ActionOp::Click { modifiers: Vec::new(), force: false, trial: false, button: None, click_count: None };
                                let outcome = tab.act(tab.snapshot().node_ref(next.id), &action, settle_timeout, sem_opts).await?;
                                popups.extend(outcome.popups);
                                tab.settle(settle_timeout).await?;
                            }
                        }
                        Ok(CollectReport { items, pages_traversed: pages, complete, stop_reason })
                    }.await
                }
            };
            let popup = EngineTab::open_popup_targets(session, popups, max_tabs, default_viewport).await;
            Some(match result {
                Ok(report) => {
                    let rows: Vec<serde_json::Value> = report.items.iter().map(|item| json!(item)).collect();
                    if let Some(path) = out {
                        let fmt = crate::export::infer_export_format(path, *format);
                        match crate::export::write_rows_export(path, &rows, fmt, schema.as_deref()) {
                            Ok(mut value) => { value["region"] = json!(list); value["pages_traversed"] = json!(report.pages_traversed); value["complete"] = json!(report.complete); value["stop_reason"] = json!(report.stop_reason); value["popup_opened"] = json!(popup); IpcResponse::Json { value } }
                            Err(diagnostic) => IpcResponse::Error { diagnostic },
                        }
                    } else {
                        let validation = schema.as_deref().map(|s| crate::export::validate_rows_against_schema(&rows,s)).transpose();
                        match validation {
                            Err(e) => IpcResponse::Error { diagnostic: super::diag(farsite_proto::DiagnosticCode::InvalidQuery,e) },
                            Ok(validation) => IpcResponse::Json { value: json!({ "region": list, "pages_traversed": report.pages_traversed, "count": report.items.len(), "items": report.items, "complete": report.complete, "stop_reason": report.stop_reason, "popup_opened": popup, "schema_valid": validation.as_ref().is_none_or(|(n,_)| *n==0), "invalid_rows": validation.map(|(n,_)|n).unwrap_or(0) }) }
                        }
                    }
                },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::ExportRecipe { path, format } => {
            let norm = farsite_proto::normalize_os_path(path);
            let write_error = |message: String| IpcResponse::Error { diagnostic: super::diag(DiagnosticCode::InvalidQuery, message) };
            if let Some(parent) = norm.parent().filter(|p| !p.as_os_str().is_empty())
                && let Err(error) = crate::crypto::create_owner_only_dir(parent)
            {
                return Some(write_error(format!("create recipe directory: {error}")));
            }
            let nonce = match crate::crypto::random_bytes::<16>() {
                Ok(bytes) => crate::crypto::hex_encode(&bytes),
                Err(error) => return Some(write_error(format!("prepare recipe export: {error}"))),
            };
            let parent = norm.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
            let temp_dir = parent.join(format!(".farsite-recipe-{nonce}"));
            if let Err(error) = crate::crypto::create_owner_only_dir(&temp_dir) {
                return Some(write_error(format!("create recipe staging directory: {error}")));
            }
            let recipe_result = export_recipe_to_path(&session.trace, &temp_dir.join("recipe.json"));
            if let Err(error) = std::fs::remove_dir_all(&temp_dir) {
                return Some(write_error(format!("remove recipe staging directory: {error}")));
            }
            let recipe = match recipe_result {
                Ok(recipe) => recipe,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let (format_name, bytes) = match format {
                farsite_proto::RecipeExportFormat::Json => (
                    "json",
                    format!("{}\n", serde_json::to_string_pretty(&recipe).unwrap_or_default()).into_bytes(),
                ),
                farsite_proto::RecipeExportFormat::Shell => ("shell", crate::recipes::render_recipe_shell(&recipe).into_bytes()),
                farsite_proto::RecipeExportFormat::Playwright => ("playwright", crate::recipes::render_recipe_playwright(&recipe).into_bytes()),
            };
            Some(match crate::crypto::write_owner_only_file(&norm, &bytes, false) {
                Ok(()) => IpcResponse::Json { value: json!({
                    "exported": true,
                    "path": farsite_proto::format_display_path(&norm),
                    "format": format_name,
                    "steps": recipe.steps.len(),
                    "bytes": bytes.len(),
                }) },
                Err(error) => write_error(format!("write recipe export: {error}")),
            })
        }
        IpcCommand::Replay { path } => {
            let norm = farsite_proto::normalize_os_path(path);
            Some(
                match replay_recipe_from_path(
                    session,
                    engine,
                    req,
                    &norm,
                    settle_timeout,
                    sem_opts,
                    max_tabs,
                    default_viewport,
                )
                .await
                {
                    Ok(report) => IpcResponse::Json {
                        value: serde_json::to_value(report).unwrap_or_default(),
                    },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn dispatch_act(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    mut target: SnapshotRef,
    action: &farsite_proto::ActionOp,
    adaptive_key: Option<&str>,
    sem_opts: SemanticOptions,
    settle_timeout: Duration,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> IpcResponse {
    let outcome = {
        let mut tab = match EngineTab::from_session(session, engine) {
            Ok(t) => t,
            Err(d) => return IpcResponse::Error { diagnostic: d },
        };
        let opener_tab_id = tab.tab_id();
        let needs_pre_snap =
            adaptive_key.is_some() || req.options.dry_run || req.options.confirm_writes;
        if needs_pre_snap {
            let snap = tab.snapshot();
            if req.options.dry_run
                && let Some(diagnostic) =
                    check_snapshot_action_guardrail(&snap, target, action, &req.options)
            {
                return IpcResponse::Error { diagnostic };
            }
            if let Some(key) = adaptive_key {
                let exists = snap.nodes.iter().any(|n| n.id == target.node_id);
                if exists && target.matches_snapshot(&snap) {
                    record_adaptive_target(key, target, &snap, tab.graph());
                } else if let Some(healed) = heal_adaptive_target(key, &snap, tab.graph()) {
                    target = healed;
                }
            }
            if let Some(guard_diag) =
                check_snapshot_action_guardrail(&snap, target, action, &req.options)
            {
                return IpcResponse::Error {
                    diagnostic: guard_diag,
                };
            }
        }
        if req.options.clear_overlays && !req.options.confirm_writes && !req.options.dry_run
            && !matches!(action, farsite_proto::ActionOp::Click { trial: true, .. } | farsite_proto::ActionOp::ClickAt { trial: true, .. })
        {
            let before = tab.snapshot();
            if !target.matches_snapshot(&before) {
                return IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::StaleRef, format!("stale ref {target}")),
                };
            }
            let Some(original) = before.nodes.iter().find(|n| n.id == target.node_id) else {
                return IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::Detached, format!("detached ref {target}")),
                };
            };
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                return IpcResponse::Error { diagnostic };
            }
            let refreshed = tab.snapshot();
            if refreshed.tab_id != before.tab_id || refreshed.doc_epoch != before.doc_epoch {
                return IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::StaleRef, "document changed before clearing overlays"),
                };
            }
            clear_blocking_overlays(&mut tab, settle_timeout, sem_opts).await;
            let after = tab.snapshot();
            if before.tab_id == after.tab_id && before.doc_epoch == after.doc_epoch
                && after.nodes.iter().any(|n| n.id == original.id && n.frame_id == original.frame_id)
            {
                target = after.node_ref(original.id);
            } else if let Some(healed) = adaptive_key.and_then(|key| heal_adaptive_target(key, &after, tab.graph())) {
                target = healed;
            } else {
                return IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::Detached, format!("target {target} disappeared while clearing overlays")),
                };
            }
        }
        let rec = record_step_from_graph(&tab.url(), tab.graph(), target, action);
        match tab.act(target, action, settle_timeout, sem_opts).await {
            Ok(out) => Ok((opener_tab_id, rec, out)),
            Err(d) => Err((opener_tab_id, d)),
        }
    };

    let (opener_tab_id, rec, mut out) = match outcome {
        Ok(ok) => ok,
        Err((tab_id, d))
            if d.code == DiagnosticCode::Detached
                && session.has_popup_opener(engine, tab_id) =>
        {
            // Self-closing OAuth/SSO popup: clean up the closed popup and return focus to its opener.
            let _ = session.close_tab(engine, Some(tab_id)).await;
            if let Ok(mut opener_tab) = EngineTab::from_session(session, engine) {
                let _ = opener_tab.refresh_snapshot_checked(sem_opts).await;
                let url = opener_tab.url();
                let generation = opener_tab.generation();
                let diff = farsite_proto::SemanticDiff {
                    from_gen: generation,
                    to_gen: generation,
                    url_changed: Some(url),
                    added: Vec::new(),
                    removed: Vec::new(),
                    updated: Vec::new(),
                    dialogs_opened: Vec::new(),
                    errors_appeared: Vec::new(),
                    focused: None,
                    popup_opened: None,
                    expectations: Vec::new(),
                    no_effect: false,
                };
                return IpcResponse::Diff { diff, diagnostic: None };
            }
            return IpcResponse::Error { diagnostic: d };
        }
        Err((_, d)) => return IpcResponse::Error { diagnostic: d },
    };
    if let Some(mut step) = rec
        && out.diagnostic.is_none()
        && let Ok(tab) = EngineTab::from_session(session, engine)
    {
        let (origin, route) = farsite_cache::normalize_route(&tab.url());
        if origin == step.origin && route != step.route_template {
            step.step.expected_url_pattern = Some(route);
        }
        session.trace.push(step);
    }
    if req.options.wait_popup
        && !req.options.dry_run
        && !req.options.confirm_writes
        && out.diagnostic.is_none()
    {
        let popup_started = Instant::now();
        let popup_timeout = Duration::from_millis(req.options.popup_timeout_ms.unwrap_or(5000));
        let mut popups = std::mem::take(&mut out.popups);
        while popups.is_empty() && popup_started.elapsed() < popup_timeout {
            tokio::time::sleep(Duration::from_millis(30)).await;
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                popups = tab.drain_popups().await;
            } else {
                break;
            }
        }
        if popups.is_empty() {
            return IpcResponse::Error {
                diagnostic: diag(DiagnosticCode::SettleTimeout, "no popup opened after action"),
            };
        }
        if session.total_tab_count().saturating_add(popups.len()) > max_tabs {
            return IpcResponse::Error {
                diagnostic: diag(DiagnosticCode::BlockedByGuardrail, "popup would exceed max_tabs_per_session"),
            };
        }
        let adopted = EngineTab::adopt_popup_targets(session, popups, max_tabs, default_viewport).await;
        let Some(popup_tab_id) = adopted.last().copied() else {
            return IpcResponse::Error {
                diagnostic: diag(DiagnosticCode::Detached, "popup opened but could not be adopted"),
            };
        };
        session.activate_tab(engine, popup_tab_id);
        session.record_popup_opener(engine, popup_tab_id, opener_tab_id);
        let (popup_url, popup_map) = match EngineTab::from_session(session, engine) {
            Ok(tab) => (tab.url(), tab.graph().region_map()),
            Err(diagnostic) => return IpcResponse::Error { diagnostic },
        };
        return IpcResponse::Json {
            value: json!({
                "popup_opened": true,
                "popup_tab_id": popup_tab_id,
                "opener_tab_id": opener_tab_id,
                "url": popup_url,
                "map": popup_map,
                "diff": out.diff,
            }),
        };
    }
    if !out.popups.is_empty()
        && let Some(new_id) =
            EngineTab::open_popup_targets(session, out.popups, max_tabs, default_viewport).await
    {
        out.diff.popup_opened = Some(new_id);
    }
    IpcResponse::Diff { diff: out.diff, diagnostic: out.diagnostic }
}
