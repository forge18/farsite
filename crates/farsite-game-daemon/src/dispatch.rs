//! Unified cross-engine command dispatcher for `farsite-game-daemon`.

mod audio;
mod capture;
mod execute;
mod trace;
mod verify;

use self::execute::execute_session_cmd;
use self::trace::{handle_trace_inspect, record_response_into_trace};
use crate::providers::CoreProviders;
use crate::registry::{
    AdapterFactory, AdapterRegistry, infer_engine_for_path, infer_engine_for_target,
};
use crate::session::GameSession;
use farsite_core::normalize_os_path;
use farsite_game_proto::{
    DiagnosticCode, EntityRef, GAME_IPC_PROTOCOL_VERSION, GameDiagnostic, GameEngineKind,
    GameIpcCommand, GameIpcRequest, GameIpcResponse, GameTargetKind,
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
        let target_kind = match request.options.resolve_target() {
            Ok(t) => t,
            Err(msg) => return err_resp(DiagnosticCode::InvalidQuery, msg),
        };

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
                        let fw = s.adapter.framework_spec();
                        items.push(json!({
                            "name": name,
                            "engine": s.adapter.engine_kind(),
                            "framework": fw.map(|f| f.framework),
                            "ui": fw.map(|f| f.ui),
                            "language": fw.map(|f| f.language),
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
            GameIpcCommand::Targets => self.handle_targets(target_kind).await,
            cmd => {
                self.dispatch_session(&session_name, target_kind, cmd, caller_cwd)
                    .await
            }
        }
    }

    async fn handle_targets(&self, target_kind: GameTargetKind) -> GameIpcResponse {
        match target_kind {
            GameTargetKind::Framework(spec) => {
                let Some(mut adapter) = self.registry.create_framework(spec) else {
                    return err_resp(
                        DiagnosticCode::Unsupported,
                        format!("no framework adapter registered for {}", spec.framework.as_str()),
                    );
                };
                match adapter.targets().await {
                    Ok(targets) => GameIpcResponse::Json {
                        value: json!({
                            "framework": spec.framework,
                            "ui": spec.ui,
                            "language": spec.language,
                            "targets": targets,
                            "count": targets.len(),
                        }),
                    },
                    Err(diagnostic) => GameIpcResponse::Error { diagnostic },
                }
            }
            GameTargetKind::Engine { engine } => {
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
        }
    }

    async fn dispatch_session(
        &self,
        session_name: &str,
        target_kind: GameTargetKind,
        cmd: GameIpcCommand,
        caller_cwd: Option<&str>,
    ) -> GameIpcResponse {
        let mut created_fresh = false;
        let session_arc = if matches!(
            cmd,
            GameIpcCommand::Launch(_) | GameIpcCommand::Attach { .. }
        ) {
            let existing_opt = self.sessions.lock().await.get(session_name).cloned();
            match target_kind {
                GameTargetKind::Framework(spec) => {
                    let need_replace = match existing_opt {
                        None => true,
                        Some(ref existing_arc) => {
                            let existing = existing_arc.lock().await;
                            existing.target.is_none()
                                || existing.adapter.framework_spec() != Some(spec)
                        }
                    };
                    if need_replace {
                        if let Some(prev_arc) = self.sessions.lock().await.remove(session_name) {
                            let mut prev = prev_arc.lock().await;
                            let _ = prev.adapter.detach().await;
                        }
                        let Some(adapter) = self.registry.create_framework(spec) else {
                            return err_resp(
                                DiagnosticCode::Unsupported,
                                format!(
                                    "no framework adapter registered for {}",
                                    spec.framework.as_str()
                                ),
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
                }
                GameTargetKind::Engine { engine } => {
                    let resolved_engine = if engine != GameEngineKind::Auto {
                        engine
                    } else {
                        match &cmd {
                            GameIpcCommand::Attach { target } => infer_engine_for_target(target),
                            GameIpcCommand::Launch(cfg) => {
                                if cfg.engine != GameEngineKind::Auto {
                                    cfg.engine
                                } else {
                                    let normalized =
                                        normalize_launch_target(caller_cwd, &cfg.target_path);
                                    infer_engine_for_path(&normalized)
                                }
                            }
                            _ => GameEngineKind::Auto,
                        }
                    };

                    let need_replace = match existing_opt {
                        None => true,
                        Some(ref existing_arc) => {
                            let existing = existing_arc.lock().await;
                            existing.target.is_none()
                                || existing.adapter.framework_spec().is_some()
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
                }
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

/// Normalize a launch target consistently across engine inference and execution:
/// keep URLs (`http://`, `https://`, `file://`), empty strings, and bare PATH commands
/// untouched; resolve relative paths (or existing bare files in `caller_cwd`) against `caller_cwd`.
fn normalize_launch_target(caller_cwd: Option<&str>, raw: &str) -> String {
    let trimmed = raw.trim();
    let is_url = trimmed.starts_with("http://")
        || trimmed.starts_with("https://")
        || trimmed.starts_with("file://");
    if trimmed.is_empty() || is_url {
        return trimmed.to_string();
    }
    let resolved = resolve_path(caller_cwd, trimmed);
    let is_bare_cmd = !trimmed.contains('/') && !trimmed.contains('\\');
    if resolved.exists() || !is_bare_cmd {
        resolved.to_string_lossy().to_string()
    } else {
        trimmed.to_string()
    }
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

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_game_adapter::{AudioCapture, SdkAdapter};
    use farsite_game_platform::{AudioCaptureProvider, CompositorCaptureProvider};
    use farsite_game_proto::{
        AudioAssertKind, AudioOp, AudioSnapshot, GameAssertOp, GameProbeOp, GameRequestOptions,
        Rect, ShotFormat, TargetInfo, TraceBundle, encode_wav_pcm16,
    };

    struct StubComp([u8; 4]);
    impl CompositorCaptureProvider for StubComp {
        fn capture_window_rgba(&self, _pid: u32) -> Result<farsite_core::image_ops::RenderedFrame, GameDiagnostic> {
            Ok(farsite_game_testkit::solid_frame(32, 32, self.0))
        }
    }

    struct StubAudio;
    impl AudioCaptureProvider for StubAudio {
        fn capture_process_audio(&self, _pid: u32, _ms: u64) -> Result<AudioCapture, GameDiagnostic> {
            let samples: Vec<f32> = (0..480)
                .map(|i| 0.35 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
                .collect();
            let snapshot = AudioSnapshot::from_pcm_f32(&samples, "stub_loopback");
            let wav = encode_wav_pcm16(&samples, 48_000, 1);
            Ok(AudioCapture { sample_rate: 48_000, channels: 1, samples, wav_bytes: Some(wav), snapshot })
        }
    }

    fn req(session: &str, command: GameIpcCommand) -> GameIpcRequest {
        GameIpcRequest {
            options: GameRequestOptions { session: Some(session.into()), ..Default::default() },
            command,
        }
    }

    struct CoreDefaultAdapter;
    impl farsite_game_adapter::EngineAdapter for CoreDefaultAdapter {
        fn engine_kind(&self) -> GameEngineKind { GameEngineKind::External }
        fn capabilities(&self) -> farsite_game_proto::CapabilitySet { Default::default() }
        fn targets(&mut self) -> farsite_game_adapter::AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn launch(&mut self, _: farsite_game_proto::LaunchConfig) -> farsite_game_adapter::AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
            Box::pin(async { Err(GameDiagnostic { code: DiagnosticCode::Unsupported, message: String::new(), target: None }) })
        }
        fn attach(&mut self, _: &str) -> farsite_game_adapter::AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
            Box::pin(async { Err(GameDiagnostic { code: DiagnosticCode::Unsupported, message: String::new(), target: None }) })
        }
        fn detach(&mut self) -> farsite_game_adapter::AdapterFuture<'_, Result<(), GameDiagnostic>> {
            Box::pin(async { Ok(()) })
        }
    }

    async fn insert_stub_session(state: &GameDaemonState, name: &str) {
        let mut sess = GameSession::new(Box::new(CoreDefaultAdapter));
        sess.target = Some(TargetInfo {
            id: "stub-1".into(), engine: GameEngineKind::External, title: "Stub".into(), pid: Some(4242), endpoint: None,
        });
        state.insert_session(name, sess).await;
    }

    #[tokio::test]
    async fn trace_stop_rejects_symlink_out_path_and_writes_owner_only_file() {
        let sb = farsite_game_testkit::GameSandbox::new("daemon-out-sec");
        let state = GameDaemonState::with_registry(CoreProviders::default(), AdapterRegistry::new());
        let mut sess = GameSession::new(Box::new(SdkAdapter::new_sdk()));
        sess.active_trace = Some(TraceBundle { session: "s".into(), engine: "sdk".into(), steps: vec![] });
        state.insert_session("s", sess).await;

        let ok_path = sb.file("trace.json");
        assert!(matches!(state.dispatch(req("s", GameIpcCommand::TraceStop { out: ok_path.to_string_lossy().into_owned() })).await, GameIpcResponse::Json { .. }));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(ok_path.symlink_metadata().unwrap().permissions().mode() & 0o777, 0o600);
            let victim = sb.file("victim.txt");
            std::fs::write(&victim, "untouched").unwrap();
            let link = sb.file("evil.json");
            std::os::unix::fs::symlink(&victim, &link).unwrap();
            let mut s2 = GameSession::new(Box::new(SdkAdapter::new_sdk()));
            s2.active_trace = Some(TraceBundle { session: "s2".into(), engine: "sdk".into(), steps: vec![] });
            state.insert_session("s2", s2).await;
            assert!(matches!(state.dispatch(req("s2", GameIpcCommand::TraceStop { out: link.to_string_lossy().into_owned() })).await, GameIpcResponse::Error { .. }));
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), "untouched");
        }
    }

    #[tokio::test]
    async fn capture_seam_writes_shot_and_evaluates_diff_shot_against_baseline() {
        let sb = farsite_game_testkit::GameSandbox::new("daemon-cap");
        let prov = CoreProviders { compositor: Some(Arc::new(StubComp([30, 140, 210, 255]))), ..Default::default() };
        let state = GameDaemonState::with_registry(prov, AdapterRegistry::new());
        insert_stub_session(&state, "c").await;

        let base = sb.file("base.png");
        let shot = state.dispatch(req("c", GameIpcCommand::Shot {
            annotate: false, target: None, format: ShotFormat::Png,
            out: Some(base.to_string_lossy().into_owned()), base64: false,
        })).await;
        assert!(matches!(shot, GameIpcResponse::Json { .. }) && base.is_file());

        let diff = state.dispatch(req("c", GameIpcCommand::DiffShot {
            baseline: base.to_string_lossy().into_owned(), crisp_ui: false, out: None, threshold: 0.01,
            masks: vec![Rect { x: 0.0, y: 0.0, width: 8.0, height: 8.0 }], base64: false,
        })).await;
        let GameIpcResponse::Json { value } = diff else { panic!("expected Json diff") };
        assert_eq!(value["passed"], json!(true));
    }

    #[tokio::test]
    async fn audio_and_verify_seams_meter_loopback_capture_and_pixel_probe() {
        let sb = farsite_game_testkit::GameSandbox::new("daemon-aud");
        let prov = CoreProviders {
            compositor: Some(Arc::new(StubComp([12, 34, 56, 255]))),
            audio: Some(Arc::new(StubAudio)),
            ..Default::default()
        };
        let state = GameDaemonState::with_registry(prov, AdapterRegistry::new());
        insert_stub_session(&state, "a").await;

        let wav = sb.file("clip.wav");
        let cap = state.dispatch(req("a", GameIpcCommand::Audio(AudioOp::Capture {
            duration_ms: 50, out: Some(wav.to_string_lossy().into_owned()), base64: false,
        }))).await;
        assert!(matches!(cap, GameIpcResponse::Json { .. }) && wav.is_file());

        let aud_assert = state.dispatch(req("a", GameIpcCommand::Assert {
            op: GameAssertOp::Audio { check: AudioAssertKind::Playing },
            negate: false,
        })).await;
        let GameIpcResponse::Json { value: av } = aud_assert else { panic!("expected Json") };
        assert_eq!(av["passed"], json!(true));

        let px = state.dispatch(req("a", GameIpcCommand::Probe(GameProbeOp::Pixel { x: 4, y: 4 }))).await;
        let GameIpcResponse::Json { value: pv } = px else { panic!("expected Json") };
        assert_eq!(pv["rgba"], json!([12, 34, 56, 255]));
    }

    #[test]
    fn normalize_launch_target_preserves_urls_and_bare_commands_and_resolves_paths() {
        let sb = farsite_game_testkit::GameSandbox::new("daemon-norm");
        let cwd = sb.path().to_string_lossy().to_string();
        assert_eq!(normalize_launch_target(Some(&cwd), " http://127.0.0.1:8080/ "), "http://127.0.0.1:8080/");
        assert_eq!(normalize_launch_target(Some(&cwd), "https://localhost:3000"), "https://localhost:3000");
        assert_eq!(normalize_launch_target(Some(&cwd), "file:///opt/game/index.html"), "file:///opt/game/index.html");
        assert_eq!(normalize_launch_target(Some(&cwd), "python3"), "python3");
        assert_eq!(
            normalize_launch_target(Some(&cwd), "./game/index.html"),
            sb.path().join("game/index.html").to_string_lossy()
        );
        let existing = sb.file("run_me");
        std::fs::write(&existing, "").unwrap();
        assert_eq!(normalize_launch_target(Some(&cwd), "run_me"), existing.to_string_lossy());
    }
}

