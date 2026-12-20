//! Unified cross-engine command dispatcher for `farsite-game-daemon`.

use crate::providers::CoreProviders;
use crate::registry::{
    AdapterFactory, AdapterRegistry, infer_engine_for_path, infer_engine_for_target,
};
use crate::session::GameSession;
use farsite_core::normalize_os_path;
use farsite_game_adapter::{AdapterDispatch, FrameCapture};
use farsite_game_proto::{
    ClockOp, DiagnosticCode, EntityRef, GameAssertOp, GameAssertReport, GameDiagnostic,
    GameEngineKind, GameIpcCommand, GameIpcRequest, GameIpcResponse, GameProbeOp,
    GAME_IPC_PROTOCOL_VERSION, LogLevel, TraceBundle, TraceDigest, WaitCondition, WaitGameSpec,
};
use farsite_game_semantic::{
    audit_ui, audit_wiring, build_world_map, compare_value, diff_snapshots, find_targets,
    zoom_snapshot,
};
use farsite_game_visual::{
    FilmstripConfig, LabelTarget, RenderedFrame, VisualDiffMode, analyze_filmstrip,
    annotate_frame_labels, compose_probe_strip, decode_image_to_frame, diff_baseline,
    optimize_frame, render_keyframe_strip,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use tokio::sync::Mutex;

pub struct GameDaemonState {
    sessions: Mutex<HashMap<String, GameSession>>,
    providers: CoreProviders,
    registry: AdapterRegistry,
}

impl GameDaemonState {
    pub fn new(providers: CoreProviders, adapter_factory: AdapterFactory) -> Self {
        Self::with_registry(providers, AdapterRegistry::from_factory(adapter_factory))
    }

    pub fn with_registry(providers: CoreProviders, registry: AdapterRegistry) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            providers,
            registry,
        }
    }

    pub async fn insert_session(&self, name: impl Into<String>, session: GameSession) {
        self.sessions.lock().await.insert(name.into(), session);
    }

    pub async fn dispatch(&self, request: GameIpcRequest) -> GameIpcResponse {
        let session_name = request
            .options
            .session
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let engine = request.options.engine.unwrap_or_default();

        match request.command {
            GameIpcCommand::DaemonStatus => {
                let count = self.sessions.lock().await.len();
                GameIpcResponse::Json {
                    value: json!({
                        "daemon": "farsite-game",
                        "protocol_version": GAME_IPC_PROTOCOL_VERSION,
                        "daemon_version": env!("CARGO_PKG_VERSION"),
                        "active_sessions": count,
                    }),
                }
            }
            GameIpcCommand::DaemonStop => GameIpcResponse::Text {
                content: "farsite-game daemon stopping".into(),
            },
            GameIpcCommand::SessionList => {
                let sessions = self.sessions.lock().await;
                let items: Vec<Value> = sessions
                    .iter()
                    .map(|(name, s)| {
                        json!({
                            "name": name,
                            "engine": s.adapter.engine_kind(),
                            "scene": s.snapshot.scene,
                            "tick": s.snapshot.clock.tick,
                            "capabilities": s.adapter.capabilities(),
                        })
                    })
                    .collect();
                GameIpcResponse::Json {
                    value: json!({ "sessions": items, "count": items.len() }),
                }
            }
            GameIpcCommand::SessionClose { name } => {
                let key = name.unwrap_or(session_name);
                let mut sessions = self.sessions.lock().await;
                let closed = if let Some(mut s) = sessions.remove(&key) {
                    let _ = s.adapter.detach().await;
                    true
                } else {
                    false
                };
                GameIpcResponse::Json {
                    value: json!({ "session": key, "closed": closed }),
                }
            }
            GameIpcCommand::Batch { steps } => {
                let mut results = Vec::with_capacity(steps.len());
                for mut step in steps {
                    if step.options.session.is_none() {
                        step.options.session = Some(session_name.clone());
                    }
                    let resp = Box::pin(self.dispatch(step)).await;
                    let is_err = matches!(resp, GameIpcResponse::Error { .. });
                    results.push(serde_json::to_value(&resp).unwrap_or_default());
                    if is_err {
                        return GameIpcResponse::Json {
                            value: json!({ "ok": false, "completed": results.len(), "steps": results }),
                        };
                    }
                }
                GameIpcResponse::Json {
                    value: json!({ "ok": true, "completed": results.len(), "steps": results }),
                }
            }
            GameIpcCommand::TraceInspect {
                file,
                failures_only,
            } => handle_trace_inspect(&file, failures_only),
            cmd => self.dispatch_session(&session_name, engine, cmd).await,
        }
    }

    async fn dispatch_session(
        &self,
        session_name: &str,
        engine: GameEngineKind,
        cmd: GameIpcCommand,
    ) -> GameIpcResponse {
        let mut sessions = self.sessions.lock().await;
        if matches!(cmd, GameIpcCommand::Targets)
            && engine == GameEngineKind::Auto
            && !sessions.contains_key(session_name)
        {
            let mut all_targets = Vec::new();
            for mut adapter in self.registry.create_all() {
                if let Ok(found) = adapter.targets().await {
                    all_targets.extend(found);
                }
            }
            return GameIpcResponse::Json {
                value: json!({ "targets": all_targets, "count": all_targets.len() }),
            };
        }

        if matches!(
            cmd,
            GameIpcCommand::Targets | GameIpcCommand::Launch(_) | GameIpcCommand::Attach { .. }
        ) && !sessions.contains_key(session_name)
        {
            let resolved_engine = if engine != GameEngineKind::Auto {
                engine
            } else {
                match &cmd {
                    GameIpcCommand::Attach { target } => infer_engine_for_target(target),
                    GameIpcCommand::Launch(cfg) => {
                        if cfg.engine != GameEngineKind::Auto {
                            cfg.engine
                        } else {
                            infer_engine_for_path(&cfg.target_path)
                        }
                    }
                    _ => GameEngineKind::Auto,
                }
            };
            let Some(adapter) = self.registry.create(resolved_engine) else {
                return err_resp(
                    DiagnosticCode::Unsupported,
                    format!("no adapter registered for engine {resolved_engine:?}"),
                );
            };
            sessions.insert(session_name.to_string(), GameSession::new(adapter));
        }

        let Some(session) = sessions.get_mut(session_name) else {
            return err_resp(
                DiagnosticCode::Detached,
                format!("session '{session_name}' is not attached; run launch or attach first"),
            );
        };

        let cmd_label = command_label(&cmd);
        let is_trace_ctrl = matches!(
            cmd,
            GameIpcCommand::TraceStart | GameIpcCommand::TraceStop { .. }
        );
        let resp = match cmd {
            GameIpcCommand::Targets => match session.adapter.targets().await {
                Ok(targets) => GameIpcResponse::Json {
                    value: json!({ "targets": targets, "count": targets.len() }),
                },
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            },
            GameIpcCommand::Launch(cfg) => match session.adapter.launch(cfg).await {
                Ok(target) => {
                    session.target = Some(target);
                    if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                        return GameIpcResponse::Error { diagnostic };
                    }
                    GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            },
            GameIpcCommand::Attach { target } => match session.adapter.attach(&target).await {
                Ok(info) => {
                    session.target = Some(info);
                    if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                        return GameIpcResponse::Error { diagnostic };
                    }
                    GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            },
            GameIpcCommand::Detach => match session.adapter.detach().await {
                Ok(()) => {
                    session.target = None;
                    GameIpcResponse::Json {
                        value: json!({ "detached": true }),
                    }
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            },
            GameIpcCommand::Map => {
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
            }
            GameIpcCommand::Zoom(scope) => {
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                match zoom_snapshot(&session.snapshot, &scope) {
                    Ok(view) => GameIpcResponse::Zoom(Box::new(view)),
                    Err(diagnostic) => GameIpcResponse::Error { diagnostic },
                }
            }
            GameIpcCommand::Find(query) => {
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                match find_targets(&session.snapshot, &query) {
                    Ok(hits) => GameIpcResponse::Json {
                        value: json!({
                            "query": query.query,
                            "tick": session.snapshot.clock.tick,
                            "count": hits.len(),
                            "hits": hits,
                        }),
                    },
                    Err(diagnostic) => GameIpcResponse::Error { diagnostic },
                }
            }
            GameIpcCommand::Inspect { target } => {
                if !target.matches_snapshot(&session.snapshot) {
                    return stale_resp(target);
                }
                match session.adapter.get_props(target.entity_id).await {
                    Ok(AdapterDispatch::Handled(props)) => GameIpcResponse::Json {
                        value: json!({ "ref": target, "properties": props }),
                    },
                    Ok(AdapterDispatch::UseCoreDefault) => {
                        if let Some(e) = session
                            .snapshot
                            .entities
                            .iter()
                            .find(|e| e.id == target.entity_id)
                        {
                            GameIpcResponse::Json {
                                value: json!({ "ref": target, "properties": e.properties }),
                            }
                        } else {
                            err_resp(DiagnosticCode::Detached, format!("entity {target} not found"))
                        }
                    }
                    Ok(AdapterDispatch::Unsupported(msg)) => {
                        err_resp(DiagnosticCode::Unsupported, msg)
                    }
                    Err(diagnostic) => GameIpcResponse::Error { diagnostic },
                }
            }
            GameIpcCommand::SetProp { target, key, value } => {
                if !target.matches_snapshot(&session.snapshot) {
                    return stale_resp(target);
                }
                let before = session.snapshot.clone();
                match session
                    .adapter
                    .set_prop(target.entity_id, &key, value)
                    .await
                {
                    Ok(AdapterDispatch::Handled(())) => {
                        if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                            return GameIpcResponse::Error { diagnostic };
                        }
                        let diff = diff_snapshots(&before, &session.snapshot, 0.01);
                        session.last_diff = Some(diff.clone());
                        GameIpcResponse::Diff {
                            diff: Box::new(diff),
                            filmstrip: None,
                            diagnostic: None,
                        }
                    }
                    Ok(AdapterDispatch::UseCoreDefault | AdapterDispatch::Unsupported(_)) => {
                        err_resp(DiagnosticCode::Unsupported, "set_prop unsupported by adapter")
                    }
                    Err(diagnostic) => GameIpcResponse::Error { diagnostic },
                }
            }
            GameIpcCommand::Call {
                target,
                method,
                args,
            } => match session.adapter.invoke(&target, &method, &args).await {
                Ok(AdapterDispatch::Handled(result)) => GameIpcResponse::Json {
                    value: json!({ "target": target, "method": method, "result": result }),
                },
                Ok(AdapterDispatch::UseCoreDefault) => {
                    err_resp(DiagnosticCode::Unsupported, "invoke unsupported")
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    err_resp(DiagnosticCode::Unsupported, msg)
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            },
            GameIpcCommand::UiAction { target, op } => {
                if !target.matches_snapshot(&session.snapshot) {
                    return stale_resp(target);
                }
                let before = session.snapshot.clone();
                match session.adapter.ui_action(target.entity_id, &op).await {
                    Ok(AdapterDispatch::Handled(())) => {}
                    Ok(AdapterDispatch::UseCoreDefault) => {
                        let Some(provider) = &self.providers.accessibility else {
                            return err_resp(
                                DiagnosticCode::Unsupported,
                                "no accessibility UI provider configured",
                            );
                        };
                        let Some(pid) = session.target_pid() else {
                            return err_resp(DiagnosticCode::Detached, "no target PID for UI action");
                        };
                        if let Err(diagnostic) =
                            provider.invoke_ui_action(pid, target.entity_id, &op)
                        {
                            return GameIpcResponse::Error { diagnostic };
                        }
                    }
                    Ok(AdapterDispatch::Unsupported(msg)) => {
                        return err_resp(DiagnosticCode::Unsupported, msg);
                    }
                    Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                }
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                let diff = diff_snapshots(&before, &session.snapshot, 0.01);
                session.last_diff = Some(diff.clone());
                GameIpcResponse::Diff {
                    diff: Box::new(diff),
                    filmstrip: None,
                    diagnostic: None,
                }
            }
            GameIpcCommand::Input { event, .. } => {
                let before = session.snapshot.clone();
                match session.adapter.send_input(&event).await {
                    Ok(AdapterDispatch::Handled(())) => {}
                    Ok(AdapterDispatch::UseCoreDefault) => {
                        let Some(provider) = &self.providers.os_input else {
                            return err_resp(
                                DiagnosticCode::Unsupported,
                                "no OS input provider configured",
                            );
                        };
                        if let Err(diagnostic) = provider.send_input(session.target_pid(), &event) {
                            return GameIpcResponse::Error { diagnostic };
                        }
                    }
                    Ok(AdapterDispatch::Unsupported(msg)) => {
                        return err_resp(DiagnosticCode::Unsupported, msg);
                    }
                    Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                }
                session.had_input = true;
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                let diff = diff_snapshots(&before, &session.snapshot, 0.01);
                session.last_diff = Some(diff.clone());
                GameIpcResponse::Diff {
                    diff: Box::new(diff),
                    filmstrip: None,
                    diagnostic: None,
                }
            }
            GameIpcCommand::Clock(op) => {
                let before = session.snapshot.clone();
                let is_step = matches!(op, ClockOp::Step { .. });
                match session.adapter.clock_op(&op).await {
                    Ok(AdapterDispatch::Handled(clock)) => {
                        session.snapshot.clock = clock.clone();
                        if is_step {
                            if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await
                            {
                                return GameIpcResponse::Error { diagnostic };
                            }
                            let diff = diff_snapshots(&before, &session.snapshot, 0.01);
                            session.last_diff = Some(diff.clone());
                            GameIpcResponse::Diff {
                                diff: Box::new(diff),
                                filmstrip: None,
                                diagnostic: None,
                            }
                        } else {
                            GameIpcResponse::Json {
                                value: serde_json::to_value(&clock).unwrap_or_default(),
                            }
                        }
                    }
                    Ok(AdapterDispatch::UseCoreDefault) => {
                        err_resp(DiagnosticCode::Unsupported, "clock control unsupported")
                    }
                    Ok(AdapterDispatch::Unsupported(msg)) => {
                        err_resp(DiagnosticCode::Unsupported, msg)
                    }
                    Err(diagnostic) => GameIpcResponse::Error { diagnostic },
                }
            }
            GameIpcCommand::Wait(spec) => evaluate_wait(session, &self.providers, &spec).await,
            GameIpcCommand::Assert { op, negate } => {
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                evaluate_assert(session, &op, negate)
            }
            GameIpcCommand::Probe(op) => handle_probe(session, &self.providers, &op).await,
            GameIpcCommand::Shot {
                annotate,
                format,
                out,
                base64,
            } => handle_shot(session, &self.providers, annotate, format, out.as_deref(), base64).await,
            GameIpcCommand::Buffers { kinds } => match session.adapter.capture_buffers(&kinds).await {
                Ok(AdapterDispatch::Handled(bufs)) => GameIpcResponse::Json {
                    value: json!({ "count": bufs.len(), "buffers": bufs }),
                },
                Ok(AdapterDispatch::UseCoreDefault) => {
                    err_resp(DiagnosticCode::Unsupported, "deep buffers unsupported")
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    err_resp(DiagnosticCode::Unsupported, msg)
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            },
            GameIpcCommand::DebugDraw { mode } => match session.adapter.set_debug_draw(mode).await {
                Ok(AdapterDispatch::Handled(())) => GameIpcResponse::Json {
                    value: json!({ "debug_draw": mode }),
                },
                Ok(AdapterDispatch::UseCoreDefault | AdapterDispatch::Unsupported(_)) => {
                    err_resp(DiagnosticCode::Unsupported, "debug_draw unsupported by adapter")
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            },
            GameIpcCommand::Filmstrip(opts) => {
                handle_filmstrip(session, &self.providers, &opts).await
            }
            GameIpcCommand::DiffShot {
                baseline,
                crisp_ui,
                threshold,
                out,
                base64,
            } => {
                handle_diff_shot(
                    session,
                    &self.providers,
                    &baseline,
                    crisp_ui,
                    threshold,
                    out.as_deref(),
                    base64,
                )
                .await
            }
            GameIpcCommand::AuditUi => {
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                let report = audit_ui(&session.snapshot);
                GameIpcResponse::Json {
                    value: serde_json::to_value(&report).unwrap_or_default(),
                }
            }
            GameIpcCommand::AuditWiring => {
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                let report = audit_wiring(
                    &session.snapshot,
                    session.last_diff.as_ref(),
                    session.had_input,
                );
                GameIpcResponse::Json {
                    value: serde_json::to_value(&report).unwrap_or_default(),
                }
            }
            GameIpcCommand::Diag => {
                if let Err(diagnostic) = session.refresh_snapshot(&self.providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                GameIpcResponse::Json {
                    value: json!({
                        "scene": session.snapshot.scene,
                        "tick": session.snapshot.clock.tick,
                        "capabilities": session.adapter.capabilities(),
                        "perf": session.snapshot.telemetry.perf,
                        "logs": session.snapshot.telemetry.logs,
                    }),
                }
            }
            GameIpcCommand::TraceStart => {
                session.active_trace = Some(TraceBundle {
                    session: session_name.to_string(),
                    engine: format!("{:?}", session.adapter.engine_kind()),
                    steps: Vec::new(),
                });
                GameIpcResponse::Json {
                    value: json!({ "tracing": true, "session": session_name }),
                }
            }
            GameIpcCommand::TraceStop { out } => {
                let Some(bundle) = session.active_trace.take() else {
                    return err_resp(
                        DiagnosticCode::InvalidQuery,
                        "no active trace on this session; run trace start first",
                    );
                };
                let p = normalize_os_path(&out);
                let serialized = match serde_json::to_vec_pretty(&bundle) {
                    Ok(b) => b,
                    Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
                };
                if let Err(e) = std::fs::write(&p, serialized) {
                    return err_resp(DiagnosticCode::EngineError, format!("write trace: {e}"));
                }
                let digest = build_trace_digest(
                    &bundle,
                    true,
                    Some(farsite_core::format_display_path(&p)),
                );
                GameIpcResponse::Json {
                    value: serde_json::to_value(&digest).unwrap_or_default(),
                }
            }
            GameIpcCommand::DaemonStatus
            | GameIpcCommand::DaemonStop
            | GameIpcCommand::SessionList
            | GameIpcCommand::SessionClose { .. }
            | GameIpcCommand::Batch { .. }
            | GameIpcCommand::TraceInspect { .. } => unreachable!(),
        };
        if !is_trace_ctrl && session.active_trace.is_some() {
            record_response_into_trace(session, cmd_label, &resp);
        }
        resp
    }
}

fn command_label(cmd: &GameIpcCommand) -> &'static str {
    match cmd {
        GameIpcCommand::Targets => "targets",
        GameIpcCommand::Launch(_) => "launch",
        GameIpcCommand::Attach { .. } => "attach",
        GameIpcCommand::Detach => "detach",
        GameIpcCommand::Map => "map",
        GameIpcCommand::Zoom(_) => "zoom",
        GameIpcCommand::Find(_) => "find",
        GameIpcCommand::Inspect { .. } => "inspect",
        GameIpcCommand::SetProp { .. } => "set",
        GameIpcCommand::Call { .. } => "call",
        GameIpcCommand::UiAction { .. } => "ui",
        GameIpcCommand::Input { .. } => "input",
        GameIpcCommand::Clock(_) => "clock",
        GameIpcCommand::Wait(_) => "wait",
        GameIpcCommand::Assert { .. } => "assert",
        GameIpcCommand::Probe(_) => "probe",
        GameIpcCommand::Shot { .. } => "shot",
        GameIpcCommand::Buffers { .. } => "buffers",
        GameIpcCommand::DebugDraw { .. } => "debug-draw",
        GameIpcCommand::Filmstrip(_) => "filmstrip",
        GameIpcCommand::DiffShot { .. } => "diff-shot",
        GameIpcCommand::AuditUi => "audit-ui",
        GameIpcCommand::AuditWiring => "audit-wiring",
        GameIpcCommand::Diag => "diag",
        _ => "other",
    }
}

fn record_response_into_trace(
    session: &mut GameSession,
    cmd_label: &str,
    resp: &GameIpcResponse,
) {
    let (passed, summary, diff, errors) = match resp {
        GameIpcResponse::Diff { diff, .. } => {
            let errs: Vec<String> = diff
                .errors_appeared
                .iter()
                .map(|e| e.message.clone())
                .collect();
            let sum = format!(
                "tick {}->{} moved={} props={} ui={} errs={}",
                diff.from_tick,
                diff.to_tick,
                diff.moved.len(),
                diff.property_changes.len(),
                diff.ui_changes.len(),
                errs.len()
            );
            (errs.is_empty(), sum, Some((**diff).clone()), errs)
        }
        GameIpcResponse::Error { diagnostic } => (
            false,
            diagnostic.message.clone(),
            None,
            vec![diagnostic.message.clone()],
        ),
        GameIpcResponse::Json { value } => {
            let failed = value.get("passed").and_then(Value::as_bool) == Some(false)
                || value.get("healthy").and_then(Value::as_bool) == Some(false)
                || value.get("ok").and_then(Value::as_bool) == Some(false);
            let sum = value
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| if failed { "check failed".into() } else { "ok".into() });
            let errs = if failed { vec![sum.clone()] } else { Vec::new() };
            (!failed, sum, None, errs)
        }
        _ => (true, "ok".into(), None, Vec::new()),
    };
    session.record_trace_step(cmd_label, passed, summary, diff, errors);
}

fn build_trace_digest(
    bundle: &TraceBundle,
    failures_only: bool,
    out_path: Option<String>,
) -> TraceDigest {
    let failed_steps = bundle.steps.iter().filter(|s| !s.passed).count();
    let highlights = if failures_only {
        bundle
            .steps
            .iter()
            .filter(|s| !s.passed)
            .take(10)
            .cloned()
            .collect()
    } else {
        bundle.steps.iter().take(20).cloned().collect()
    };
    TraceDigest {
        session: bundle.session.clone(),
        engine: bundle.engine.clone(),
        total_steps: bundle.steps.len(),
        failed_steps,
        out_path,
        highlights,
    }
}

fn handle_trace_inspect(file: &str, failures_only: bool) -> GameIpcResponse {
    let p = normalize_os_path(file);
    let raw = match std::fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) => return err_resp(DiagnosticCode::InvalidQuery, format!("read trace {file}: {e}")),
    };
    let bundle: TraceBundle = match serde_json::from_str(&raw) {
        Ok(b) => b,
        Err(e) => return err_resp(DiagnosticCode::InvalidQuery, format!("parse trace {file}: {e}")),
    };
    let digest = build_trace_digest(&bundle, failures_only, Some(farsite_core::format_display_path(&p)));
    GameIpcResponse::Json {
        value: serde_json::to_value(&digest).unwrap_or_default(),
    }
}

