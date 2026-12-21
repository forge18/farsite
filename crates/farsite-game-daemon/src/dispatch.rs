//! Unified cross-engine command dispatcher for `farsite-game-daemon`.

use crate::providers::CoreProviders;
use crate::registry::{
    AdapterFactory, AdapterRegistry, infer_engine_for_path, infer_engine_for_target,
};
use crate::session::GameSession;
use farsite_core::normalize_os_path;
use farsite_game_adapter::{AdapterDispatch, FrameCapture};
use farsite_game_proto::{
    AudioAssertKind, AudioOp, AudioSnapshot, BufferKind, ClockOp, DiagnosticCode, EntityRef,
    GAME_IPC_PROTOCOL_VERSION, GameAssertOp, GameAssertReport, GameDiagnostic, GameEngineKind,
    GameIpcCommand, GameIpcRequest, GameIpcResponse, GameProbeOp, InputEvent, LogLevel, Rect,
    TraceBundle, TraceDigest, WaitCondition, WaitGameSpec, encode_wav_pcm16,
};
use farsite_game_semantic::{
    audit_ui, audit_wiring, build_world_map, compare_value, diff_snapshots, find_targets,
    zoom_snapshot,
};
use farsite_game_visual::{
    FilmstripConfig, FilmstripSession, LabelTarget, RenderedFrame, VisualDiffMode,
    annotate_frame_labels, compose_probe_strip, crop_frame, decode_image_to_frame,
    diff_baseline_masked, optimize_frame, render_keyframe_strip, sample_pixel_rgba,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::Mutex;

pub struct GameDaemonState {
    sessions: Mutex<HashMap<String, Arc<Mutex<GameSession>>>>,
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
        self.sessions
            .lock()
            .await
            .insert(name.into(), Arc::new(Mutex::new(session)));
    }

    /// Gracefully detach all live sessions on daemon shutdown.
    pub async fn detach_all_sessions(&self) {
        let all: Vec<Arc<Mutex<GameSession>>> = {
            let mut map = self.sessions.lock().await;
            map.drain().map(|(_, s)| s).collect()
        };
        for sess in all {
            let mut s = sess.lock().await;
            let _ = s.adapter.detach().await;
        }
    }

    /// Detach and remove sessions whose game PID exited or whose idle time exceeded `idle_timeout`.
    pub async fn reap_stale_sessions(&self, idle_timeout: std::time::Duration) -> usize {
        let snapshot: Vec<(String, Arc<Mutex<GameSession>>)> = {
            let map = self.sessions.lock().await;
            map.iter()
                .map(|(k, v)| (k.clone(), Arc::clone(v)))
                .collect()
        };
        let mut stale_keys = Vec::new();
        for (name, sess_arc) in snapshot {
            let Ok(s) = sess_arc.try_lock() else {
                continue; // actively executing a command
            };
            let expired = s.last_activity.elapsed() > idle_timeout;
            let dead_pid = s.target_pid().is_some_and(|pid| {
                self.providers
                    .telemetry
                    .as_ref()
                    .is_some_and(|t| !t.is_process_alive(pid))
            });
            if expired || dead_pid {
                stale_keys.push(name);
            }
        }
        let mut reaped = 0usize;
        for key in stale_keys {
            let removed = self.sessions.lock().await.remove(&key);
            if let Some(sess_arc) = removed {
                let mut s = sess_arc.lock().await;
                let _ = s.adapter.detach().await;
                reaped += 1;
            }
        }
        reaped
    }

    pub async fn dispatch(&self, request: GameIpcRequest) -> GameIpcResponse {
        self.dispatch_with_cwd(request, None).await
    }

    pub async fn dispatch_with_cwd(
        &self,
        request: GameIpcRequest,
        caller_cwd: Option<&str>,
    ) -> GameIpcResponse {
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
                let entries: Vec<(String, Arc<Mutex<GameSession>>)> = {
                    let map = self.sessions.lock().await;
                    map.iter()
                        .map(|(k, v)| (k.clone(), Arc::clone(v)))
                        .collect()
                };
                let mut items = Vec::with_capacity(entries.len());
                for (name, sess_arc) in entries {
                    if let Ok(s) = sess_arc.try_lock() {
                        items.push(json!({
                            "name": name,
                            "engine": s.adapter.engine_kind(),
                            "scene": s.snapshot.scene,
                            "tick": s.snapshot.clock.tick,
                            "capabilities": s.adapter.capabilities(),
                        }));
                    } else {
                        items.push(json!({
                            "name": name,
                            "busy": true,
                        }));
                    }
                }
                GameIpcResponse::Json {
                    value: json!({ "sessions": items, "count": items.len() }),
                }
            }
            GameIpcCommand::SessionClose { name } => {
                let key = name.unwrap_or(session_name);
                let removed = self.sessions.lock().await.remove(&key);
                let closed = if let Some(sess_arc) = removed {
                    let mut s = sess_arc.lock().await;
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
                    let resp = Box::pin(self.dispatch_with_cwd(step, caller_cwd)).await;
                    let failed = response_is_failure(&resp);
                    results.push(serde_json::to_value(&resp).unwrap_or_default());
                    if failed {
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
            } => handle_trace_inspect(&file, caller_cwd, failures_only),
            GameIpcCommand::Targets => self.handle_targets(engine).await,
            cmd => {
                self.dispatch_session(&session_name, engine, cmd, caller_cwd)
                    .await
            }
        }
    }

    async fn handle_targets(&self, engine: GameEngineKind) -> GameIpcResponse {
        if engine == GameEngineKind::Auto {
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
        let Some(mut adapter) = self.registry.create(engine) else {
            return err_resp(
                DiagnosticCode::Unsupported,
                format!("no adapter registered for engine {engine:?}"),
            );
        };
        match adapter.targets().await {
            Ok(targets) => GameIpcResponse::Json {
                value: json!({ "targets": targets, "count": targets.len() }),
            },
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        }
    }

    async fn dispatch_session(
        &self,
        session_name: &str,
        engine: GameEngineKind,
        cmd: GameIpcCommand,
        caller_cwd: Option<&str>,
    ) -> GameIpcResponse {
        let mut created_fresh = false;
        let session_arc = if matches!(
            cmd,
            GameIpcCommand::Launch(_) | GameIpcCommand::Attach { .. }
        ) {
            let resolved_engine = if engine != GameEngineKind::Auto {
                engine
            } else {
                match &cmd {
                    GameIpcCommand::Attach { target } => infer_engine_for_target(target),
                    GameIpcCommand::Launch(cfg) => {
                        if cfg.engine != GameEngineKind::Auto {
                            cfg.engine
                        } else {
                            let abs = if cfg.target_path.is_empty() {
                                cfg.target_path.clone()
                            } else {
                                resolve_path(caller_cwd, &cfg.target_path)
                                    .to_string_lossy()
                                    .to_string()
                            };
                            infer_engine_for_path(&abs)
                        }
                    }
                    _ => GameEngineKind::Auto,
                }
            };

            let existing_opt = self.sessions.lock().await.get(session_name).cloned();
            let need_replace = match existing_opt {
                None => true,
                Some(ref existing_arc) => {
                    let existing = existing_arc.lock().await;
                    existing.target.is_none()
                        || (resolved_engine != GameEngineKind::Auto
                            && existing.adapter.engine_kind() != resolved_engine)
                }
            };
            if need_replace {
                if let Some(prev_arc) = self.sessions.lock().await.remove(session_name) {
                    let mut prev = prev_arc.lock().await;
                    let _ = prev.adapter.detach().await;
                }
                let Some(adapter) = self.registry.create(resolved_engine) else {
                    return err_resp(
                        DiagnosticCode::Unsupported,
                        format!("no adapter registered for engine {resolved_engine:?}"),
                    );
                };
                let fresh = Arc::new(Mutex::new(GameSession::new(adapter)));
                self.sessions
                    .lock()
                    .await
                    .insert(session_name.to_string(), Arc::clone(&fresh));
                created_fresh = true;
                fresh
            } else {
                existing_opt.unwrap()
            }
        } else {
            let Some(arc) = self.sessions.lock().await.get(session_name).cloned() else {
                return err_resp(
                    DiagnosticCode::Detached,
                    format!("session '{session_name}' is not attached; run launch or attach first"),
                );
            };
            arc
        };

        let cmd_label = command_label(&cmd);
        let is_trace_ctrl = matches!(
            cmd,
            GameIpcCommand::TraceStart | GameIpcCommand::TraceStop { .. }
        );
        let is_detach = matches!(cmd, GameIpcCommand::Detach);
        let resp = {
            let mut session = session_arc.lock().await;
            session.touch();
            let resp =
                execute_session_cmd(&mut session, session_name, &self.providers, cmd, caller_cwd)
                    .await;
            if !is_trace_ctrl && session.active_trace.is_some() {
                record_response_into_trace(&mut session, cmd_label, &resp);
            }
            resp
        };
        let should_remove = (is_detach && !matches!(resp, GameIpcResponse::Error { .. }))
            || (created_fresh && matches!(resp, GameIpcResponse::Error { .. }));
        if should_remove {
            self.sessions.lock().await.remove(session_name);
        }
        resp
    }
}

async fn execute_session_cmd(
    session: &mut GameSession,
    session_name: &str,
    providers: &CoreProviders,
    cmd: GameIpcCommand,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    match cmd {
        GameIpcCommand::Targets => match session.adapter.targets().await {
            Ok(targets) => GameIpcResponse::Json {
                value: json!({ "targets": targets, "count": targets.len() }),
            },
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Launch(mut cfg) => {
            if !cfg.target_path.is_empty() {
                let resolved = resolve_path(caller_cwd, &cfg.target_path);
                cfg.target_path = resolved.to_string_lossy().to_string();
            }
            match session.adapter.launch(cfg).await {
                Ok(target) => {
                    session.target = Some(target);
                    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                        let _ = session.adapter.detach().await;
                        session.target = None;
                        return GameIpcResponse::Error { diagnostic };
                    }
                    GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
                }
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Attach { target } => match session.adapter.attach(&target).await {
            Ok(info) => {
                session.target = Some(info);
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    let _ = session.adapter.detach().await;
                    session.target = None;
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
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
        }
        GameIpcCommand::Zoom(mut scope) => {
            if let farsite_game_proto::ZoomScope::Entity { target } = scope {
                if !target.matches_snapshot(&session.snapshot) {
                    return stale_resp(target);
                }
                let prev_epoch = session.snapshot.scene_epoch;
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                if session.snapshot.scene_epoch != prev_epoch {
                    return stale_resp(target);
                }
                scope = farsite_game_proto::ZoomScope::Entity {
                    target: session.snapshot.entity_ref(target.entity_id),
                };
            } else if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            match zoom_snapshot(&session.snapshot, &scope) {
                Ok(view) => GameIpcResponse::Zoom(Box::new(view)),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Find(mut query) => {
            if let Some(near) = query.near {
                if !near.matches_snapshot(&session.snapshot) {
                    return stale_resp(near);
                }
                let prev_epoch = session.snapshot.scene_epoch;
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                if session.snapshot.scene_epoch != prev_epoch {
                    return stale_resp(near);
                }
                query.near = Some(session.snapshot.entity_ref(near.entity_id));
            } else if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let hits_res = match session.adapter.find_entities(&query).await {
                Ok(AdapterDispatch::Handled(ents)) if !query.ui_only => {
                    let hits: Vec<farsite_game_proto::FindGameHit> = ents
                        .into_iter()
                        .take(query.limit.max(1))
                        .map(|e| farsite_game_proto::FindGameHit {
                            r#ref: session.snapshot.entity_ref(e.id),
                            domain: "world".into(),
                            kind: e.kind,
                            label: e.name,
                            score: 100,
                            rect: e.screen_rect,
                            distance: e.distance_to_camera,
                        })
                        .collect();
                    if query.strict && hits.len() != 1 {
                        Err(GameDiagnostic {
                            code: DiagnosticCode::InvalidQuery,
                            message: format!(
                                "strict find '{}' expected 1 target, found {}",
                                query.query,
                                hits.len()
                            ),
                            target: None,
                        })
                    } else {
                        Ok(hits)
                    }
                }
                _ => find_targets(&session.snapshot, &query),
            };
            match hits_res {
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
                    if let Some(props) = lookup_snapshot_props(&session.snapshot, target.entity_id)
                    {
                        GameIpcResponse::Json {
                            value: json!({ "ref": target, "properties": props }),
                        }
                    } else {
                        err_resp(
                            DiagnosticCode::Detached,
                            format!("entity {target} not found"),
                        )
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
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
                    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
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
                Ok(AdapterDispatch::UseCoreDefault | AdapterDispatch::Unsupported(_)) => err_resp(
                    DiagnosticCode::Unsupported,
                    "set_prop unsupported by adapter",
                ),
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
            Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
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
                    let Some(provider) = &providers.accessibility else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "no accessibility UI provider configured",
                        );
                    };
                    let Some(pid) = session.target_pid() else {
                        return err_resp(DiagnosticCode::Detached, "no target PID for UI action");
                    };
                    if let Err(diagnostic) = provider.invoke_ui_action(pid, target.entity_id, &op) {
                        return GameIpcResponse::Error { diagnostic };
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    return err_resp(DiagnosticCode::Unsupported, msg);
                }
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            }
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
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
        GameIpcCommand::Input {
            event,
            filmstrip,
            watch,
        } => {
            let mut watch_ids = Vec::new();
            for spec in &watch {
                if let Some((ref_str, _)) = spec.rsplit_once(':')
                    && let Ok(r) = ref_str.parse::<EntityRef>()
                {
                    if !r.matches_snapshot(&session.snapshot) {
                        return stale_resp(r);
                    }
                    watch_ids.push(r.entity_id);
                }
            }
            let before = session.snapshot.clone();
            let before_frame = if filmstrip.is_some() {
                capture_rendered_frame(session, providers).await.ok()
            } else {
                None
            };
            match session.adapter.send_input(&event).await {
                Ok(AdapterDispatch::Handled(())) => {}
                Ok(AdapterDispatch::UseCoreDefault) => {
                    let Some(provider) = &providers.os_input else {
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
            if let Some(ref mut rec) = session.recorded_inputs {
                rec.push((session.snapshot.clock.tick, event.clone()));
            }
            session.had_input = true;
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            if !watch_ids.is_empty()
                && let Ok(AdapterDispatch::Handled(watched_map)) =
                    session.adapter.watch_props(&watch_ids).await
            {
                for (eid, props) in watched_map {
                    if let Some(ent) = session.snapshot.entities.iter_mut().find(|e| e.id == eid) {
                        for (k, v) in props {
                            ent.properties.insert(k, v);
                        }
                    }
                }
            }
            let mut diff = diff_snapshots(&before, &session.snapshot, 0.01);
            if !watch.is_empty() {
                append_watchlist_deltas(&before, &session.snapshot, &watch, &mut diff);
            }
            let fs_report = if let (Some(opts), Some(f0)) = (filmstrip, before_frame) {
                let layout = collect_layout_targets(&session.snapshot);
                let cfg = FilmstripConfig {
                    roi: opts.roi,
                    ..FilmstripConfig::default()
                };
                let mut fs = FilmstripSession::new(f0.width, f0.height, cfg, layout);
                let _ = fs.push_rgba(0, f0.width, &f0.rgba);
                let extra_frames = opts.frames.unwrap_or(4).clamp(3, 16) as usize - 1;
                let step_ms = if opts.duration_ms == 0 {
                    0
                } else {
                    (opts.duration_ms / (extra_frames as u64)).max(16)
                };
                let start = tokio::time::Instant::now();
                for i in 1..=extra_frames {
                    if step_ms > 0 {
                        tokio::time::sleep_until(
                            start + std::time::Duration::from_millis(i as u64 * step_ms),
                        )
                        .await;
                    }
                    let ts_ms = if step_ms == 0 {
                        i as u64 * 16
                    } else {
                        start.elapsed().as_millis() as u64
                    };
                    if let Ok(fi) = capture_rendered_frame(session, providers).await {
                        let _ = fs.push_rgba(ts_ms, fi.width, &fi.rgba);
                    }
                }
                fs.finish().ok().map(|o| Box::new(o.report))
            } else {
                None
            };
            session.last_diff = Some(diff.clone());
            session.last_input_diff = Some(diff.clone());
            GameIpcResponse::Diff {
                diff: Box::new(diff),
                filmstrip: fs_report,
                diagnostic: None,
            }
        }
        GameIpcCommand::InputGamepadReadTarget => {
            let Some(pid) = session.target_pid() else {
                return err_resp(
                    DiagnosticCode::Detached,
                    "gamepad read requires the attached game PID",
                );
            };
            GameIpcResponse::Json {
                value: json!({ "pid": pid }),
            }
        }
        GameIpcCommand::InputRecordStart => {
            session.recorded_inputs = Some(Vec::new());
            GameIpcResponse::Json {
                value: json!({ "recording_input": true, "session": session_name }),
            }
        }
        GameIpcCommand::InputRecordStop { out } => {
            let Some(events) = session.recorded_inputs.take() else {
                return err_resp(
                    DiagnosticCode::InvalidQuery,
                    "no active input recording on this session; run input record start first",
                );
            };
            let p = resolve_path(caller_cwd, &out);
            let payload = json!({
                "session": session_name,
                "count": events.len(),
                "events": events.iter().map(|(tick, ev)| json!({ "tick": tick, "event": ev })).collect::<Vec<_>>(),
            });
            let bytes = match serde_json::to_vec_pretty(&payload) {
                Ok(b) => b,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
            if let Err(e) = std::fs::write(&p, bytes) {
                return err_resp(
                    DiagnosticCode::EngineError,
                    format!("write input recording: {e}"),
                );
            }
            GameIpcResponse::Json {
                value: json!({
                    "count": events.len(),
                    "out": farsite_core::format_display_path(&p),
                }),
            }
        }
        GameIpcCommand::InputReplay { file } => {
            let p = resolve_path(caller_cwd, &file);
            let raw = match std::fs::read_to_string(&p) {
                Ok(s) => s,
                Err(e) => {
                    return err_resp(
                        DiagnosticCode::InvalidQuery,
                        format!("read input recording {file}: {e}"),
                    );
                }
            };
            let parsed: Value = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    return err_resp(
                        DiagnosticCode::InvalidQuery,
                        format!("parse input recording {file}: {e}"),
                    );
                }
            };
            let Some(arr) = parsed.get("events").and_then(Value::as_array) else {
                return err_resp(
                    DiagnosticCode::InvalidQuery,
                    "input recording missing 'events' array",
                );
            };
            let before = session.snapshot.clone();
            let mut replayed = 0usize;
            let mut prev_tick: Option<u64> = None;
            for item in arr {
                if let Some(tick) = item.get("tick").and_then(Value::as_u64) {
                    if let Some(pt) = prev_tick
                        && tick > pt
                    {
                        let delta_ms = (tick - pt).min(120) * 16;
                        tokio::time::sleep(std::time::Duration::from_millis(delta_ms)).await;
                    }
                    prev_tick = Some(tick);
                }
                let ev_val = item.get("event").unwrap_or(item);
                let ev: InputEvent = match serde_json::from_value(ev_val.clone()) {
                    Ok(ev) => ev,
                    Err(e) => {
                        return err_resp(
                            DiagnosticCode::InvalidQuery,
                            format!("invalid event #{replayed} in {file}: {e}"),
                        );
                    }
                };
                match session.adapter.send_input(&ev).await {
                    Ok(AdapterDispatch::Handled(())) => {}
                    Ok(AdapterDispatch::UseCoreDefault) => {
                        let Some(provider) = &providers.os_input else {
                            return err_resp(
                                DiagnosticCode::Unsupported,
                                "no OS input provider configured",
                            );
                        };
                        if let Err(diagnostic) = provider.send_input(session.target_pid(), &ev) {
                            return GameIpcResponse::Error { diagnostic };
                        }
                    }
                    Ok(AdapterDispatch::Unsupported(msg)) => {
                        return err_resp(DiagnosticCode::Unsupported, msg);
                    }
                    Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                }
                replayed += 1;
            }
            session.had_input = true;
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let diff = diff_snapshots(&before, &session.snapshot, 0.01);
            session.last_diff = Some(diff.clone());
            session.last_input_diff = Some(diff.clone());
            GameIpcResponse::Json {
                value: json!({
                    "replayed": replayed,
                    "file": farsite_core::format_display_path(&p),
                    "diff": diff,
                }),
            }
        }
        GameIpcCommand::Audio(op) => handle_audio(session, providers, &op, caller_cwd).await,
        GameIpcCommand::Clock(op) => {
            let before = session.snapshot.clone();
            let is_step = matches!(op, ClockOp::Step { .. });
            let is_status = matches!(op, ClockOp::Status);
            match session.adapter.clock_op(&op).await {
                Ok(AdapterDispatch::Handled(clock)) => {
                    session.snapshot.clock = clock.clone();
                    if is_step {
                        if let Err(diagnostic) = session.refresh_snapshot(providers).await {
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
                Ok(AdapterDispatch::UseCoreDefault) if is_status => {
                    let observed = session.snapshot.telemetry.perf.engine_frame.is_some();
                    if observed && let Err(diagnostic) = session.refresh_snapshot(providers).await {
                        return GameIpcResponse::Error { diagnostic };
                    }
                    let wall = session.wall_clock_state();
                    session.snapshot.clock = wall.clone();
                    GameIpcResponse::Json {
                        value: if observed {
                            json!({"engine_frame": session.snapshot.telemetry.perf.engine_frame,
                                            "wall_time_secs": wall.sim_time_secs, "control_supported": false})
                        } else {
                            serde_json::to_value(&wall).unwrap_or_default()
                        },
                    }
                }
                Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                    DiagnosticCode::Unsupported,
                    "clock control unsupported by adapter (wall-clock status only)",
                ),
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::Wait(spec) => evaluate_wait(session, providers, &spec).await,
        GameIpcCommand::Assert { mut op, negate } => {
            if let GameAssertOp::Prop { target, .. } = op {
                if !target.matches_snapshot(&session.snapshot) {
                    return stale_resp(target);
                }
                let prev_epoch = session.snapshot.scene_epoch;
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                if session.snapshot.scene_epoch != prev_epoch {
                    return stale_resp(target);
                }
                if let GameAssertOp::Prop {
                    target: ref mut t, ..
                } = op
                {
                    *t = session.snapshot.entity_ref(target.entity_id);
                }
                // Hydrate live properties for the target entity so lazy-property adapters
                // (Godot, Unity SDB, Unreal Remote Control) reflect engine-side mutations.
                if let Ok(AdapterDispatch::Handled(props)) =
                    session.adapter.get_props(target.entity_id).await
                    && let Some(ent) = session
                        .snapshot
                        .entities
                        .iter_mut()
                        .find(|e| e.id == target.entity_id)
                {
                    for (k, v) in props {
                        ent.properties.insert(k, v);
                    }
                }
            } else if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            evaluate_assert(session, providers, &op, negate, caller_cwd).await
        }
        GameIpcCommand::Probe(op) => handle_probe(session, providers, &op, caller_cwd).await,
        GameIpcCommand::Shot {
            annotate,
            target,
            format,
            out,
            base64,
        } => {
            handle_shot(
                session,
                providers,
                annotate,
                target,
                format,
                out.as_deref(),
                base64,
                caller_cwd,
            )
            .await
        }
        GameIpcCommand::BuffersList => {
            let caps = session.adapter.capabilities();
            let available: Vec<BufferKind> = if caps.deep_buffers {
                vec![
                    BufferKind::Color,
                    BufferKind::Depth,
                    BufferKind::Normals,
                    BufferKind::BaseColor,
                    BufferKind::Roughness,
                    BufferKind::CustomDepth,
                    BufferKind::GBuffer,
                ]
            } else {
                vec![BufferKind::Color]
            };
            GameIpcResponse::Json {
                value: json!({
                    "deep_buffers": caps.deep_buffers,
                    "available": available,
                }),
            }
        }
        GameIpcCommand::Buffers { kinds } => match session.adapter.capture_buffers(&kinds).await {
            Ok(AdapterDispatch::Handled(bufs)) => GameIpcResponse::Json {
                value: json!({ "count": bufs.len(), "buffers": bufs }),
            },
            Ok(AdapterDispatch::UseCoreDefault) => {
                err_resp(DiagnosticCode::Unsupported, "deep buffers unsupported")
            }
            Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::DebugDraw { mode } => match session.adapter.set_debug_draw(mode).await {
            Ok(AdapterDispatch::Handled(())) => GameIpcResponse::Json {
                value: json!({ "debug_draw": mode }),
            },
            Ok(AdapterDispatch::UseCoreDefault | AdapterDispatch::Unsupported(_)) => err_resp(
                DiagnosticCode::Unsupported,
                "debug_draw unsupported by adapter",
            ),
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Filmstrip(opts) => {
            handle_filmstrip(session, providers, &opts, caller_cwd).await
        }
        GameIpcCommand::DiffShot {
            baseline,
            crisp_ui,
            threshold,
            masks,
            out,
            base64,
        } => {
            handle_diff_shot(
                session,
                providers,
                &baseline,
                crisp_ui,
                threshold,
                &masks,
                out.as_deref(),
                base64,
                caller_cwd,
            )
            .await
        }
        GameIpcCommand::SceneLoad { path } => match session.adapter.scene_load(&path).await {
            Ok(AdapterDispatch::Handled(())) => {
                if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                    return GameIpcResponse::Error { diagnostic };
                }
                GameIpcResponse::Map(Box::new(build_world_map(&session.snapshot)))
            }
            Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                DiagnosticCode::Unsupported,
                "scene_load unsupported by adapter",
            ),
            Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
            Err(diagnostic) => GameIpcResponse::Error { diagnostic },
        },
        GameIpcCommand::Console { command } => {
            match session.adapter.console_command(&command).await {
                Ok(AdapterDispatch::Handled(output)) => GameIpcResponse::Json {
                    value: json!({ "command": command, "output": output }),
                },
                Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                    DiagnosticCode::Unsupported,
                    "console command unsupported by adapter",
                ),
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        GameIpcCommand::AuditUi => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let report = audit_ui(&session.snapshot);
            GameIpcResponse::Json {
                value: serde_json::to_value(&report).unwrap_or_default(),
            }
        }
        GameIpcCommand::AuditWiring => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let report = audit_wiring(
                &session.snapshot,
                session.last_input_diff.as_ref(),
                session.had_input,
            );
            GameIpcResponse::Json {
                value: serde_json::to_value(&report).unwrap_or_default(),
            }
        }
        GameIpcCommand::Diag => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            let audio = collect_audio_snapshot(session, providers).await.ok();
            GameIpcResponse::Json {
                value: json!({
                    "scene": session.snapshot.scene,
                    "tick": session.snapshot.clock.tick,
                    "capabilities": session.adapter.capabilities(),
                    "perf": session.snapshot.telemetry.perf,
                    "audio": audio,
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
            let p = resolve_path(caller_cwd, &out);
            let serialized = match serde_json::to_vec_pretty(&bundle) {
                Ok(b) => b,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
            if let Err(e) = std::fs::write(&p, serialized) {
                return err_resp(DiagnosticCode::EngineError, format!("write trace: {e}"));
            }
            let digest =
                build_trace_digest(&bundle, true, Some(farsite_core::format_display_path(&p)));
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
        GameIpcCommand::InputGamepadReadTarget => "input-gamepad-read",
        GameIpcCommand::InputReplay { .. } => "input-replay",
        GameIpcCommand::Audio(_) => "audio",
        GameIpcCommand::Clock(_) => "clock",
        GameIpcCommand::Wait(_) => "wait",
        GameIpcCommand::Assert { .. } => "assert",
        GameIpcCommand::Probe(_) => "probe",
        GameIpcCommand::Shot { .. } => "shot",
        GameIpcCommand::BuffersList => "buffers-list",
        GameIpcCommand::Buffers { .. } => "buffers",
        GameIpcCommand::DebugDraw { .. } => "debug-draw",
        GameIpcCommand::Filmstrip(_) => "filmstrip",
        GameIpcCommand::DiffShot { .. } => "diff-shot",
        GameIpcCommand::SceneLoad { .. } => "scene-load",
        GameIpcCommand::Console { .. } => "console",
        GameIpcCommand::AuditUi => "audit-ui",
        GameIpcCommand::AuditWiring => "audit-wiring",
        GameIpcCommand::Diag => "diag",
        _ => "other",
    }
}

fn resolve_path(caller_cwd: Option<&str>, raw: &str) -> std::path::PathBuf {
    let p = normalize_os_path(raw);
    if p.is_absolute() {
        return p;
    }
    if let Some(cwd) = caller_cwd
        && !cwd.is_empty()
    {
        return normalize_os_path(cwd).join(p);
    }
    p
}

fn response_is_failure(resp: &GameIpcResponse) -> bool {
    match resp {
        GameIpcResponse::Error { .. } => true,
        GameIpcResponse::Json { value } => {
            value.get("passed").and_then(Value::as_bool) == Some(false)
                || value.get("healthy").and_then(Value::as_bool) == Some(false)
                || value.get("ok").and_then(Value::as_bool) == Some(false)
        }
        _ => false,
    }
}

fn collect_layout_targets(
    snap: &farsite_game_proto::WorldSnapshot,
) -> Vec<(EntityRef, farsite_core::Rect)> {
    let mut layout = Vec::new();
    for u in &snap.ui {
        if let Some(r) = u.rect {
            layout.push((snap.entity_ref(u.id), r));
        }
    }
    for e in &snap.entities {
        if let Some(r) = e.screen_rect {
            layout.push((snap.entity_ref(e.id), r));
        }
    }
    layout
}

fn lookup_snapshot_props(
    snap: &farsite_game_proto::WorldSnapshot,
    entity_id: u64,
) -> Option<std::collections::BTreeMap<String, Value>> {
    if let Some(e) = snap.entities.iter().find(|e| e.id == entity_id) {
        return Some(e.properties.clone());
    }
    if let Some(u) = snap.ui.iter().find(|u| u.id == entity_id) {
        let mut props = std::collections::BTreeMap::new();
        props.insert("role".into(), json!(u.role));
        if let Some(ref name) = u.name {
            props.insert("name".into(), json!(name));
        }
        if let Some(ref val) = u.value {
            props.insert("value".into(), json!(val));
        }
        props.insert(
            "visible".into(),
            json!(u.states.contains(&farsite_game_proto::UiState::Visible)),
        );
        props.insert(
            "enabled".into(),
            json!(u.states.contains(&farsite_game_proto::UiState::Enabled)),
        );
        props.insert(
            "focused".into(),
            json!(u.states.contains(&farsite_game_proto::UiState::Focused)),
        );
        if let Some(r) = u.rect {
            props.insert("x".into(), json!(r.x));
            props.insert("y".into(), json!(r.y));
            props.insert("width".into(), json!(r.width));
            props.insert("height".into(), json!(r.height));
        }
        return Some(props);
    }
    None
}

fn record_response_into_trace(session: &mut GameSession, cmd_label: &str, resp: &GameIpcResponse) {
    let (passed, summary, diff, filmstrip, errors) = match resp {
        GameIpcResponse::Diff {
            diff, filmstrip, ..
        } => {
            let errs: Vec<String> = diff
                .errors_appeared
                .iter()
                .map(|e| e.message.clone())
                .collect();
            let fs_note = filmstrip
                .as_ref()
                .map(|f| format!(" fs={}f/{}iv", f.frames_analyzed, f.intervals.len()))
                .unwrap_or_default();
            let sum = format!(
                "tick {}->{} moved={} props={} ui={} errs={}{fs_note}",
                diff.from_tick,
                diff.to_tick,
                diff.moved.len(),
                diff.property_changes.len(),
                diff.ui_changes.len(),
                errs.len()
            );
            (
                errs.is_empty(),
                sum,
                Some((**diff).clone()),
                filmstrip.as_deref().cloned(),
                errs,
            )
        }
        GameIpcResponse::Error { diagnostic } => (
            false,
            diagnostic.message.clone(),
            None,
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
                .unwrap_or_else(|| {
                    if failed {
                        "check failed".into()
                    } else {
                        "ok".into()
                    }
                });
            let errs = if failed {
                vec![sum.clone()]
            } else {
                Vec::new()
            };
            let fs = serde_json::from_value::<farsite_game_proto::FilmstripReport>(value.clone())
                .ok()
                .filter(|f| f.frames_analyzed > 0);
            (!failed, sum, None, fs, errs)
        }
        _ => (true, "ok".into(), None, None, Vec::new()),
    };
    session.record_trace_step(cmd_label, passed, summary, diff, filmstrip, errors);
}

fn build_trace_digest(
    bundle: &TraceBundle,
    failures_only: bool,
    out_path: Option<String>,
) -> TraceDigest {
    let failed_steps = bundle.steps.iter().filter(|s| !s.passed).count();
    let iter = bundle.steps.iter().filter(|s| !failures_only || !s.passed);
    // Keep digest compact (<400 tokens) by capping highlights and stripping bulky raw diffs.
    let highlights = iter
        .take(8)
        .map(|s| {
            let mut compact = s.clone();
            compact.diff = None;
            if let Some(ref mut fs) = compact.filmstrip {
                for iv in &mut fs.intervals {
                    iv.diff_boxes.clear();
                }
            }
            compact
        })
        .collect();
    TraceDigest {
        session: bundle.session.clone(),
        engine: bundle.engine.clone(),
        total_steps: bundle.steps.len(),
        failed_steps,
        out_path,
        highlights,
    }
}

fn handle_trace_inspect(
    file: &str,
    caller_cwd: Option<&str>,
    failures_only: bool,
) -> GameIpcResponse {
    let p = resolve_path(caller_cwd, file);
    let raw = match std::fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) => {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("read trace {file}: {e}"),
            );
        }
    };
    let bundle: TraceBundle = match serde_json::from_str(&raw) {
        Ok(b) => b,
        Err(e) => {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("parse trace {file}: {e}"),
            );
        }
    };
    let digest = build_trace_digest(
        &bundle,
        failures_only,
        Some(farsite_core::format_display_path(&p)),
    );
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
    let start_log_len = session.snapshot.telemetry.logs.len();
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_millis(spec.timeout_ms.min(120_000));
    loop {
        if let Err(diagnostic) = session.refresh_snapshot(providers).await {
            return GameIpcResponse::Error { diagnostic };
        }
        // Hydrate live properties for any `WaitCondition::Prop` targets on lazy adapters.
        let mut need_audio = false;
        for cond in &spec.conditions {
            if matches!(cond, WaitCondition::AudioPlaying) {
                need_audio = true;
            }
            if let WaitCondition::Prop { target, .. } = cond
                && let Ok(AdapterDispatch::Handled(props)) =
                    session.adapter.get_props(target.entity_id).await
                && let Some(ent) = session
                    .snapshot
                    .entities
                    .iter_mut()
                    .find(|e| e.id == target.entity_id)
            {
                for (k, v) in props {
                    ent.properties.insert(k, v);
                }
            }
        }
        if need_audio {
            let _ = collect_audio_snapshot(session, providers).await;
        }
        let matched: Vec<usize> = spec
            .conditions
            .iter()
            .enumerate()
            .filter(|(_, c)| wait_condition_met(session, start_tick, start_log_len, c))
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

fn wait_condition_met(
    session: &GameSession,
    start_tick: u64,
    start_log_len: usize,
    cond: &WaitCondition,
) -> bool {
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
        } => lookup_snapshot_props(snap, target.entity_id)
            .and_then(|props| props.get(key).cloned())
            .is_some_and(|actual| compare_value(&actual, *op, value)),
        WaitCondition::ErrorLog => snap
            .telemetry
            .logs
            .get(start_log_len..)
            .unwrap_or(&[])
            .iter()
            .any(|l| l.level == LogLevel::Error),
        WaitCondition::Ticks { count } => snap.clock.tick.saturating_sub(start_tick) >= *count,
        WaitCondition::AudioPlaying => snap
            .telemetry
            .audio
            .as_ref()
            .is_some_and(AudioSnapshot::is_audible),
    }
}

async fn evaluate_assert(
    session: &mut GameSession,
    providers: &CoreProviders,
    op: &GameAssertOp,
    negate: bool,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    if let GameAssertOp::DiffShot {
        baseline,
        crisp_ui,
        threshold,
        masks,
    } = op
    {
        let base_bytes = match std::fs::read(resolve_path(caller_cwd, baseline)) {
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
        let mode = if *crisp_ui {
            VisualDiffMode::Crisp2dUi
        } else {
            VisualDiffMode::Perceptual3d
        };
        let (diff_report, _) =
            match diff_baseline_masked(&expected, &actual, mode, *threshold, masks) {
                Ok(r) => r,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
        let passed = if negate {
            !diff_report.matched
        } else {
            diff_report.matched
        };
        let report = GameAssertReport {
            passed,
            detail: format!(
                "diff-shot '{baseline}' dissimilarity={:.4} <= {:.4}",
                diff_report.dissimilarity, threshold
            ),
            actual: Some(json!({
                "dissimilarity": diff_report.dissimilarity,
                "changed_pct": diff_report.changed_pct,
                "diff_boxes": diff_report.diff_boxes,
            })),
        };
        return GameIpcResponse::Json {
            value: serde_json::to_value(&report).unwrap_or_default(),
        };
    }

    if let GameAssertOp::Pixel {
        x,
        y,
        hex,
        tolerance,
    } = op
    {
        let Some(expected) = parse_hex_rgba(hex) else {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("invalid expected pixel hex '{hex}'; use #rrggbb or #rrggbbaa"),
            );
        };
        let frame = match capture_rendered_frame(session, providers).await {
            Ok(f) => f,
            Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
        };
        let Some(got) = sample_pixel_rgba(&frame, *x, *y) else {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!(
                    "pixel ({x}, {y}) is out of bounds for {}x{} frame",
                    frame.width, frame.height
                ),
            );
        };
        let check_alpha = hex.trim_start_matches('#').len() == 8;
        let channels = if check_alpha { 4 } else { 3 };
        let max_delta = (0..channels)
            .map(|i| got[i].abs_diff(expected[i]))
            .max()
            .unwrap_or(0);
        let raw_passed = max_delta <= *tolerance;
        let passed = if negate { !raw_passed } else { raw_passed };
        let got_hex = format!("#{:02x}{:02x}{:02x}{:02x}", got[0], got[1], got[2], got[3]);
        let report = GameAssertReport {
            passed,
            detail: format!(
                "pixel ({x},{y}) {got_hex} ~= {hex} (max_channel_delta={max_delta} <= {tolerance})"
            ),
            actual: Some(json!({
                "x": x,
                "y": y,
                "rgba": got,
                "hex": got_hex,
                "max_delta": max_delta,
                "tolerance": tolerance,
            })),
        };
        return GameIpcResponse::Json {
            value: serde_json::to_value(&report).unwrap_or_default(),
        };
    }

    if let GameAssertOp::Audio { check } = op {
        if let AudioAssertKind::Band {
            min_hz,
            max_hz,
            min_db,
            duration_ms,
        } = check
        {
            let cap = match session.adapter.audio_capture(*duration_ms).await {
                Ok(AdapterDispatch::Handled(c)) => c,
                Ok(AdapterDispatch::UseCoreDefault) => {
                    let Some(audio_prov) = &providers.audio else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "audio band assertion requires engine or OS per-process PCM capture",
                        );
                    };
                    let Some(pid) = session.target_pid() else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "cannot capture OS audio for band assertion: target PID is unknown",
                        );
                    };
                    match audio_prov.capture_process_audio(pid, *duration_ms) {
                        Ok(c) => c,
                        Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    return err_resp(DiagnosticCode::Unsupported, msg);
                }
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            };
            let wav_bytes = cap.wav_bytes.unwrap_or_else(|| {
                farsite_game_proto::encode_wav_pcm16(&cap.samples, cap.sample_rate, cap.channels)
            });
            let Some(band_db) =
                farsite_game_proto::band_energy_db_from_wav(&wav_bytes, *min_hz, *max_hz)
            else {
                return err_resp(
                    DiagnosticCode::EngineError,
                    "failed to decode captured audio WAV for frequency band check",
                );
            };
            let raw_passed = band_db >= *min_db;
            let passed = if negate { !raw_passed } else { raw_passed };
            let report = GameAssertReport {
                passed,
                detail: format!(
                    "audio band [{min_hz:.0}..{max_hz:.0} Hz] = {band_db:.1} dBFS >= {min_db:.1} dBFS"
                ),
                actual: Some(json!({
                    "min_hz": min_hz,
                    "max_hz": max_hz,
                    "band_db": band_db,
                    "min_db": min_db,
                    "sample_rate": cap.sample_rate,
                    "channels": cap.channels,
                })),
            };
            return GameIpcResponse::Json {
                value: serde_json::to_value(&report).unwrap_or_default(),
            };
        }
        let audio = match collect_audio_snapshot(session, providers).await {
            Ok(a) => a,
            Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
        };
        let (raw_passed, detail) = match check {
            AudioAssertKind::Playing => (
                audio.is_audible(),
                format!(
                    "audio playing (silent={}, rms_db={:?}, active_sources={})",
                    audio.silent,
                    audio.rms_db,
                    audio.active_sources.iter().filter(|s| s.playing).count()
                ),
            ),
            AudioAssertKind::Silent => (
                !audio.is_audible(),
                format!(
                    "audio silent (silent={}, rms_db={:?}, active_sources={})",
                    audio.silent,
                    audio.rms_db,
                    audio.active_sources.iter().filter(|s| s.playing).count()
                ),
            ),
            AudioAssertKind::NoClipping => (
                !audio.clipping,
                format!(
                    "audio no-clipping (clipping={}, peak_db={:?})",
                    audio.clipping, audio.peak_db
                ),
            ),
            AudioAssertKind::Source { name } => {
                let needle = name.to_ascii_lowercase();
                let found = audio.active_sources.iter().any(|s| {
                    s.playing
                        && (s.name.to_ascii_lowercase().contains(&needle)
                            || s.clip
                                .as_deref()
                                .is_some_and(|c| c.to_ascii_lowercase().contains(&needle)))
                });
                (found, format!("audio source '{name}' playing"))
            }
            AudioAssertKind::Band { .. } => unreachable!(),
        };
        let passed = if negate { !raw_passed } else { raw_passed };
        let report = GameAssertReport {
            passed,
            detail,
            actual: Some(serde_json::to_value(&audio).unwrap_or_default()),
        };
        return GameIpcResponse::Json {
            value: serde_json::to_value(&report).unwrap_or_default(),
        };
    }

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
            let got =
                lookup_snapshot_props(snap, target.entity_id).and_then(|p| p.get(key).cloned());
            let ok = got.as_ref().is_some_and(|v| compare_value(v, *cmp, value));
            (ok, format!("{target}.{key} {cmp:?} {value}"), got)
        }
        GameAssertOp::Exists { query, ui_only } => {
            let q = farsite_game_proto::FindGameQuery {
                query: query.clone(),
                ui_only: *ui_only,
                ..Default::default()
            };
            let count = find_targets(snap, &q).map(|h| h.len()).unwrap_or(0);
            (
                count > 0,
                format!("exists('{query}') -> {count}"),
                Some(json!(count)),
            )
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
            let report = audit_wiring(snap, session.last_input_diff.as_ref(), session.had_input);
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
        GameAssertOp::FrameTimeP95 { max_ms } => {
            let p95 = snap.telemetry.perf.frame_time_p95_ms;
            let ok = p95.is_some_and(|v| v <= *max_ms);
            (
                ok,
                format!("frame_time_p95_ms <= {max_ms}"),
                json!(p95).into(),
            )
        }
        GameAssertOp::HitchRate {
            max_pct,
            threshold_ms,
        } => {
            let total = session.frame_times_ms.len();
            if total == 0 {
                (
                    false,
                    format!("hitch_rate <= {max_pct}% (threshold {threshold_ms}ms, 0 samples)"),
                    Some(json!(null)),
                )
            } else {
                let hitches = session
                    .frame_times_ms
                    .iter()
                    .filter(|&&ms| ms > *threshold_ms)
                    .count();
                let pct = (hitches as f32 / total as f32) * 100.0;
                (
                    pct <= *max_pct,
                    format!(
                        "hitch_rate={pct:.2}% <= {max_pct}% ({hitches}/{total} > {threshold_ms}ms)"
                    ),
                    Some(json!({
                        "hitch_pct": pct,
                        "hitches": hitches,
                        "samples": total,
                        "threshold_ms": threshold_ms,
                    })),
                )
            }
        }
        GameAssertOp::MemGrowth {
            max_mb,
            max_mb_per_min,
        } => {
            if session.memory_samples_mb.len() < 2 {
                let single = session.memory_samples_mb.front().map(|(_, m)| *m);
                (
                    single.is_some(),
                    format!(
                        "mem_growth <= {max_mb}MB ({} sample(s); need >=2 for slope)",
                        session.memory_samples_mb.len()
                    ),
                    Some(json!({
                        "samples": session.memory_samples_mb.len(),
                        "delta_mb": 0.0,
                        "slope_mb_per_min": null,
                    })),
                )
            } else {
                let (t0, m0) = session.memory_samples_mb.front().copied().unwrap();
                let (t1, m1) = session.memory_samples_mb.back().copied().unwrap();
                let delta_mb = (m1 - m0).max(0.0);
                let dt_min = ((t1 - t0) / 60.0).max(1e-6);
                let slope = delta_mb / dt_min as f32;
                let ok_delta = delta_mb <= *max_mb;
                let ok_slope = max_mb_per_min.is_none_or(|lim| slope <= lim);
                (
                    ok_delta && ok_slope,
                    format!(
                        "mem_growth delta={delta_mb:.2}MB <= {max_mb:.2}MB, slope={slope:.2}MB/min"
                    ),
                    Some(json!({
                        "samples": session.memory_samples_mb.len(),
                        "start_mb": m0,
                        "end_mb": m1,
                        "delta_mb": delta_mb,
                        "slope_mb_per_min": slope,
                    })),
                )
            }
        }
        GameAssertOp::DiffShot { .. } | GameAssertOp::Audio { .. } | GameAssertOp::Pixel { .. } => {
            unreachable!()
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
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    if let GameProbeOp::Refs { refs, .. } = op {
        for r in refs {
            if !r.matches_snapshot(&session.snapshot) {
                return stale_resp(*r);
            }
        }
    }
    let prev_epoch = session.snapshot.scene_epoch;
    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
        return GameIpcResponse::Error { diagnostic };
    }
    match op {
        GameProbeOp::Pixel { x, y } => {
            let frame = match capture_rendered_frame(session, providers).await {
                Ok(f) => f,
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            };
            match sample_pixel_rgba(&frame, *x, *y) {
                Some([r, g, b, a]) => GameIpcResponse::Json {
                    value: json!({
                        "x": x,
                        "y": y,
                        "width": frame.width,
                        "height": frame.height,
                        "rgba": [r, g, b, a],
                        "hex": format!("#{r:02x}{g:02x}{b:02x}{a:02x}"),
                    }),
                },
                None => err_resp(
                    DiagnosticCode::InvalidQuery,
                    format!(
                        "pixel ({x}, {y}) is out of bounds for {}x{} frame",
                        frame.width, frame.height
                    ),
                ),
            }
        }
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
                if session.snapshot.scene_epoch != prev_epoch {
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
            let encoded =
                match optimize_frame(&strip, farsite_game_proto::ShotFormat::Png, 85, None, None) {
                    Ok(opt) => opt,
                    Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
                };
            let out_path = if let Some(path) = out {
                let p = resolve_path(caller_cwd, path);
                if let Err(e) = std::fs::write(&p, &encoded.bytes) {
                    return err_resp(
                        DiagnosticCode::EngineError,
                        format!("write probe strip: {e}"),
                    );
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

#[allow(clippy::too_many_arguments)]
async fn handle_shot(
    session: &mut GameSession,
    providers: &CoreProviders,
    annotate: bool,
    target: Option<EntityRef>,
    format: farsite_game_proto::ShotFormat,
    out: Option<&str>,
    base64: bool,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    let crop_rect = if let Some(t) = target {
        if !t.matches_snapshot(&session.snapshot) {
            return stale_resp(t);
        }
        let rect = session
            .snapshot
            .ui
            .iter()
            .find(|u| u.id == t.entity_id)
            .and_then(|u| u.rect)
            .or_else(|| {
                session
                    .snapshot
                    .entities
                    .iter()
                    .find(|e| e.id == t.entity_id)
                    .and_then(|e| e.screen_rect)
            });
        let Some(r) = rect else {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("target {t} has no screen rect for shot --ref"),
            );
        };
        Some(r)
    } else {
        None
    };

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
    if let Some(rect) = crop_rect {
        frame = match crop_frame(&frame, rect) {
            Ok(cropped) => cropped,
            Err(e) => return err_resp(DiagnosticCode::InvalidQuery, e.to_string()),
        };
    }
    let opt = match optimize_frame(&frame, format, 82, None, None) {
        Ok(o) => o,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    let out_path = if let Some(raw) = out {
        let p = resolve_path(caller_cwd, raw);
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
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    if let Some(target) = opts.target
        && !target.matches_snapshot(&session.snapshot)
    {
        return stale_resp(target);
    }
    let prev_epoch = session.snapshot.scene_epoch;
    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
        return GameIpcResponse::Error { diagnostic };
    }
    let roi = if let Some(target) = opts.target {
        if session.snapshot.scene_epoch != prev_epoch {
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

    let count = opts.frames.unwrap_or(5).clamp(2, 60) as usize;
    let intervals = (count.saturating_sub(1)).max(1) as u64;
    let step_ms = if opts.duration_ms == 0 {
        0
    } else {
        (opts.duration_ms / intervals).max(16)
    };
    let start = tokio::time::Instant::now();
    let mut fs_session: Option<FilmstripSession> = None;

    for i in 0..count {
        if i > 0 && step_ms > 0 {
            let target_time = start + std::time::Duration::from_millis(i as u64 * step_ms);
            tokio::time::sleep_until(target_time).await;
        }
        let ts_ms = if step_ms == 0 {
            (i as u64) * 16
        } else {
            start.elapsed().as_millis() as u64
        };
        match push_live_frame_to_filmstrip(
            session,
            providers,
            &mut fs_session,
            &cfg,
            &layout,
            ts_ms,
        )
        .await
        {
            Ok(()) => {}
            Err(diag) => return GameIpcResponse::Error { diagnostic: diag },
        }
    }

    let Some(fs) = fs_session else {
        return err_resp(
            DiagnosticCode::EngineError,
            "no frames captured for filmstrip",
        );
    };
    let mut out = match fs.finish() {
        Ok(o) => o,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    if let Some(ref strip_path) = opts.strip_out {
        let strip = match render_keyframe_strip(&out.retained_frames, 320) {
            Ok(s) => s,
            Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
        };
        let encoded =
            match optimize_frame(&strip, farsite_game_proto::ShotFormat::Png, 85, None, None) {
                Ok(enc) => enc,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
        let p = resolve_path(caller_cwd, strip_path);
        if let Err(e) = std::fs::write(&p, &encoded.bytes) {
            return err_resp(DiagnosticCode::EngineError, format!("write strip: {e}"));
        }
        out.report.strip_path = Some(farsite_core::format_display_path(&p));
    }
    GameIpcResponse::Json {
        value: serde_json::to_value(&out.report).unwrap_or_default(),
    }
}

async fn push_live_frame_to_filmstrip(
    session: &mut GameSession,
    providers: &CoreProviders,
    fs_session: &mut Option<FilmstripSession>,
    cfg: &FilmstripConfig,
    layout: &[(EntityRef, farsite_core::Rect)],
    ts_ms: u64,
) -> Result<(), GameDiagnostic> {
    // Fast path: when using OS compositor capture and a native GPU handle is available
    // (macOS IOSurface / Linux dma-buf / Windows WGC), stream its strided buffer directly
    // into `FilmstripSession` so steady-state frames never allocate a CPU RGBA copy.
    if session.adapter.capabilities().renderer == farsite_game_proto::CapabilitySource::CoreDefault
        && let (Some(compositor), Some(pid)) = (&providers.compositor, session.target_pid())
        && let Ok(Some(gpu_handle)) = compositor.capture_window_gpu_handle(pid)
    {
        let pushed = gpu_handle.with_locked_strided_rgba(|slice, w, h, bpr| {
            let s = fs_session
                .get_or_insert_with(|| FilmstripSession::new(w, h, cfg.clone(), layout.to_vec()));
            s.push_strided_rgba(ts_ms, slice, bpr)
                .map_err(|e| e.to_string())
        });
        gpu_handle.release();
        if pushed.is_ok() {
            return Ok(());
        }
    }

    let frame = capture_rendered_frame(session, providers).await?;
    let s = fs_session.get_or_insert_with(|| {
        FilmstripSession::new(frame.width, frame.height, cfg.clone(), layout.to_vec())
    });
    s.push_rgba(ts_ms, frame.width, &frame.rgba)
        .map_err(|e| GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: e.to_string(),
            target: None,
        })
}

#[allow(clippy::too_many_arguments)]
async fn handle_diff_shot(
    session: &mut GameSession,
    providers: &CoreProviders,
    baseline_path: &str,
    crisp_ui: bool,
    threshold: f64,
    masks: &[Rect],
    out: Option<&str>,
    base64: bool,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    let base_bytes = match std::fs::read(resolve_path(caller_cwd, baseline_path)) {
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
    let (report, highlight) = match diff_baseline_masked(&expected, &actual, mode, threshold, masks)
    {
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
            let p = resolve_path(caller_cwd, raw);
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
            farsite_game_proto::PluginFramePayload::SharedMemory {
                name,
                width,
                height,
                byte_len,
            },
        )) => {
            let expected = (width as usize)
                .checked_mul(height as usize)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!("invalid shm frame dimensions {width}x{height}"),
                    target: None,
                })?;
            if expected == 0 || byte_len < expected {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!(
                        "invalid shm byte_len {byte_len} for {width}x{height} RGBA (need {expected})"
                    ),
                    target: None,
                });
            }
            let bytes = std::fs::read(normalize_os_path(&name)).map_err(|e| GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: format!("read shared-memory frame {name}: {e}"),
                target: None,
            })?;
            if bytes.len() < expected {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!("truncated shm frame {name}: {} < {expected}", bytes.len()),
                    target: None,
                });
            }
            Ok(RenderedFrame {
                width,
                height,
                rgba: bytes[..expected].to_vec(),
            })
        }
        AdapterDispatch::Handled(FrameCapture::External(
            farsite_game_proto::PluginFramePayload::GpuHandle { kind, .. },
        )) => Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: format!(
                "raw cross-process GPU handle '{kind}' cannot be dereferenced over JSON-RPC; use SharedMemory or FilePath"
            ),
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
            if let Ok(Some(gpu_handle)) = compositor.capture_window_gpu_handle(pid) {
                let res = gpu_handle.read_rgba();
                gpu_handle.release();
                if let Ok(frame) = res {
                    return Ok(frame);
                }
            }
            compositor.capture_window_rgba(pid)
        }
        AdapterDispatch::Unsupported(message) => Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message,
            target: None,
        }),
    }
}

fn append_watchlist_deltas(
    before: &farsite_game_proto::WorldSnapshot,
    after: &farsite_game_proto::WorldSnapshot,
    watch: &[String],
    diff: &mut farsite_game_proto::WorldDiff,
) {
    for spec in watch {
        let Some((ref_str, prop_key)) = spec.rsplit_once(':') else {
            continue;
        };
        let Ok(eref) = ref_str.parse::<EntityRef>() else {
            continue;
        };
        let b_val = before
            .entities
            .iter()
            .find(|e| e.id == eref.entity_id)
            .and_then(|e| {
                if prop_key == "pos" {
                    Some(json!([
                        e.transform.position.x,
                        e.transform.position.y,
                        e.transform.position.z
                    ]))
                } else {
                    e.properties.get(prop_key).cloned()
                }
            });
        let a_val = after
            .entities
            .iter()
            .find(|e| e.id == eref.entity_id)
            .and_then(|e| {
                if prop_key == "pos" {
                    Some(json!([
                        e.transform.position.x,
                        e.transform.position.y,
                        e.transform.position.z
                    ]))
                } else {
                    e.properties.get(prop_key).cloned()
                }
            });
        if let (Some(bv), Some(av)) = (b_val, a_val) {
            let already = diff
                .property_changes
                .iter()
                .any(|p| p.r#ref.entity_id == eref.entity_id && p.key == prop_key);
            if !already {
                diff.property_changes
                    .push(farsite_game_proto::PropertyDelta {
                        r#ref: after.entity_ref(eref.entity_id),
                        key: prop_key.to_string(),
                        before: bv,
                        after: av,
                    });
            }
        }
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

async fn collect_audio_snapshot(
    session: &mut GameSession,
    providers: &CoreProviders,
) -> Result<AudioSnapshot, GameDiagnostic> {
    let snap = match session.adapter.audio_snapshot().await? {
        AdapterDispatch::Handled(mut engine_snap) => {
            // If engine reported sources/latency without PCM metering (e.g. Godot),
            // opportunistically enrich with OS per-process audio loopback metering.
            if engine_snap.rms_db.is_none()
                && let (Some(audio_prov), Some(pid)) = (&providers.audio, session.target_pid())
                && let Ok(cap) = audio_prov.capture_process_audio(pid, 120)
            {
                let has_playing_src = engine_snap.active_sources.iter().any(|s| s.playing);
                if !cap.snapshot.silent || !has_playing_src {
                    engine_snap.rms_db = cap.snapshot.rms_db;
                    engine_snap.peak_db = cap.snapshot.peak_db;
                    engine_snap.clipping = cap.snapshot.clipping;
                    if !cap.snapshot.silent {
                        engine_snap.silent = false;
                    }
                }
            }
            engine_snap
        }
        AdapterDispatch::UseCoreDefault => {
            if let (Some(audio_prov), Some(pid)) = (&providers.audio, session.target_pid()) {
                audio_prov.capture_process_audio(pid, 150)?.snapshot
            } else {
                AudioSnapshot {
                    silent: true,
                    source: Some("unavailable".into()),
                    ..AudioSnapshot::default()
                }
            }
        }
        AdapterDispatch::Unsupported(msg) => {
            return Err(GameDiagnostic {
                code: DiagnosticCode::Unsupported,
                message: msg,
                target: None,
            });
        }
    };
    session.snapshot.telemetry.audio = Some(snap.clone());
    Ok(snap)
}

async fn handle_audio(
    session: &mut GameSession,
    providers: &CoreProviders,
    op: &AudioOp,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    match op {
        AudioOp::Status => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            match collect_audio_snapshot(session, providers).await {
                Ok(snap) => GameIpcResponse::Json {
                    value: serde_json::to_value(&snap).unwrap_or_default(),
                },
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        AudioOp::Mute | AudioOp::Unmute => {
            let muted = matches!(op, AudioOp::Mute);
            match session.adapter.audio_set_muted(muted).await {
                Ok(AdapterDispatch::Handled(())) => {
                    if let Some(ref mut a) = session.snapshot.telemetry.audio {
                        a.muted = muted;
                    }
                    GameIpcResponse::Json {
                        value: json!({ "muted": muted }),
                    }
                }
                Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                    DiagnosticCode::Unsupported,
                    "audio mute/unmute is not supported natively by this adapter",
                ),
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        AudioOp::Capture {
            duration_ms,
            out,
            base64,
        } => {
            let cap = match session.adapter.audio_capture(*duration_ms).await {
                Ok(AdapterDispatch::Handled(c)) => c,
                Ok(AdapterDispatch::UseCoreDefault) => {
                    let Some(audio_prov) = &providers.audio else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "no OS per-process audio capture provider configured",
                        );
                    };
                    let Some(pid) = session.target_pid() else {
                        return err_resp(
                            DiagnosticCode::Detached,
                            "no target PID available for OS audio capture fallback",
                        );
                    };
                    match audio_prov.capture_process_audio(pid, *duration_ms) {
                        Ok(c) => c,
                        Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    return err_resp(DiagnosticCode::Unsupported, msg);
                }
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            };
            let wav = cap
                .wav_bytes
                .unwrap_or_else(|| encode_wav_pcm16(&cap.samples, cap.sample_rate, cap.channels));
            let out_path = if let Some(raw) = out {
                let p = resolve_path(caller_cwd, raw);
                if let Err(e) = std::fs::write(&p, &wav) {
                    return err_resp(DiagnosticCode::EngineError, format!("write audio wav: {e}"));
                }
                Some(farsite_core::format_display_path(&p))
            } else {
                None
            };
            session.snapshot.telemetry.audio = Some(cap.snapshot.clone());
            GameIpcResponse::Json {
                value: json!({
                    "sample_rate": cap.sample_rate,
                    "channels": cap.channels,
                    "duration_ms": *duration_ms,
                    "bytes": wav.len(),
                    "out": out_path,
                    "base64": base64.then(|| encode_base64_std(&wav)),
                    "audio": cap.snapshot,
                }),
            }
        }
    }
}

fn parse_hex_rgba(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim().trim_start_matches('#');
    match s.len() {
        6 => Some([
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
            255,
        ]),
        8 => Some([
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
            u8::from_str_radix(&s[6..8], 16).ok()?,
        ]),
        _ => None,
    }
}

fn encode_base64_std(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}
