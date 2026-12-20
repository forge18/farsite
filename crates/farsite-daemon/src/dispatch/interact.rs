//! Unified cross-engine user interactions, waits, navigation, scripts, widgets, speech, and recipes.

use super::{diag, engine_label, resolve_tag_text};
use crate::assertions::evaluate_expectations;
use crate::engine_tab::EngineTab;
use crate::guardrails::{check_command_guardrail, check_snapshot_action_guardrail};
use crate::js_shims::{
    build_tag_inject_js, clock_js_expression, sw_js_expression, ws_js_expression,
};
use crate::page_audit::{heal_adaptive_target, record_adaptive_target};
use crate::session_state::Session;
use crate::speech::{build_speech_emit_js, synthesize_speech_wav};
use crate::trace::{export_recipe_to_path, record_step_from_graph, replay_recipe_from_path};
use crate::wait::{WaitProbe, build_wait_timeout_diagnostic, evaluate_wait, js_eval_is_truthy};
use crate::widgets::{
    clear_blocking_overlays, execute_collect, execute_fill, execute_pick, execute_set_date,
};
use farsite_proto::{
    DiagnosticCode, EngineKind, InitScriptOp, IpcCommand, IpcRequest, IpcResponse, SnapshotRef,
    WaitSpec,
};
use farsite_runtime::KeyDispatchMode;
use farsite_semantic::{SemanticOptions, compute_diff_from_snapshot};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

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
    let guarded_command = match &req.command {
        IpcCommand::Press { .. } | IpcCommand::KeyDown { .. } | IpcCommand::KeyUp { .. } => {
            "keyboard input"
        }
        IpcCommand::TypeFocused { .. } => "focused typing",
        IpcCommand::Mouse { op: farsite_proto::MouseOp::Click { .. } | farsite_proto::MouseOp::DoubleClick { .. } } => "mouse input",
        IpcCommand::Touch { .. } => "touch input",
        IpcCommand::FileChooser { op: farsite_proto::FileChooserOp::Set { .. } } => "file chooser",
        IpcCommand::Pick { .. } => "pick",
        IpcCommand::SetDate { .. } => "set-date",
        IpcCommand::Collect { .. } => "collect",
        IpcCommand::Eval { .. } => "eval",
        IpcCommand::Fill { .. } => "fill",
        _ => "",
    };
    if !guarded_command.is_empty()
        && let Some(diagnostic) = check_command_guardrail(&req.options, guarded_command)
    {
        return Some(IpcResponse::Error { diagnostic });
    }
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
                let _ = tab.settle(settle_timeout).await;
                tab.refresh_snapshot(sem_opts).await;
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
                let (_, local_id) = farsite_runtime::split_frame_node_id(t.node_id);
                {
                    let expr = format!(
                        "globalThis.__farsiteScrollContainer ? globalThis.__farsiteScrollContainer({local_id}, {dx}, {dy}) : JSON.stringify({{ok:false,error:'scroll helper unavailable'}})"
                    );
                    tab.eval_js(&expr, None, Duration::from_millis(500))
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
                    tab.refresh_snapshot(sem_opts).await;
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
                    tab.refresh_snapshot(sem_opts).await;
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
        IpcCommand::Clock { op } => {
            let js = clock_js_expression(op);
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
                    tab.refresh_snapshot(sem_opts).await;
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
            tab.refresh_snapshot(sem_opts).await;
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
            if result.is_ok() {
                tab.refresh_snapshot(sem_opts).await;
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
                session.init_scripts.push(script.clone());
                let count = session.init_scripts.len();
                if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                    tab.add_init_script(script).await;
                }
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
                session.init_scripts.clear();
                for tab in session.chrome_tabs.values_mut() {
                    let _ = tab.clear_init_scripts().await;
                }
                for tab in session.firefox_tabs.values_mut() {
                    let _ = tab.clear_init_scripts().await;
                }
                for tab in session.webkit_tabs.values_mut() {
                    tab.clear_init_scripts();
                }
                IpcResponse::Json {
                    value: json!({ "cleared": true, "count": 0 }),
                }
            }
        }),
        IpcCommand::Emulate(cfg) => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let status = tab.emulation_status(cfg);
            if status["emulated"] == false {
                return Some(IpcResponse::Json { value: status });
            }
            // Do not install marker variables that claim to emulate unsupported fields.
            let mut supported = serde_json::to_value(cfg).expect("emulation serializes");
            if let Some(fields) = supported.as_object_mut() {
                for name in status["unsupported"].as_array().into_iter().flatten() {
                    if let Some(name) = name.as_str() {
                        fields.remove(name);
                    }
                }
            }
            let supported = serde_json::from_value(supported).expect("valid emulation config");
            Some(match tab.emulate(&supported, sem_opts).await {
                Ok(_) => IpcResponse::Json { value: status },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Dialog { action, prompt } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            tab.set_dialog_policy(*action, prompt.clone()).await;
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
                    attach_expectations(session, engine, &req.options.expect, diff, diagnostic)
                        .await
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
                    attach_expectations(session, engine, &req.options.expect, diff, diagnostic)
                        .await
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
            let res = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                execute_fill(&mut tab, *form, fields, settle_timeout, sem_opts).await
            };
            Some(match res {
                Ok(diff) => {
                    attach_expectations(session, engine, &req.options.expect, diff, None).await
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Pick { target, value } => {
            let res = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                execute_pick(&mut tab, *target, value, settle_timeout, sem_opts).await
            };
            Some(match res {
                Ok(diff) => {
                    attach_expectations(session, engine, &req.options.expect, diff, None).await
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::SetDate { target, iso_date } => {
            let res = {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(t) => t,
                    Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
                };
                execute_set_date(&mut tab, *target, iso_date, settle_timeout, sem_opts).await
            };
            Some(match res {
                Ok(diff) => {
                    attach_expectations(session, engine, &req.options.expect, diff, None).await
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::Collect { list, limit } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(
                match execute_collect(&mut tab, *list, *limit, settle_timeout, sem_opts).await {
                    Ok((items, pages)) => IpcResponse::Json {
                        value: json!({
                            "region": list,
                            "pages_traversed": pages,
                            "count": items.len(),
                            "items": items,
                        }),
                    },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                },
            )
        }
        IpcCommand::ExportRecipe { path } => {
            let norm = farsite_proto::normalize_os_path(path);
            Some(match export_recipe_to_path(&session.trace, &norm) {
                Ok(recipe) => IpcResponse::Json {
                    value: json!({
                        "path": farsite_proto::format_display_path(&norm),
                        "steps": recipe.steps.len(),
                        "route_template": recipe.route_template,
                    }),
                },
                Err(d) => IpcResponse::Error { diagnostic: d },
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
            Ok(out) => (rec, out),
            Err(d) => return IpcResponse::Error { diagnostic: d },
        }
    };

    let (rec, mut out) = outcome;
    if let Some(step) = rec {
        session.trace.push(step);
    }
    if !out.popups.is_empty()
        && let Some(new_id) =
            EngineTab::open_popup_targets(session, out.popups, max_tabs, default_viewport).await
    {
        out.diff.popup_opened = Some(new_id);
    }
    attach_expectations(
        session,
        engine,
        &req.options.expect,
        out.diff,
        out.diagnostic,
    )
    .await
}

async fn attach_expectations(
    session: &mut Session,
    engine: EngineKind,
    exprs: &[String],
    mut diff: farsite_proto::SemanticDiff,
    mut diagnostic: Option<farsite_proto::ActionDiagnostic>,
) -> IpcResponse {
    if exprs.is_empty() {
        return IpcResponse::Diff { diff, diagnostic };
    }

    if let Ok(mut tab) = EngineTab::from_session(session, engine) {
        let snap = tab.snapshot();
        let net_events = tab.network_events().await;
        let outcomes = evaluate_expectations(exprs, &snap, tab.graph(), &net_events);
        let failed: Vec<String> = outcomes
            .iter()
            .filter(|o| !o.passed)
            .map(|o| format!("{} ({})", o.expr, o.detail))
            .collect();
        diff.expectations = outcomes;
        if !failed.is_empty() && diagnostic.is_none() {
            diagnostic = Some(diag(
                DiagnosticCode::BlockedByGuardrail,
                format!("--expect failed: {}", failed.join("; ")),
            ));
        }
    }
    IpcResponse::Diff { diff, diagnostic }
}

pub(super) async fn dispatch_wait(
    session: &mut Session,
    engine: EngineKind,
    spec: &WaitSpec,
    sem_opts: SemanticOptions,
) -> IpcResponse {
    let mut tab = match EngineTab::from_session(session, engine) {
        Ok(t) => t,
        Err(d) => return IpcResponse::Error { diagnostic: d },
    };
    let start = Instant::now();
    let deadline = start + Duration::from_millis(spec.timeout_ms.max(1));
    loop {
        tab.refresh_snapshot(sem_opts).await;
        let fn_truthy = match spec.fn_expr.as_deref() {
            Some(expr) => Some(
                tab.eval_js(expr, None, Duration::from_millis(250))
                    .await
                    .map(|r| js_eval_is_truthy(&r))
                    .unwrap_or(false),
            ),
            None => None,
        };
        let net_events = tab.network_events().await;
        let snap = tab.snapshot();
        let probe = WaitProbe {
            snapshot: &snap,
            graph: tab.graph(),
            fn_result_truthy: fn_truthy,
            in_flight_requests: tab.in_flight_count(),
            network_events: &net_events,
        };
        let eval = evaluate_wait(spec, &probe);
        if eval.satisfied {
            return IpcResponse::Json {
                value: json!({
                    "satisfied": true,
                    "any": spec.any,
                    "matched_by": eval.matched_by,
                    "elapsed_ms": start.elapsed().as_millis() as u64,
                    "url": tab.url(),
                    "generation": tab.generation(),
                }),
            };
        }
        if Instant::now() >= deadline {
            let diag_json = tab.diagnostics().await;
            let js_errors: Vec<String> = diag_json["js_errors"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let last_failed = tab.last_failed_request().await;
            let last_dialog = tab.last_dialog_message().await;
            let timeout_diag = build_wait_timeout_diagnostic(
                spec,
                &eval.pending,
                &tab.url(),
                tab.graph(),
                &js_errors,
                last_failed.as_deref(),
                last_dialog.as_deref(),
            );
            return IpcResponse::Error {
                diagnostic: timeout_diag,
            };
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