async fn evaluate_wait(
    session: &mut GameSession,
    providers: &CoreProviders,
    spec: &WaitGameSpec,
) -> GameIpcResponse {
    let start_tick = session.snapshot.clock.tick;
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_millis(spec.timeout_ms.min(120_000));
    loop {
        if let Err(diagnostic) = session.refresh_snapshot(providers).await {
            return GameIpcResponse::Error { diagnostic };
        }
        let matched: Vec<usize> = spec
            .conditions
            .iter()
            .enumerate()
            .filter(|(_, c)| wait_condition_met(session, start_tick, c))
            .map(|(idx, _)| idx)
            .collect();
        let ok = if spec.any {
            !matched.is_empty()
        } else {
            matched.len() == spec.conditions.len()
        };
        if ok {
            return GameIpcResponse::Json {
                value: json!({
                    "matched": true,
                    "matched_indices": matched,
                    "tick": session.snapshot.clock.tick,
                    "scene": session.snapshot.scene,
                }),
            };
        }
        let now = tokio::time::Instant::now();
        if spec.timeout_ms == 0 || now >= deadline {
            let last_err = session
                .snapshot
                .telemetry
                .logs
                .iter()
                .rev()
                .find(|l| l.level == LogLevel::Error)
                .map(|l| l.message.clone());
            return GameIpcResponse::Error {
                diagnostic: GameDiagnostic {
                    code: DiagnosticCode::Timeout,
                    message: format!(
                        "wait condition not met at scene='{}' tick={} (last_error={:?})",
                        session.snapshot.scene, session.snapshot.clock.tick, last_err
                    ),
                    target: None,
                },
            };
        }
        let step = (deadline - now).min(std::time::Duration::from_millis(25));
        tokio::time::sleep(step).await;
    }
}

