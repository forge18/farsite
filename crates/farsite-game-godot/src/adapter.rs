//! `GodotAdapter`: static 7-area `EngineAdapter` for Godot 4.0 through current.
//!
//! Owns the `--remote-debug` TCP connection (`EngineDebugger` / `SceneDebugger`) and
//! resolved [`GodotDialect`] at the top of the adapter struct.

use crate::protocol::{
    DebuggerMessage, EnvelopeFormat, GodotDialect, GodotVersion, apply_object_props,
    apply_perf_message, debug_draw_to_godot_enum, encode_godot_joy_button_event,
    encode_godot_joy_motion_event, encode_godot_key_event, encode_godot_mouse_button_event,
    encode_godot_mouse_motion_event, godot_joy_axis, godot_joy_button, godot_keycode,
    parse_error_log, parse_inspect_object, parse_inspect_objects, parse_scene_tree,
    read_debugger_message_buffered, synthesize_ui_from_scene_entities, write_debugger_message,
};
use crate::variant::GodotVariant;
use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, EngineAdapter, FrameCapture, LogRingBuffer,
    RaycastHit,
};
use farsite_game_proto::{
    AudioSnapshot, AudioSourceState, CameraState, CapabilitySet, CapabilitySource, ClockOp,
    ClockState, DebugDrawMode, DiagnosticCode, GameDiagnostic, GameEngineKind, InputEvent,
    LaunchConfig, LogEntry, LogLevel, PerfMetrics, TargetInfo, UiActionOp, UiNode, WorldEntity,
};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const LAUNCH_ACCEPT_TIMEOUT: Duration = Duration::from_secs(15);

/// Engine adapter for Godot 4.0 through current over `--remote-debug tcp://...`.
pub struct GodotAdapter {
    stream: Option<TcpStream>,
    rx_buf: Vec<u8>,
    child: Option<Child>,
    dialect: GodotDialect,
    movie_dir: Option<PathBuf>,
    embedded_input: bool,
    screenshot_req_id: i64,
    last_mouse_pos: (f32, f32),
    target: Option<TargetInfo>,
    scene_name: String,
    scene_epoch: u64,
    clock: ClockState,
    entities: Vec<WorldEntity>,
    camera: Option<CameraState>,
    logs: LogRingBuffer,
    perf: PerfMetrics,
    audio_latency_ms: Option<f32>,
    audio_muted: bool,
}

impl Default for GodotAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl GodotAdapter {
    pub fn new() -> Self {
        Self {
            stream: None,
            rx_buf: Vec::new(),
            child: None,
            dialect: GodotDialect::default(),
            movie_dir: None,
            embedded_input: false,
            screenshot_req_id: 1,
            last_mouse_pos: (0.0, 0.0),
            target: None,
            scene_name: "Main".into(),
            scene_epoch: 1,
            clock: ClockState {
                tick: 1,
                ..ClockState::default()
            },
            entities: Vec::new(),
            camera: None,
            logs: LogRingBuffer::default(),
            perf: PerfMetrics::default(),
            audio_latency_ms: None,
            audio_muted: false,
        }
    }

    /// Resolve the session dialect for an explicit Godot version (4.0 through current).
    pub fn with_version(mut self, version: GodotVersion) -> Self {
        self.dialect = GodotDialect::for_version(version);
        self
    }

    pub fn dialect(&self) -> &GodotDialect {
        &self.dialect
    }

    pub fn envelope(&self) -> EnvelopeFormat {
        self.dialect.envelope
    }

    /// Toggle Godot's built-in `scene:override_cameras` debugger camera override.
    pub async fn override_cameras(&mut self, enable: bool) -> Result<(), GameDiagnostic> {
        self.send_cmd("scene:override_cameras", vec![GodotVariant::Bool(enable)])
            .await
    }

    fn require_stream(&mut self) -> Result<&mut TcpStream, GameDiagnostic> {
        self.stream.as_mut().ok_or_else(|| {
            diag(
                DiagnosticCode::Detached,
                "GodotAdapter is not attached to a --remote-debug TCP peer",
            )
        })
    }