fn wait_condition_met(session: &GameSession, start_tick: u64, cond: &WaitCondition) -> bool {
    let snap = &session.snapshot;
    match cond {
        WaitCondition::Scene { name } => snap.scene.eq_ignore_ascii_case(name),
        WaitCondition::UiText { text } => {
            let needle = text.to_ascii_lowercase();
            snap.ui.iter().any(|u| {
                u.name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&needle))
                    || u.value
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(&needle))
            })
        }
        WaitCondition::EntityExists { name } => snap
            .entities
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(name)),
        WaitCondition::Prop {
            target,
            key,
            op,
            value,
        } => snap
            .entities
            .iter()
            .find(|e| e.id == target.entity_id)
            .and_then(|e| e.properties.get(key))
            .is_some_and(|actual| compare_value(actual, *op, value)),
        WaitCondition::ErrorLog => snap
            .telemetry
            .logs
            .iter()
            .any(|l| l.level == LogLevel::Error),
        WaitCondition::Ticks { count } => snap.clock.tick.saturating_sub(start_tick) >= *count,
    }
}

fn evaluate_assert(session: &GameSession, op: &GameAssertOp, negate: bool) -> GameIpcResponse {
    let snap = &session.snapshot;
    let (raw_passed, detail, actual) = match op {
        GameAssertOp::Prop {
            target,
            key,
            op: cmp,
            value,
        } => {
            if !target.matches_snapshot(snap) {
                return stale_resp(*target);
            }
            let got = snap
                .entities
                .iter()
                .find(|e| e.id == target.entity_id)
                .and_then(|e| e.properties.get(key))
                .cloned();
            let ok = got
                .as_ref()
                .is_some_and(|v| compare_value(v, *cmp, value));
            (ok, format!("{target}.{key} {cmp:?} {value}"), got)
        }
        GameAssertOp::Exists { query, ui_only } => {
            let q = farsite_game_proto::FindGameQuery {
                query: query.clone(),
                ui_only: *ui_only,
                ..Default::default()
            };
            let count = find_targets(snap, &q).map(|h| h.len()).unwrap_or(0);
            (count > 0, format!("exists('{query}') -> {count}"), Some(json!(count)))
        }
        GameAssertOp::UiAuditClean => {
            let report = audit_ui(snap);
            (
                report.passed,
                format!("ui audit issues={}", report.issues.len()),
                Some(json!(report.issues.len())),
            )
        }
        GameAssertOp::WiringHealthy => {
            let report = audit_wiring(snap, session.last_diff.as_ref(), session.had_input);
            (
                report.healthy,
                format!("wiring issues={}", report.issues.len()),
                Some(json!(report.issues.len())),
            )
        }
        GameAssertOp::FpsMin { min_fps } => {
            let fps = snap.telemetry.perf.fps;
            let ok = fps.is_some_and(|v| v >= *min_fps);
            (ok, format!("fps >= {min_fps}"), json!(fps).into())
        }
        GameAssertOp::VramMax { max_mb } => {
            let vram = snap.telemetry.perf.vram_mb;
            let ok = vram.is_some_and(|v| v <= *max_mb);
            (ok, format!("vram_mb <= {max_mb}"), json!(vram).into())
        }
    };
    let passed = if negate { !raw_passed } else { raw_passed };
    let report = GameAssertReport {
        passed,
        detail,
        actual,
    };
    GameIpcResponse::Json {
        value: serde_json::to_value(&report).unwrap_or_default(),
    }
}