    fn ingest_unsolicited(&mut self, msg: &DebuggerMessage) {
        self.dialect.envelope = msg.envelope;
        match msg.name.as_str() {
            "scene:scene_tree" => {
                let (scene, mut ents) = parse_scene_tree(&msg.data);
                if scene != self.scene_name && !self.entities.is_empty() {
                    self.scene_epoch += 1;
                }
                // Preserve previously inspected transforms & properties for surviving node IDs so
                // subsequent `scene:scene_tree` refreshes don't wipe hydrated state into false diffs.
                if !self.entities.is_empty() {
                    for ent in &mut ents {
                        if let Some(prev) = self.entities.iter().find(|p| p.id == ent.id) {
                            ent.transform = prev.transform;
                            ent.screen_rect = prev.screen_rect;
                            for (k, v) in &prev.properties {
                                ent.properties.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                        }
                    }
                }
                self.scene_name = scene;
                self.entities = ents;
            }
            "scene:inspect_object" | "scene:inspect_objects" => {
                for (id, _, props) in parse_inspect_objects(&msg.data) {
                    if let Some(e) = self.entities.iter_mut().find(|e| e.id == id) {
                        apply_object_props(e, &props, &mut self.camera);
                    }
                }
            }
            "error" => {
                if let Some(entry) = parse_error_log(0, &msg.data) {
                    self.logs.push_entry(entry);
                }
            }
            "output" => {
                if let Some(arr) = msg.data.first().and_then(GodotVariant::as_array) {
                    for line in arr {
                        if let Some(text) = line.as_str() {
                            self.logs.push(LogLevel::Info, "godot", text, None);
                        }
                    }
                }
            }
            "performance:profile_frame" | "servers:memory_usage" => {
                if msg.name == "performance:profile_frame"
                    && let Some(lat_s) = msg.data.get(23).and_then(GodotVariant::as_f64)
                {
                    self.audio_latency_ms = Some((lat_s * 1000.0) as f32);
                }
                apply_perf_message(&msg.name, &msg.data, &mut self.perf);
            }
            "set_pid" => {
                if let Some(pid) = msg.data.first().and_then(GodotVariant::as_u64)
                    && let Some(ref mut t) = self.target
                    && t.pid.is_none()
                {
                    t.pid = Some(pid as u32);
                }
            }
            "game_view:set_context_id" => {
                self.embedded_input = true;
            }
            "window:title" => {
                if let Some(title) = msg.data.first().and_then(GodotVariant::as_str)
                    && let Some(ref mut t) = self.target
                {
                    t.title = title.to_string();
                }
            }
            "debug_enter" => {
                self.clock.paused = true;
            }
            "debug_exit" => {
                self.clock.paused = false;
            }
            _ => {}
        }
    }

    async fn send_cmd(&mut self, name: &str, data: Vec<GodotVariant>) -> Result<(), GameDiagnostic> {
        let env = self.dialect.envelope;
        let stream = self.require_stream()?;
        write_debugger_message(stream, env, name, data)
            .await
            .map_err(|e| diag(DiagnosticCode::TransportError, e))
    }

    async fn request_reply(
        &mut self,
        cmd: &str,
        data: Vec<GodotVariant>,
        expected_reply: &str,
    ) -> Result<DebuggerMessage, GameDiagnostic> {
        self.request_reply_timeout(cmd, data, &[expected_reply], RPC_TIMEOUT)
            .await
    }

    async fn request_reply_timeout(
        &mut self,
        cmd: &str,
        data: Vec<GodotVariant>,
        expected_replies: &[&str],
        timeout: Duration,
    ) -> Result<DebuggerMessage, GameDiagnostic> {
        self.send_cmd(cmd, data.clone()).await?;
        let retry_early_boot = cmd == self.dialect.scene_tree_cmd;
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                return Err(diag(
                    DiagnosticCode::Timeout,
                    format!(
                        "timed out waiting for Godot reply {:?} to '{cmd}'",
                        expected_replies
                    ),
                ));
            }
            let read_slice = if retry_early_boot {
                remaining.min(Duration::from_millis(350))
            } else {
                remaining
            };
            let Some(stream) = self.stream.as_mut() else {
                return Err(diag(
                    DiagnosticCode::Detached,
                    "GodotAdapter is not attached to a --remote-debug TCP peer",
                ));
            };
            match tokio::time::timeout(
                read_slice,
                read_debugger_message_buffered(stream, &mut self.rx_buf),
            )
            .await
            {
                Ok(Ok(msg)) => {
                    self.ingest_unsolicited(&msg);
                    if expected_replies.iter().any(|&r| msg.name == r) {
                        return Ok(msg);
                    }
                }
                Ok(Err(e)) => return Err(diag(DiagnosticCode::TransportError, e)),
                Err(_) if retry_early_boot && tokio::time::Instant::now() < deadline => {
                    // Godot connects to `--remote-debug` before `SceneDebugger` registers its
                    // `"scene"` capture prefix; re-send until the scene tree comes online.
                    self.send_cmd(cmd, data.clone()).await?;
                }
                Err(_) => {
                    return Err(diag(
                        DiagnosticCode::Timeout,
                        format!("timed out waiting for Godot reply {:?}", expected_replies),
                    ));
                }
            }
        }
    }

    fn inspect_args_for_dialect(&self, entity_id: u64) -> Vec<GodotVariant> {
        if self.dialect.inspect_object_cmd == "scene:inspect_objects" {
            // Godot 4.5+ `scene:inspect_objects` requires `[ids_array, update_selection: bool]`.
            vec![
                GodotVariant::Array(vec![GodotVariant::Int(entity_id as i64)]),
                GodotVariant::Bool(false),
            ]
        } else {
            vec![GodotVariant::Int(entity_id as i64)]
        }
    }

    fn read_latest_movie_frame(&self) -> Option<Result<FrameCapture, GameDiagnostic>> {
        let dir = self.movie_dir.as_ref()?;
        let mut pngs: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("png"))
            .collect();
        pngs.sort();
        let latest = pngs.pop()?;
        let bytes = match std::fs::read(&latest) {
            Ok(b) => b,
            Err(e) => {
                return Some(Err(diag(
                    DiagnosticCode::EngineError,
                    format!("read --write-movie frame {}: {e}", latest.display()),
                )));
            }
        };
        match decode_image_to_frame(&bytes) {
            Ok(frame) => Some(Ok(FrameCapture::Rgba {
                width: frame.width,
                height: frame.height,
                bytes: frame.rgba,
            })),
            Err(e) => Some(Err(diag(DiagnosticCode::EngineError, e.to_string()))),
        }
    }
}

impl EngineAdapter for GodotAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        GameEngineKind::Godot
    }

    fn capabilities(&self) -> CapabilitySet {
        CapabilitySet {
            lifecycle: CapabilitySource::EngineNative,
            scene: CapabilitySource::EngineNative,
            ui: if self.dialect.use_accesskit_ui && !self.embedded_input {
                CapabilitySource::CoreDefault
            } else {
                CapabilitySource::EngineNative
            },
            input: if self.embedded_input {
                CapabilitySource::EngineNative
            } else {
                CapabilitySource::CoreDefault
            },
            renderer: if self.movie_dir.is_some() || self.dialect.supports_rq_screenshot {
                CapabilitySource::EngineNative
            } else {
                CapabilitySource::CoreDefault
            },
            clock: CapabilitySource::EngineNative,
            telemetry: CapabilitySource::EngineNative,
            deep_buffers: false,
            invoke: false,
            single_step: self.clock.paused,
        }
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        Box::pin(async move {
            let mut out = Vec::new();
            if let Some(ref t) = self.target {
                out.push(t.clone());
            }
            if let Some(bin) = discover_godot_binary() {
                let ver = probe_godot_version(&bin).await;
                let title = match ver {
                    Some(v) => format!("Godot {}.{}.{} ({})", v.major, v.minor, v.patch, bin.display()),
                    None => format!("Godot ({})", bin.display()),
                };
                out.push(TargetInfo {
                    id: bin.display().to_string(),
                    engine: GameEngineKind::Godot,
                    title,
                    pid: None,
                    endpoint: None,
                });
            }
            Ok(out)
        })
    }

    fn launch(
        &mut self,
        config: LaunchConfig,
    ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        Box::pin(async move {
            let bin = if Path::new(&config.target_path).is_file() {
                PathBuf::from(&config.target_path)
            } else {
                discover_godot_binary().ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        "Godot binary not found; set GODOT_BIN or pass the Godot executable path",
                    )
                })?
            };
            if let Some(v) = probe_godot_version(&bin).await {
                self.dialect = GodotDialect::for_version(v);
            }

            let listener = TcpListener::bind("127.0.0.1:0")
                .await
                .map_err(|e| diag(DiagnosticCode::TransportError, format!("bind debug TCP: {e}")))?;
            let addr = listener
                .local_addr()
                .map_err(|e| diag(DiagnosticCode::TransportError, e.to_string()))?;

            let mut cmd = Command::new(&bin);
            if Path::new(&config.target_path).is_dir() {
                cmd.arg("--path").arg(&config.target_path);
            }
            cmd.arg("--remote-debug").arg(format!("tcp://{addr}"));
            let use_embedded = {
                #[cfg(target_os = "macos")]
                {
                    let has_explicit_display = config.args.iter().any(|a| {
                        matches!(
                            a.as_str(),
                            "--display-driver"
                                | "--headless"
                                | "--windowed"
                                | "-w"
                                | "--fullscreen"
                                | "-f"
                                | "--maximized"
                                | "-m"
                        )
                    });
                    if self.dialect.supports_embedded_input && !has_explicit_display {
                        cmd.args(["--embedded", "--display-driver", "embedded"]);
                        true
                    } else {
                        false
                    }
                }
                #[cfg(not(target_os = "macos"))]
                {
                    false
                }
            };
            if config.enable_accessibility
                && !use_embedded
                && let Some((flag, val)) = self.dialect.accesskit_cli_args
                && !config.args.iter().any(|a| a == flag)
            {
                cmd.arg(flag).arg(val);
            }
            self.movie_dir = extract_write_movie_dir(&config.args);
            self.embedded_input = use_embedded;
            cmd.args(&config.args);

            let child = cmd
                .spawn()
                .map_err(|e| diag(DiagnosticCode::EngineError, format!("spawn Godot: {e}")))?;
            let pid = child.id();

            let (stream, _) = tokio::time::timeout(LAUNCH_ACCEPT_TIMEOUT, listener.accept())
                .await
                .map_err(|_| {
                    diag(
                        DiagnosticCode::Timeout,
                        format!("Godot did not connect to --remote-debug tcp://{addr} within 15s"),
                    )
                })?
                .map_err(|e| diag(DiagnosticCode::TransportError, e.to_string()))?;

            self.child = Some(child);
            self.stream = Some(stream);
            self.rx_buf.clear();
            let info = TargetInfo {
                id: format!("godot-{}", pid.unwrap_or(0)),
                engine: GameEngineKind::Godot,
                title: config.target_path,
                pid,
                endpoint: Some(format!("tcp://{addr}")),
            };
            self.target = Some(info.clone());
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let (base, query) = raw.split_once('?').unwrap_or((&raw, ""));
            let pid = query.split('&').find_map(|kv| {
                kv.strip_prefix("pid=").and_then(|v| v.parse::<u32>().ok())
            });
            let (stream, endpoint) = if let Some(addr) = base.strip_prefix("listen://") {
                let listener = TcpListener::bind(addr)
                    .await
                    .map_err(|e| diag(DiagnosticCode::TransportError, format!("listen {addr}: {e}")))?;
                let bound = listener
                    .local_addr()
                    .map_err(|e| diag(DiagnosticCode::TransportError, e.to_string()))?;
                let (s, _) = tokio::time::timeout(LAUNCH_ACCEPT_TIMEOUT, listener.accept())
                    .await
                    .map_err(|_| {
                        diag(
                            DiagnosticCode::Timeout,
                            format!("no Godot peer connected to listen://{bound}"),
                        )
                    })?
                    .map_err(|e| diag(DiagnosticCode::TransportError, e.to_string()))?;
                (s, format!("tcp://{bound}"))
            } else {
                let addr = base.strip_prefix("tcp://").unwrap_or(base);
                let s = TcpStream::connect(addr).await.map_err(|e| {
                    diag(
                        DiagnosticCode::TransportError,
                        format!("connect Godot debug peer {addr}: {e}"),
                    )
                })?;
                (s, format!("tcp://{addr}"))
            };

            self.stream = Some(stream);
            self.rx_buf.clear();
            let info = TargetInfo {
                id: endpoint.clone(),
                engine: GameEngineKind::Godot,
                title: self.scene_name.clone(),
                pid,
                endpoint: Some(endpoint),
            };
            self.target = Some(info.clone());
            Ok(info)
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            self.stream = None;
            self.rx_buf.clear();
            if let Some(mut child) = self.child.take() {
                let _ = child.kill().await;
            }
            self.target = None;
            Ok(())
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        let cmd = self.dialect.scene_tree_cmd;
        let inspect_cmd = self.dialect.inspect_object_cmd;
        Box::pin(async move {
            if self.stream.is_some() {
                let _ = self.request_reply(cmd, Vec::new(), "scene:scene_tree").await?;
                if self.camera.is_none()
                    && let Some(cam_id) = self
                        .entities
                        .iter()
                        .find(|e| e.kind == "Camera3D" || e.kind == "Camera2D")
                        .map(|e| e.id)
                {
                    // Best-effort camera transform/FOV hydration; cancel-safe buffered timeout.
                    let args = self.inspect_args_for_dialect(cam_id);
                    let _ = self
                        .request_reply_timeout(
                            inspect_cmd,
                            args,
                            &["scene:inspect_object", "scene:inspect_objects"],
                            Duration::from_millis(250),
                        )
                        .await;
                }
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn scene_name(&mut self) -> AdapterFuture<'_, AdapterResult<(String, u64)>> {
        let out = (self.scene_name.clone(), self.scene_epoch);
        Box::pin(async move { Ok(AdapterDispatch::Handled(out)) })
    }

    fn scene_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        let ents = self.entities.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(ents)) })
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        let cam = self.camera.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(cam)) })
    }

    fn raycast(&mut self, x: f32, y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        let pick_cmd = self.dialect.pick_point_cmd;
        Box::pin(async move {
            let Some(cmd) = pick_cmd else {
                return Ok(AdapterDispatch::Unsupported("raycast disabled in current Godot dialect".into()));
            };
            let reply = self
                .request_reply(
                    cmd,
                    vec![GodotVariant::Float(f64::from(x)), GodotVariant::Float(f64::from(y))],
                    "scene:remote_objects_selected",
                )
                .await?;
            let ids = reply.data.first().and_then(GodotVariant::as_array).unwrap_or(&[]);
            let hits = ids
                .iter()
                .filter_map(GodotVariant::as_u64)
                .map(|id| {
                    let name = self
                        .entities
                        .iter()
                        .find(|e| e.id == id)
                        .map(|e| e.name.clone())
                        .unwrap_or_else(|| format!("Object#{id}"));
                    RaycastHit {
                        entity_id: id,
                        name,
                        distance: None,
                    }
                })
                .collect();
            Ok(AdapterDispatch::Handled(hits))
        })
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        let cmd = self.dialect.inspect_object_cmd;
        Box::pin(async move {
            let args = self.inspect_args_for_dialect(entity_id);
            let reply = self
                .request_reply_timeout(
                    cmd,
                    args,
                    &["scene:inspect_object", "scene:inspect_objects"],
                    RPC_TIMEOUT,
                )
                .await?;
            let (_, _, props) = parse_inspect_object(&reply.data).ok_or_else(|| {
                diag(
                    DiagnosticCode::EngineError,
                    format!("malformed {cmd} reply for {entity_id}"),
                )
            })?;
            Ok(AdapterDispatch::Handled(props))
        })
    }

    fn set_prop(
        &mut self,
        entity_id: u64,
        key: &str,
        value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let cmd = self.dialect.set_prop_cmd;
        let key = key.to_string();
        Box::pin(async move {
            let gval = GodotVariant::from_json(&value);
            self.send_cmd(
                cmd,
                vec![
                    GodotVariant::Int(entity_id as i64),
                    GodotVariant::String(key.clone()),
                    gval,
                ],
            )
            .await?;
            if let Some(e) = self.entities.iter_mut().find(|e| e.id == entity_id) {
                e.properties.insert(key, value);
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn watch_props(
        &mut self,
        entity_ids: &[u64],
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<u64, BTreeMap<String, Value>>>> {
        let cmd = self.dialect.inspect_object_cmd;
        let ids = entity_ids.to_vec();
        Box::pin(async move {
            let mut out = BTreeMap::new();
            if self.stream.is_none() {
                return Ok(AdapterDispatch::Handled(out));
            }
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if seen.insert(id) {
                    let args = self.inspect_args_for_dialect(id);
                    if let Ok(reply) = self
                        .request_reply_timeout(
                            cmd,
                            args,
                            &["scene:inspect_object", "scene:inspect_objects"],
                            Duration::from_millis(250),
                        )
                        .await
                        && let Some((_, _, props)) = parse_inspect_object(&reply.data)
                    {
                        out.insert(id, props);
                    }
                }
            }
            Ok(AdapterDispatch::Handled(out))
        })
    }

    fn send_input(&mut self, event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        let event = event.clone();
        Box::pin(async move {
            if !self.embedded_input || self.stream.is_none() {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            match event {
                InputEvent::KeyPress { key, duration_ms } => {
                    let Some((kc, uni)) = godot_keycode(&key) else {
                        return Err(diag(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'")));
                    };
                    let down = encode_godot_key_event(kc, uni, true, (false, false, false, false));
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                        .await?;
                    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                        tokio::time::sleep(Duration::from_millis(ms.min(5_000))).await;
                    }
                    let up = encode_godot_key_event(kc, 0, false, (false, false, false, false));
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                        .await?;
                }
                InputEvent::KeyChord { keys, duration_ms } => {
                    let mut parsed = Vec::with_capacity(keys.len());
                    for k in &keys {
                        let Some(pair) = godot_keycode(k) else {
                            return Err(diag(DiagnosticCode::InvalidQuery, format!("unknown key '{k}'")));
                        };
                        parsed.push(pair);
                    }
                    for &(kc, uni) in &parsed {
                        let down = encode_godot_key_event(kc, uni, true, (false, false, false, false));
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                            .await?;
                    }
                    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                        tokio::time::sleep(Duration::from_millis(ms.min(5_000))).await;
                    }
                    for &(kc, _) in parsed.iter().rev() {
                        let up = encode_godot_key_event(kc, 0, false, (false, false, false, false));
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                            .await?;
                    }
                }
                InputEvent::MouseClick { x, y, button } => {
                    let (btn, mask) = match button.trim().to_ascii_lowercase().as_str() {
                        "right" | "r" | "secondary" => (2u8, 2u8),
                        "middle" | "m" | "wheel" => (3u8, 4u8),
                        _ => (1u8, 1u8),
                    };
                    let (lx, ly) = self.last_mouse_pos;
                    let mv = encode_godot_mouse_motion_event(x, y, x - lx, y - ly, 0);
                    self.last_mouse_pos = (x, y);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(mv)])
                        .await?;
                    let down = encode_godot_mouse_button_event(btn, x, y, true, mask);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                        .await?;
                    let up = encode_godot_mouse_button_event(btn, x, y, false, 0);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                        .await?;
                }
                InputEvent::MouseDelta { dx, dy } => {
                    let (lx, ly) = self.last_mouse_pos;
                    let nx = lx + dx;
                    let ny = ly + dy;
                    let pkt = encode_godot_mouse_motion_event(nx, ny, dx, dy, 0);
                    self.last_mouse_pos = (nx, ny);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(pkt)])
                        .await?;
                }
                InputEvent::GamepadButton {
                    button,
                    duration_ms,
                } => {
                    let lower = button.trim().to_ascii_lowercase();
                    if matches!(lower.as_str(), "lt" | "l2" | "lefttrigger" | "left_trigger") {
                        let down = encode_godot_joy_motion_event(0, 4, 1.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                            .await?;
                        tokio::time::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(5_000)))
                            .await;
                        let up = encode_godot_joy_motion_event(0, 4, 0.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                            .await?;
                    } else if matches!(lower.as_str(), "rt" | "r2" | "righttrigger" | "right_trigger") {
                        let down = encode_godot_joy_motion_event(0, 5, 1.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                            .await?;
                        tokio::time::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(5_000)))
                            .await;
                        let up = encode_godot_joy_motion_event(0, 5, 0.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                            .await?;
                    } else {
                        let Some(btn) = godot_joy_button(&lower) else {
                            return Err(diag(
                                DiagnosticCode::InvalidQuery,
                                format!("unknown gamepad button '{button}'"),
                            ));
                        };
                        let down = encode_godot_joy_button_event(0, btn, true);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                            .await?;
                        tokio::time::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(5_000)))
                            .await;
                        let up = encode_godot_joy_button_event(0, btn, false);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                            .await?;
                    }
                }
                InputEvent::GamepadAxis {
                    axis,
                    value,
                    duration_ms,
                } => {
                    let Some(ax) = godot_joy_axis(&axis) else {
                        return Err(diag(
                            DiagnosticCode::InvalidQuery,
                            format!("unknown gamepad axis '{axis}'"),
                        ));
                    };
                    let set_pkt = encode_godot_joy_motion_event(0, ax, value.clamp(-1.0, 1.0));
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(set_pkt)])
                        .await?;
                    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                        tokio::time::sleep(Duration::from_millis(ms.min(5_000))).await;
                        let clr_pkt = encode_godot_joy_motion_event(0, ax, 0.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(clr_pkt)])
                            .await?;
                    }
                }
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        let use_a11y = self.dialect.use_accesskit_ui && !self.embedded_input;
        let cmd = self.dialect.scene_tree_cmd;
        Box::pin(async move {
            if use_a11y {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            if self.entities.is_empty() {
                let _ = self.request_reply(cmd, Vec::new(), "scene:scene_tree").await?;
            }
            Ok(AdapterDispatch::Handled(synthesize_ui_from_scene_entities(
                &self.entities,
            )))
        })
    }

    fn ui_action(
        &mut self,
        ui_id: u64,
        op: &UiActionOp,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let use_a11y = self.dialect.use_accesskit_ui;
        let cmd = self.dialect.set_prop_cmd;
        let op = op.clone();
        Box::pin(async move {
            if use_a11y {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            match op {
                UiActionOp::SetValue { value } => {
                    self.send_cmd(
                        cmd,
                        vec![
                            GodotVariant::Int(ui_id as i64),
                            GodotVariant::String("text".into()),
                            GodotVariant::String(value.clone()),
                        ],
                    )
                    .await?;
                    if let Some(e) = self.entities.iter_mut().find(|e| e.id == ui_id) {
                        e.properties.insert("text".into(), Value::String(value));
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
                UiActionOp::Click | UiActionOp::Focus => Ok(AdapterDispatch::UseCoreDefault),
            }
        })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        Box::pin(async move {
            if self.dialect.supports_rq_screenshot && self.stream.is_some() {
                let req_id = self.screenshot_req_id;
                self.screenshot_req_id = self.screenshot_req_id.wrapping_add(1).max(1);
                if let Ok(reply) = self
                    .request_reply_timeout(
                        "scene:rq_screenshot",
                        vec![GodotVariant::Int(req_id)],
                        &["game_view:get_screenshot"],
                        Duration::from_millis(1200),
                    )
                    .await
                    && let Some(path) = reply.data.get(3).and_then(GodotVariant::as_str)
                    && let Ok(bytes) = std::fs::read(path)
                {
                    let _ = std::fs::remove_file(path);
                    if let Ok(frame) = decode_image_to_frame(&bytes) {
                        return Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                            width: frame.width,
                            height: frame.height,
                            bytes: frame.rgba,
                        }));
                    }
                }
            }
            match self.read_latest_movie_frame() {
                Some(Ok(frame)) => Ok(AdapterDispatch::Handled(frame)),
                Some(Err(e)) => Err(e),
                None => Ok(AdapterDispatch::UseCoreDefault),
            }
        })
    }

    fn set_debug_draw(
        &mut self,
        mode: DebugDrawMode,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let cmd = self.dialect.set_prop_cmd;
        Box::pin(async move {
            let root_id = self.entities.first().map(|e| e.id).unwrap_or(0);
            self.send_cmd(
                cmd,
                vec![
                    GodotVariant::Int(root_id as i64),
                    GodotVariant::String("debug_draw".into()),
                    GodotVariant::Int(debug_draw_to_godot_enum(mode)),
                ],
            )
            .await?;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let clock = self.clock.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(clock)) })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let op = op.clone();
        Box::pin(async move {
            match op {
                ClockOp::Pause => {
                    self.send_cmd("break", Vec::new()).await?;
                    self.clock.paused = true;
                }
                ClockOp::Resume => {
                    self.send_cmd("continue", Vec::new()).await?;
                    self.clock.paused = false;
                }
                ClockOp::Step { frames } => {
                    if !self.clock.paused {
                        return Ok(AdapterDispatch::Unsupported(
                            "Godot remote-debug stepping ('next') requires paused script-debugger state; call 'clock pause' first".into(),
                        ));
                    }
                    for _ in 0..frames {
                        self.send_cmd("next", Vec::new()).await?;
                    }
                    self.clock.tick += u64::from(frames);
                    self.clock.sim_time_secs += f64::from(frames) / 60.0;
                }
                ClockOp::TimeScale { scale } => {
                    if !self.dialect.supports_speed_changed {
                        return Ok(AdapterDispatch::Unsupported(
                            "Godot < 4.4 SceneDebugger does not expose scene:speed_changed".into(),
                        ));
                    }
                    self.send_cmd("scene:speed_changed", vec![GodotVariant::Float(f64::from(scale))])
                        .await?;
                    self.clock.time_scale = scale;
                }
                ClockOp::Status => {}
            }
            Ok(AdapterDispatch::Handled(self.clock.clone()))
        })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        let logs = self.logs.drain_since(since_seq);
        Box::pin(async move { Ok(AdapterDispatch::Handled(logs)) })
    }

    fn perf_metrics(&mut self) -> AdapterFuture<'_, AdapterResult<PerfMetrics>> {
        let perf = self.perf.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(perf)) })
    }

    fn audio_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<AudioSnapshot>> {
        let cmd = self.dialect.inspect_object_cmd;
        Box::pin(async move {
            let audio_ids: Vec<(u64, String)> = self
                .entities
                .iter()
                .filter(|e| {
                    e.kind.starts_with("AudioStreamPlayer")
                        || e.components
                            .iter()
                            .any(|c| c.starts_with("AudioStreamPlayer"))
                })
                .map(|e| (e.id, e.name.clone()))
                .collect();

            let mut active_sources = Vec::new();
            for (id, name) in audio_ids {
                let mut props = self
                    .entities
                    .iter()
                    .find(|e| e.id == id)
                    .map(|e| e.properties.clone())
                    .unwrap_or_default();
                if self.stream.is_some() {
                    let args = self.inspect_args_for_dialect(id);
                    if let Ok(reply) = self
                        .request_reply_timeout(
                            cmd,
                            args,
                            &["scene:inspect_object", "scene:inspect_objects"],
                            Duration::from_millis(300),
                        )
                        .await
                        && let Some((_, _, fresh)) = parse_inspect_object(&reply.data)
                    {
                        props.extend(fresh);
                    }
                }
                let playing = props
                    .get("playing")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let volume = props
                    .get("volume_db")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32);
                let bus = props
                    .get("bus")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let clip = props.get("stream").and_then(|v| {
                    v.as_str()
                        .map(str::to_string)
                        .or_else(|| Some(v.to_string()).filter(|s| s != "null"))
                });
                active_sources.push(AudioSourceState {
                    name,
                    entity_id: Some(id),
                    clip,
                    playing,
                    volume,
                    bus,
                });
            }
            let any_playing = active_sources.iter().any(|s| s.playing);
            Ok(AdapterDispatch::Handled(AudioSnapshot {
                active_sources,
                rms_db: None,
                peak_db: None,
                silent: !any_playing || self.audio_muted,
                clipping: false,
                muted: self.audio_muted,
                latency_ms: self.audio_latency_ms,
                source: Some("godot_scene".into()),
            }))
        })
    }

    fn audio_set_muted(&mut self, muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            self.send_cmd("scene:debug_mute_audio", vec![GodotVariant::Bool(muted)])
                .await?;
            self.audio_muted = muted;
            Ok(AdapterDispatch::Handled(()))
        })
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

fn discover_godot_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("GODOT_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates = ["godot", "godot4", "Godot"];
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in candidates {
            let p = dir.join(name);
            if p.is_file() {
                return Some(p);
            }
            #[cfg(windows)]
            {
                let exe = dir.join(format!("{name}.exe"));
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        for app_bin in [
            "/Applications/Godot.app/Contents/MacOS/Godot",
            "/Applications/Godot_mono.app/Contents/MacOS/Godot",
        ] {
            let p = PathBuf::from(app_bin);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

async fn probe_godot_version(bin: &Path) -> Option<GodotVersion> {
    let out = tokio::time::timeout(
        Duration::from_secs(3),
        Command::new(bin).arg("--version").output(),
    )
    .await
    .ok()?
    .ok()?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    GodotVersion::parse(&stdout)
}

fn extract_write_movie_dir(args: &[String]) -> Option<PathBuf> {
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        if arg == "--write-movie"
            && let Some(val) = iter.next()
        {
            let p = PathBuf::from(val);
            return Some(if p.extension().is_some() {
                p.parent().unwrap_or(Path::new(".")).to_path_buf()
            } else {
                p
            });
        }
    }
    None
}