async fn handle_probe(
    session: &mut GameSession,
    providers: &CoreProviders,
    op: &GameProbeOp,
) -> GameIpcResponse {
    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
        return GameIpcResponse::Error { diagnostic };
    }
    match op {
        GameProbeOp::Point { x, y } => {
            let ui_hits: Vec<Value> = session
                .snapshot
                .ui
                .iter()
                .filter(|u| {
                    u.rect.is_some_and(|r| {
                        *x >= r.x && *x <= r.x + r.width && *y >= r.y && *y <= r.y + r.height
                    })
                })
                .map(|u| {
                    json!({
                        "ref": session.snapshot.entity_ref(u.id),
                        "domain": "ui",
                        "role": u.role,
                        "name": u.name,
                    })
                })
                .collect();
            let world_hits: Vec<Value> = match session.adapter.raycast(*x, *y).await {
                Ok(AdapterDispatch::Handled(hits)) => hits
                    .into_iter()
                    .map(|h| {
                        json!({
                            "ref": session.snapshot.entity_ref(h.entity_id),
                            "domain": "world",
                            "name": h.name,
                            "distance": h.distance,
                        })
                    })
                    .collect(),
                _ => Vec::new(),
            };
            GameIpcResponse::Json {
                value: json!({ "point": [x, y], "ui": ui_hits, "world": world_hits }),
            }
        }
        GameProbeOp::Refs {
            refs,
            padding,
            out,
            base64,
        } => {
            let Ok(frame) = capture_rendered_frame(session, providers).await else {
                return err_resp(
                    DiagnosticCode::Unsupported,
                    "no frame source available for probe micro-crops",
                );
            };
            let mut targets = Vec::new();
            for r in refs {
                if !r.matches_snapshot(&session.snapshot) {
                    return stale_resp(*r);
                }
                let rect = session
                    .snapshot
                    .ui
                    .iter()
                    .find(|u| u.id == r.entity_id)
                    .and_then(|u| u.rect)
                    .or_else(|| {
                        session
                            .snapshot
                            .entities
                            .iter()
                            .find(|e| e.id == r.entity_id)
                            .and_then(|e| e.screen_rect)
                    });
                if let Some(rect) = rect {
                    targets.push((r.to_string(), rect));
                }
            }
            let strip = match compose_probe_strip(&frame, &targets, *padding) {
                Ok(s) => s,
                Err(e) => return err_resp(DiagnosticCode::InvalidQuery, e.to_string()),
            };
            let encoded = match optimize_frame(&strip, farsite_game_proto::ShotFormat::Png, 85, None, None) {
                Ok(opt) => opt,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
            let out_path = if let Some(path) = out {
                let p = normalize_os_path(path);
                if let Err(e) = std::fs::write(&p, &encoded.bytes) {
                    return err_resp(DiagnosticCode::EngineError, format!("write probe strip: {e}"));
                }
                Some(farsite_core::format_display_path(&p))
            } else {
                None
            };
            GameIpcResponse::Json {
                value: json!({
                    "count": targets.len(),
                    "width": encoded.width,
                    "height": encoded.height,
                    "out": out_path,
                    "base64": base64.then(|| encoded.to_base64()),
                }),
            }
        }
    }
}

async fn handle_shot(
    session: &mut GameSession,
    providers: &CoreProviders,
    annotate: bool,
    format: farsite_game_proto::ShotFormat,
    out: Option<&str>,
    base64: bool,
) -> GameIpcResponse {
    let mut frame = match capture_rendered_frame(session, providers).await {
        Ok(f) => f,
        Err(diag) => return GameIpcResponse::Error { diagnostic: diag },
    };
    if annotate {
        let mut labels: Vec<LabelTarget> = session
            .snapshot
            .ui
            .iter()
            .filter_map(|u| {
                u.rect.map(|rect| LabelTarget {
                    label: session.snapshot.entity_ref(u.id).to_string(),
                    rect,
                    occluded: false,
                })
            })
            .collect();
        for e in &session.snapshot.entities {
            if let Some(rect) = e.screen_rect {
                labels.push(LabelTarget {
                    label: session.snapshot.entity_ref(e.id).to_string(),
                    rect,
                    occluded: !e.in_frustum,
                });
            }
        }
        annotate_frame_labels(&mut frame, &labels);
    }
    let opt = match optimize_frame(&frame, format, 82, None, None) {
        Ok(o) => o,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    let out_path = if let Some(raw) = out {
        let p = normalize_os_path(raw);
        if let Err(e) = std::fs::write(&p, &opt.bytes) {
            return err_resp(DiagnosticCode::EngineError, format!("write shot: {e}"));
        }
        Some(farsite_core::format_display_path(&p))
    } else {
        None
    };
    GameIpcResponse::Json {
        value: json!({
            "width": opt.width,
            "height": opt.height,
            "bytes": opt.encoded_bytes,
            "mime": opt.mime,
            "out": out_path,
            "base64": base64.then(|| opt.to_base64()),
        }),
    }
}

async fn handle_filmstrip(
    session: &mut GameSession,
    providers: &CoreProviders,
    opts: &farsite_game_proto::FilmstripOptions,
) -> GameIpcResponse {
    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
        return GameIpcResponse::Error { diagnostic };
    }
    let roi = if let Some(target) = opts.target {
        if !target.matches_snapshot(&session.snapshot) {
            return stale_resp(target);
        }
        session
            .snapshot
            .ui
            .iter()
            .find(|u| u.id == target.entity_id)
            .and_then(|u| u.rect)
            .or_else(|| {
                session
                    .snapshot
                    .entities
                    .iter()
                    .find(|e| e.id == target.entity_id)
                    .and_then(|e| e.screen_rect)
            })
    } else {
        opts.roi
    };
    let count = opts.frames.unwrap_or(5).clamp(2, 60) as usize;
    let step_ms = (opts.duration_ms / (count.saturating_sub(1).max(1) as u64)).max(16);
    let mut samples = Vec::with_capacity(count);
    for i in 0..count {
        match capture_rendered_frame(session, providers).await {
            Ok(frame) => samples.push((i as u64 * step_ms, frame)),
            Err(diag) => return GameIpcResponse::Error { diagnostic: diag },
        }
    }
    let mut layout = Vec::new();
    for u in &session.snapshot.ui {
        if let Some(r) = u.rect {
            layout.push((session.snapshot.entity_ref(u.id), r));
        }
    }
    for e in &session.snapshot.entities {
        if let Some(r) = e.screen_rect {
            layout.push((session.snapshot.entity_ref(e.id), r));
        }
    }
    let cfg = FilmstripConfig {
        roi,
        ..FilmstripConfig::default()
    };
    let mut out = match analyze_filmstrip(&samples, &cfg, &layout) {
        Ok(o) => o,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    if let Some(ref strip_path) = opts.strip_out {
        let strip = match render_keyframe_strip(&out.retained_frames, 320) {
            Ok(s) => s,
            Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
        };
        let encoded = match optimize_frame(&strip, farsite_game_proto::ShotFormat::Png, 85, None, None) {
            Ok(enc) => enc,
            Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
        };
        let p = normalize_os_path(strip_path);
        if let Err(e) = std::fs::write(&p, &encoded.bytes) {
            return err_resp(DiagnosticCode::EngineError, format!("write strip: {e}"));
        }
        out.report.strip_path = Some(farsite_core::format_display_path(&p));
    }
    GameIpcResponse::Json {
        value: serde_json::to_value(&out.report).unwrap_or_default(),
    }
}

async fn handle_diff_shot(
    session: &mut GameSession,
    providers: &CoreProviders,
    baseline_path: &str,
    crisp_ui: bool,
    threshold: f64,
    out: Option<&str>,
    base64: bool,
) -> GameIpcResponse {
    let base_bytes = match std::fs::read(normalize_os_path(baseline_path)) {
        Ok(b) => b,
        Err(e) => return err_resp(DiagnosticCode::InvalidQuery, format!("read baseline: {e}")),
    };
    let expected = match decode_image_to_frame(&base_bytes) {
        Ok(f) => f,
        Err(e) => return err_resp(DiagnosticCode::InvalidQuery, e.to_string()),
    };
    let actual = match capture_rendered_frame(session, providers).await {
        Ok(f) => f,
        Err(diag) => return GameIpcResponse::Error { diagnostic: diag },
    };
    let mode = if crisp_ui {
        VisualDiffMode::Crisp2dUi
    } else {
        VisualDiffMode::Perceptual3d
    };
    let (report, highlight) = match diff_baseline(&expected, &actual, mode, threshold) {
        Ok(r) => r,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    let mut out_path = None;
    let mut b64 = None;
    if let Some(hl) = highlight
        && (out.is_some() || base64)
        && let Ok(enc) = optimize_frame(&hl, farsite_game_proto::ShotFormat::Png, 85, None, None)
    {
        if let Some(raw) = out {
            let p = normalize_os_path(raw);
            if let Err(e) = std::fs::write(&p, &enc.bytes) {
                return err_resp(DiagnosticCode::EngineError, format!("write diff: {e}"));
            }
            out_path = Some(farsite_core::format_display_path(&p));
        }
        if base64 {
            b64 = Some(enc.to_base64());
        }
    }
    GameIpcResponse::Json {
        value: json!({
            "passed": report.matched,
            "matched": report.matched,
            "mode": report.mode,
            "dissimilarity": report.dissimilarity,
            "changed_pct": report.changed_pct,
            "diff_boxes": report.diff_boxes,
            "out": out_path,
            "base64": b64,
        }),
    }
}

async fn capture_rendered_frame(
    session: &mut GameSession,
    providers: &CoreProviders,
) -> Result<RenderedFrame, GameDiagnostic> {
    match session.adapter.capture_frame().await? {
        AdapterDispatch::Handled(FrameCapture::Rgba {
            width,
            height,
            bytes,
        }) => Ok(RenderedFrame {
            width,
            height,
            rgba: bytes,
        }),
        AdapterDispatch::Handled(FrameCapture::External(
            farsite_game_proto::PluginFramePayload::FilePath { path, .. },
        )) => {
            let bytes = std::fs::read(normalize_os_path(&path)).map_err(|e| GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: format!("read frame file {path}: {e}"),
                target: None,
            })?;
            decode_image_to_frame(&bytes).map_err(|e| GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: e.to_string(),
                target: None,
            })
        }
        AdapterDispatch::Handled(FrameCapture::External(
            farsite_game_proto::PluginFramePayload::SharedMemory { .. }
            | farsite_game_proto::PluginFramePayload::GpuHandle { .. },
        )) => Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: "shared-memory / GPU-handle plugin frame reader lands with ExternalPluginAdapter in Phase 7".into(),
            target: None,
        }),
        AdapterDispatch::UseCoreDefault => {
            let Some(compositor) = &providers.compositor else {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::Unsupported,
                    message: "no compositor capture provider configured".into(),
                    target: None,
                });
            };
            let Some(pid) = session.target_pid() else {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: "no target PID available for compositor capture".into(),
                    target: None,
                });
            };
            compositor.capture_window_rgba(pid)
        }
        AdapterDispatch::Unsupported(message) => Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message,
            target: None,
        }),
    }
}

fn stale_resp(target: EntityRef) -> GameIpcResponse {
    GameIpcResponse::Error {
        diagnostic: GameDiagnostic {
            code: DiagnosticCode::StaleRef,
            message: format!("stale entity ref {target}; refresh map/find for current tick"),
            target: Some(target),
        },
    }
}

fn err_resp(code: DiagnosticCode, message: impl Into<String>) -> GameIpcResponse {
    GameIpcResponse::Error {
        diagnostic: GameDiagnostic {
            code,
            message: message.into(),
            target: None,
        },
    }
}
