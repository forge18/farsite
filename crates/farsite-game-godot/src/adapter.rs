//! `GodotAdapter`: static 7-area `EngineAdapter` for Godot 4.0 through current.
//!
//! Owns the `--remote-debug` TCP connection (`EngineDebugger` / `SceneDebugger`) and
//! resolved [`GodotDialect`] at the top of the adapter struct.

use crate::protocol::{
    DebuggerMessage, EnvelopeFormat, GodotDialect, GodotVersion, apply_object_props,
    apply_perf_message, debug_draw_for_buffer_kind, debug_draw_to_godot_enum,
    encode_godot_joy_button_event, encode_godot_joy_motion_event, encode_godot_key_event,
    encode_godot_mouse_button_event, encode_godot_mouse_motion_event, godot_joy_axis,
    godot_joy_button, godot_keycode, parse_error_log, parse_inspect_object, parse_inspect_objects,
    parse_scene_tree, read_debugger_message_buffered, synthesize_ui_from_scene_entities,
    write_debugger_message,
};
use crate::variant::GodotVariant;
use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, BufferCapture, EngineAdapter, FrameCapture,
    LogRingBuffer, RaycastHit,
};
use farsite_game_proto::{
    AudioSnapshot, AudioSourceState, BufferKind, CameraState, CapabilitySet, CapabilitySource,
    ClockOp, ClockState, DebugDrawMode, DiagnosticCode, GameDiagnostic, GameEngineKind, InputEvent,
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
    viewport_size: (u32, u32),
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
            viewport_size: (1152, 648),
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
                        apply_object_props(e, &props, &mut self.camera, self.viewport_size);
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
                            if text.contains("Godot Engine v")
                                && let Some(ver) = GodotVersion::parse(text)
                            {
                                let prev_env = self.dialect.envelope;
                                self.dialect = GodotDialect::for_version(ver);
                                self.dialect.envelope = prev_env;
                            }
                            self.logs.push(LogLevel::Info, "godot", text, None);
                        }
                    }
                }
            }
            "performance:profile_frame" | "servers:memory_usage" => {
                if msg.name == "performance:profile_frame" {
                    if let Some(ft_s) = msg.data.get(1).and_then(GodotVariant::as_f64)
                        && ft_s.is_finite()
                        && ft_s > 0.0
                    {
                        self.clock.sim_time_secs += ft_s.min(1.0);
                    }
                    if let Some(lat_s) = msg.data.get(23).and_then(GodotVariant::as_f64) {
                        self.audio_latency_ms = Some((lat_s * 1000.0) as f32);
                    }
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

    async fn send_cmd(
        &mut self,
        name: &str,
        data: Vec<GodotVariant>,
    ) -> Result<(), GameDiagnostic> {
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

    async fn inspect_object_adaptive(
        &mut self,
        entity_id: u64,
        timeout: Duration,
    ) -> Result<DebuggerMessage, GameDiagnostic> {
        let cmd = self.dialect.inspect_object_cmd;
        let args = self.inspect_args_for_dialect(entity_id);
        match self
            .request_reply_timeout(
                cmd,
                args,
                &["scene:inspect_object", "scene:inspect_objects"],
                timeout,
            )
            .await
        {
            Ok(reply) => Ok(reply),
            Err(_) if cmd == "scene:inspect_objects" => {
                // Fallback for Godot 4.0-4.4 peers attached without binary version probe.
                self.dialect.inspect_object_cmd = "scene:inspect_object";
                self.request_reply_timeout(
                    "scene:inspect_object",
                    vec![GodotVariant::Int(entity_id as i64)],
                    &["scene:inspect_object", "scene:inspect_objects"],
                    timeout,
                )
                .await
            }
            Err(e) => Err(e),
        }
    }

    fn root_viewport_id(&self) -> u64 {
        self.entities
            .iter()
            .find(|e| {
                e.name == "root" || matches!(e.kind.as_str(), "Window" | "Viewport" | "SubViewport")
            })
            .or_else(|| self.entities.first())
            .map(|e| e.id)
            .unwrap_or(0)
    }

    async fn capture_rq_screenshot(&mut self) -> Option<FrameCapture> {
        if !self.dialect.supports_rq_screenshot || self.stream.is_none() {
            return None;
        }
        let req_id = self.screenshot_req_id;
        self.screenshot_req_id = self.screenshot_req_id.wrapping_add(1).max(1);
        let reply = self
            .request_reply_timeout(
                "scene:rq_screenshot",
                vec![GodotVariant::Int(req_id)],
                &["game_view:get_screenshot"],
                Duration::from_millis(1200),
            )
            .await
            .ok()?;
        let path = reply.data.get(3).and_then(GodotVariant::as_str)?;
        let bytes = std::fs::read(path).ok()?;
        let _ = std::fs::remove_file(path);
        let frame = decode_image_to_frame(&bytes).ok()?;
        self.viewport_size = (frame.width, frame.height);
        Some(FrameCapture::Rgba {
            width: frame.width,
            height: frame.height,
            bytes: frame.rgba,
        })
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
            deep_buffers: self.dialect.supports_rq_screenshot,
            invoke: false,
            single_step: self.dialect.supports_suspend_step || self.clock.paused,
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
                    Some(v) => format!(
                        "Godot {}.{}.{} ({})",
                        v.major,
                        v.minor,
                        v.patch,
                        bin.display()
                    ),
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
            let target_p = Path::new(&config.target_path);
            let is_project_file =
                target_p.file_name().and_then(|n| n.to_str()) == Some("project.godot");
            let project_dir = if is_project_file {
                target_p.parent().map(Path::to_path_buf)
            } else if target_p.is_dir() {
                Some(target_p.to_path_buf())
            } else {
                None
            };
            let bin = if target_p.is_file() && !is_project_file {
                target_p.to_path_buf()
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

            let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
                diag(
                    DiagnosticCode::TransportError,
                    format!("bind debug TCP: {e}"),
                )
            })?;
            let addr = listener
                .local_addr()
                .map_err(|e| diag(DiagnosticCode::TransportError, e.to_string()))?;

            let mut cmd = Command::new(&bin);
            if let Some(ref pdir) = project_dir {
                cmd.arg("--path").arg(pdir);
            }
            cmd.arg("--remote-debug").arg(format!("tcp://{addr}"));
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
            let use_embedded = self.dialect.supports_embedded_input && !has_explicit_display;
            if use_embedded {
                cmd.args(["--embedded", "--display-driver", "embedded"]);
            }
            let (vw, vh) = read_project_viewport_size(project_dir.as_deref().unwrap_or(target_p));
            self.viewport_size = (vw, vh);
            let embedded_res = if use_embedded {
                if !config.args.iter().any(|a| a == "--resolution") {
                    cmd.arg("--resolution").arg(format!("{vw}x{vh}"));
                }
                Some((vw, vh))
            } else {
                None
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

            let mut child = cmd
                .spawn()
                .map_err(|e| diag(DiagnosticCode::EngineError, format!("spawn Godot: {e}")))?;
            let pid = child.id();

            let stream = match tokio::time::timeout(LAUNCH_ACCEPT_TIMEOUT, listener.accept()).await
            {
                Ok(Ok((stream, _))) => stream,
                Ok(Err(e)) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(diag(DiagnosticCode::TransportError, e.to_string()));
                }
                Err(_) => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(diag(
                        DiagnosticCode::Timeout,
                        format!("Godot did not connect to --remote-debug tcp://{addr} within 15s"),
                    ));
                }
            };

            self.child = Some(child);
            self.stream = Some(stream);
            self.rx_buf.clear();
            let _ = self
                .send_cmd("profiler:performance", vec![GodotVariant::Bool(true)])
                .await;
            if let Some((w, h)) = embedded_res {
                let _ = self
                    .send_cmd(
                        "embed:window_size",
                        vec![GodotVariant::Vector2i(w as i32, h as i32)],
                    )
                    .await;
            }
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
            let mut pid = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("pid=").and_then(|v| v.parse::<u32>().ok()));
            if let Some(ver) = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("version=").and_then(GodotVersion::parse))
            {
                self.dialect = GodotDialect::for_version(ver);
            }
            let (stream, endpoint) = if let Some(addr) = base.strip_prefix("listen://") {
                let listener = TcpListener::bind(addr).await.map_err(|e| {
                    diag(
                        DiagnosticCode::TransportError,
                        format!("listen {addr}: {e}"),
                    )
                })?;
                let bound = listener
                    .local_addr()
                    .map_err(|e| diag(DiagnosticCode::TransportError, e.to_string()))?;
                let (s, peer) = tokio::time::timeout(LAUNCH_ACCEPT_TIMEOUT, listener.accept())
                    .await
                    .map_err(|_| {
                        diag(
                            DiagnosticCode::Timeout,
                            format!("no Godot peer connected to listen://{bound}"),
                        )
                    })?
                    .map_err(|e| diag(DiagnosticCode::TransportError, e.to_string()))?;
                if pid.is_none() && peer.ip().is_loopback() {
                    pid = farsite_game_platform::resolve_localhost_peer_pid(peer.port());
                }
                (s, format!("tcp://{bound}"))
            } else {
                let addr = base.strip_prefix("tcp://").unwrap_or(base);
                let s = TcpStream::connect(addr).await.map_err(|e| {
                    diag(
                        DiagnosticCode::TransportError,
                        format!("connect Godot debug peer {addr}: {e}"),
                    )
                })?;
                if pid.is_none()
                    && let Ok(peer) = s.peer_addr()
                    && peer.ip().is_loopback()
                {
                    pid = farsite_game_platform::resolve_localhost_peer_pid(peer.port());
                }
                (s, format!("tcp://{addr}"))
            };

            self.stream = Some(stream);
            self.rx_buf.clear();
            let _ = self
                .send_cmd("profiler:performance", vec![GodotVariant::Bool(true)])
                .await;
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
                let _ = child.wait().await;
            }
            self.target = None;
            self.entities.clear();
            self.camera = None;
            self.embedded_input = false;
            self.audio_muted = false;
            self.audio_latency_ms = None;
            self.perf = PerfMetrics::default();
            self.clock = ClockState {
                tick: 1,
                ..ClockState::default()
            };
            Ok(())
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        let cmd = self.dialect.scene_tree_cmd;
        Box::pin(async move {
            if self.stream.is_some() {
                let _ = self
                    .request_reply(cmd, Vec::new(), "scene:scene_tree")
                    .await?;
                if let Some(cam_id) = self
                    .entities
                    .iter()
                    .find(|e| e.kind == "Camera3D" || e.kind == "Camera2D")
                    .map(|e| e.id)
                {
                    let _ = self
                        .inspect_object_adaptive(cam_id, Duration::from_millis(250))
                        .await;
                }
                // Hydrate Control bounds/text when UI comes from Godot scene tree (embedded or <4.5).
                if self.embedded_input || !self.dialect.use_accesskit_ui {
                    let ui_ids: Vec<u64> = self
                        .entities
                        .iter()
                        .filter(|e| {
                            e.active
                                && e.screen_rect.is_none()
                                && matches!(
                                    e.kind.as_str(),
                                    "Button"
                                        | "TextureButton"
                                        | "CheckBox"
                                        | "CheckButton"
                                        | "LineEdit"
                                        | "TextEdit"
                                        | "Label"
                                        | "RichTextLabel"
                                        | "HSlider"
                                        | "VSlider"
                                        | "OptionButton"
                                )
                        })
                        .take(16)
                        .map(|e| e.id)
                        .collect();
                    for id in ui_ids {
                        let _ = self
                            .inspect_object_adaptive(id, Duration::from_millis(200))
                            .await;
                    }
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
            if let Some(cmd) = pick_cmd {
                let reply = self
                    .request_reply(
                        cmd,
                        vec![
                            GodotVariant::Float(f64::from(x)),
                            GodotVariant::Float(f64::from(y)),
                        ],
                        "scene:remote_objects_selected",
                    )
                    .await?;
                let ids = reply
                    .data
                    .first()
                    .and_then(GodotVariant::as_array)
                    .unwrap_or(&[]);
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
                return Ok(AdapterDispatch::Handled(hits));
            }
            // Zero-injection screen-space hit-test against hydrated entity screen_rects.
            let mut matched: Vec<(f32, RaycastHit)> = self
                .entities
                .iter()
                .filter_map(|e| {
                    let r = e.screen_rect?;
                    if e.active && x >= r.x && x <= r.x + r.width && y >= r.y && y <= r.y + r.height
                    {
                        Some((
                            r.width * r.height,
                            RaycastHit {
                                entity_id: e.id,
                                name: e.name.clone(),
                                distance: e.distance_to_camera,
                            },
                        ))
                    } else {
                        None
                    }
                })
                .collect();
            matched.sort_by(|a, b| a.0.total_cmp(&b.0));
            Ok(AdapterDispatch::Handled(
                matched.into_iter().map(|(_, h)| h).collect(),
            ))
        })
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        Box::pin(async move {
            let reply = self.inspect_object_adaptive(entity_id, RPC_TIMEOUT).await?;
            let (_, _, props) = parse_inspect_object(&reply.data).ok_or_else(|| {
                diag(
                    DiagnosticCode::EngineError,
                    format!(
                        "malformed {} reply for {entity_id}",
                        self.dialect.inspect_object_cmd
                    ),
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
            let gval = encode_godot_prop_value(
                self.entities.iter().find(|e| e.id == entity_id),
                &key,
                &value,
            );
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
        let ids = entity_ids.to_vec();
        Box::pin(async move {
            let mut out = BTreeMap::new();
            if self.stream.is_none() {
                return Ok(AdapterDispatch::Handled(out));
            }
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if seen.insert(id)
                    && let Ok(reply) = self
                        .inspect_object_adaptive(id, Duration::from_millis(250))
                        .await
                    && let Some((_, _, props)) = parse_inspect_object(&reply.data)
                {
                    out.insert(id, props);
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
                        return Err(diag(
                            DiagnosticCode::InvalidQuery,
                            format!("unknown key '{key}'"),
                        ));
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
                InputEvent::KeyDown { key } => {
                    let Some((kc, uni)) = godot_keycode(&key) else {
                        return Err(diag(
                            DiagnosticCode::InvalidQuery,
                            format!("unknown key '{key}'"),
                        ));
                    };
                    let down = encode_godot_key_event(kc, uni, true, (false, false, false, false));
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                        .await?;
                }
                InputEvent::KeyUp { key } => {
                    let Some((kc, _)) = godot_keycode(&key) else {
                        return Err(diag(
                            DiagnosticCode::InvalidQuery,
                            format!("unknown key '{key}'"),
                        ));
                    };
                    let up = encode_godot_key_event(kc, 0, false, (false, false, false, false));
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                        .await?;
                }
                InputEvent::TextType { text } => {
                    for ch in text.chars() {
                        let s = ch.to_string();
                        if let Some((kc, uni)) = godot_keycode(&s) {
                            let shift = ch.is_ascii_uppercase()
                                || matches!(
                                    ch,
                                    '!' | '@'
                                        | '#'
                                        | '$'
                                        | '%'
                                        | '^'
                                        | '&'
                                        | '*'
                                        | '('
                                        | ')'
                                        | '_'
                                        | '+'
                                        | '{'
                                        | '}'
                                        | '|'
                                        | ':'
                                        | '"'
                                        | '<'
                                        | '>'
                                        | '?'
                                        | '~'
                                );
                            let down =
                                encode_godot_key_event(kc, uni, true, (shift, false, false, false));
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                                .await?;
                            let up =
                                encode_godot_key_event(kc, 0, false, (shift, false, false, false));
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                                .await?;
                        }
                    }
                }
                InputEvent::KeyChord { keys, duration_ms } => {
                    let mut parsed = Vec::with_capacity(keys.len());
                    let mut mods = (false, false, false, false);
                    for k in &keys {
                        let lower = k.trim().to_ascii_lowercase();
                        match lower.as_str() {
                            "shift" | "lshift" | "rshift" => mods.0 = true,
                            "ctrl" | "control" | "lctrl" | "rctrl" => mods.1 = true,
                            "alt" | "option" | "lalt" | "ralt" => mods.2 = true,
                            "meta" | "cmd" | "command" | "super" => mods.3 = true,
                            _ => {}
                        }
                        let Some(pair) = godot_keycode(k) else {
                            return Err(diag(
                                DiagnosticCode::InvalidQuery,
                                format!("unknown key '{k}'"),
                            ));
                        };
                        parsed.push(pair);
                    }
                    for &(kc, uni) in &parsed {
                        let down = encode_godot_key_event(kc, uni, true, mods);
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
                    let (btn, mask) = godot_mouse_button(&button);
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
                InputEvent::MouseMove { x, y } => {
                    let (lx, ly) = self.last_mouse_pos;
                    let mv = encode_godot_mouse_motion_event(x, y, x - lx, y - ly, 0);
                    self.last_mouse_pos = (x, y);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(mv)])
                        .await?;
                }
                InputEvent::MouseDrag {
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    button,
                    duration_ms,
                } => {
                    let (btn, mask) = godot_mouse_button(&button);
                    let (lx, ly) = self.last_mouse_pos;
                    let mv0 = encode_godot_mouse_motion_event(
                        from_x,
                        from_y,
                        from_x - lx,
                        from_y - ly,
                        0,
                    );
                    self.last_mouse_pos = (from_x, from_y);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(mv0)])
                        .await?;
                    let down = encode_godot_mouse_button_event(btn, from_x, from_y, true, mask);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                        .await?;
                    let dur = duration_ms.unwrap_or(80).clamp(16, 5_000);
                    let n = ((dur / 16) as u32).clamp(2, 60);
                    let step_ms = dur / u64::from(n);
                    let mut px = from_x;
                    let mut py = from_y;
                    for i in 1..=n {
                        let t = i as f32 / n as f32;
                        let nx = from_x + (to_x - from_x) * t;
                        let ny = from_y + (to_y - from_y) * t;
                        let step_mv =
                            encode_godot_mouse_motion_event(nx, ny, nx - px, ny - py, mask);
                        px = nx;
                        py = ny;
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(step_mv)])
                            .await?;
                        if step_ms > 0 {
                            tokio::time::sleep(Duration::from_millis(step_ms)).await;
                        }
                    }
                    self.last_mouse_pos = (to_x, to_y);
                    let up = encode_godot_mouse_button_event(btn, to_x, to_y, false, 0);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                        .await?;
                }
                InputEvent::MouseScroll { dx, dy, x, y } => {
                    let (sx, sy) = match (x, y) {
                        (Some(px), Some(py)) => {
                            let (lx, ly) = self.last_mouse_pos;
                            let mv = encode_godot_mouse_motion_event(px, py, px - lx, py - ly, 0);
                            self.last_mouse_pos = (px, py);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(mv)])
                                .await?;
                            (px, py)
                        }
                        _ => self.last_mouse_pos,
                    };
                    if dy.abs() > f32::EPSILON {
                        // Godot MouseButton: 4 = WHEEL_UP, 5 = WHEEL_DOWN
                        let btn = if dy > 0.0 { 4u8 } else { 5u8 };
                        let count = dy.abs().round().clamp(1.0, 20.0) as u32;
                        for _ in 0..count {
                            let down = encode_godot_mouse_button_event(btn, sx, sy, true, 0);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                                .await?;
                            let up = encode_godot_mouse_button_event(btn, sx, sy, false, 0);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                                .await?;
                        }
                    }
                    if dx.abs() > f32::EPSILON {
                        // Godot MouseButton: 6 = WHEEL_LEFT, 7 = WHEEL_RIGHT
                        let btn = if dx < 0.0 { 6u8 } else { 7u8 };
                        let count = dx.abs().round().clamp(1.0, 20.0) as u32;
                        for _ in 0..count {
                            let down = encode_godot_mouse_button_event(btn, sx, sy, true, 0);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                                .await?;
                            let up = encode_godot_mouse_button_event(btn, sx, sy, false, 0);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                                .await?;
                        }
                    }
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
                        tokio::time::sleep(Duration::from_millis(
                            duration_ms.unwrap_or(50).min(5_000),
                        ))
                        .await;
                        let up = encode_godot_joy_motion_event(0, 4, 0.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                            .await?;
                    } else if matches!(
                        lower.as_str(),
                        "rt" | "r2" | "righttrigger" | "right_trigger"
                    ) {
                        let down = encode_godot_joy_motion_event(0, 5, 1.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                            .await?;
                        tokio::time::sleep(Duration::from_millis(
                            duration_ms.unwrap_or(50).min(5_000),
                        ))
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
                        tokio::time::sleep(Duration::from_millis(
                            duration_ms.unwrap_or(50).min(5_000),
                        ))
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
                InputEvent::GamepadState {
                    axes,
                    buttons,
                    duration_ms,
                } => {
                    let mut set_axes = Vec::with_capacity(axes.len());
                    for (axis, value) in &axes {
                        let Some(ax) = godot_joy_axis(axis) else {
                            return Err(diag(
                                DiagnosticCode::InvalidQuery,
                                format!("unknown gamepad axis '{axis}'"),
                            ));
                        };
                        let pkt = encode_godot_joy_motion_event(0, ax, value.clamp(-1.0, 1.0));
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(pkt)])
                            .await?;
                        set_axes.push(ax);
                    }
                    let mut pressed_btns = Vec::with_capacity(buttons.len());
                    for button in &buttons {
                        let lower = button.trim().to_ascii_lowercase();
                        if matches!(lower.as_str(), "lt" | "l2" | "lefttrigger" | "left_trigger") {
                            let pkt = encode_godot_joy_motion_event(0, 4, 1.0);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(pkt)])
                                .await?;
                            set_axes.push(4);
                        } else if matches!(
                            lower.as_str(),
                            "rt" | "r2" | "righttrigger" | "right_trigger"
                        ) {
                            let pkt = encode_godot_joy_motion_event(0, 5, 1.0);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(pkt)])
                                .await?;
                            set_axes.push(5);
                        } else {
                            let Some(btn) = godot_joy_button(&lower) else {
                                return Err(diag(
                                    DiagnosticCode::InvalidQuery,
                                    format!("unknown gamepad button '{button}'"),
                                ));
                            };
                            let pkt = encode_godot_joy_button_event(0, btn, true);
                            self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(pkt)])
                                .await?;
                            pressed_btns.push(btn);
                        }
                    }
                    let hold = duration_ms.unwrap_or(50).min(5_000);
                    if hold > 0 {
                        tokio::time::sleep(Duration::from_millis(hold)).await;
                    }
                    for btn in pressed_btns {
                        let pkt = encode_godot_joy_button_event(0, btn, false);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(pkt)])
                            .await?;
                    }
                    for ax in set_axes {
                        let pkt = encode_godot_joy_motion_event(0, ax, 0.0);
                        self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(pkt)])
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
                let _ = self
                    .request_reply(cmd, Vec::new(), "scene:scene_tree")
                    .await?;
            }
            Ok(AdapterDispatch::Handled(synthesize_ui_from_scene_entities(
                &self.entities,
            )))
        })
    }

    fn ui_action(&mut self, ui_id: u64, op: &UiActionOp) -> AdapterFuture<'_, AdapterResult<()>> {
        let use_a11y = self.dialect.use_accesskit_ui && !self.embedded_input;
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
                UiActionOp::Click | UiActionOp::Focus => {
                    if !self.embedded_input || self.stream.is_none() {
                        return Ok(AdapterDispatch::UseCoreDefault);
                    }
                    let mut rect = self
                        .entities
                        .iter()
                        .find(|e| e.id == ui_id)
                        .and_then(|e| e.screen_rect);
                    if rect.is_none() {
                        let _ = self
                            .inspect_object_adaptive(ui_id, Duration::from_millis(500))
                            .await;
                        rect = self
                            .entities
                            .iter()
                            .find(|e| e.id == ui_id)
                            .and_then(|e| e.screen_rect);
                    }
                    let Some(r) = rect else {
                        return Ok(AdapterDispatch::UseCoreDefault);
                    };
                    let cx = r.x + r.width * 0.5;
                    let cy = r.y + r.height * 0.5;
                    let (lx, ly) = self.last_mouse_pos;
                    let mv = encode_godot_mouse_motion_event(cx, cy, cx - lx, cy - ly, 0);
                    self.last_mouse_pos = (cx, cy);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(mv)])
                        .await?;
                    let down = encode_godot_mouse_button_event(1, cx, cy, true, 1);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(down)])
                        .await?;
                    let up = encode_godot_mouse_button_event(1, cx, cy, false, 0);
                    self.send_cmd("embed:event", vec![GodotVariant::PackedByteArray(up)])
                        .await?;
                    Ok(AdapterDispatch::Handled(()))
                }
            }
        })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        Box::pin(async move {
            if let Some(frame) = self.capture_rq_screenshot().await {
                return Ok(AdapterDispatch::Handled(frame));
            }
            match self.read_latest_movie_frame() {
                Some(Ok(frame)) => Ok(AdapterDispatch::Handled(frame)),
                Some(Err(e)) => Err(e),
                None => Ok(AdapterDispatch::UseCoreDefault),
            }
        })
    }

    fn capture_buffers(
        &mut self,
        kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        let kinds = kinds.to_vec();
        let set_cmd = self.dialect.set_prop_cmd;
        Box::pin(async move {
            if !self.dialect.supports_rq_screenshot || self.stream.is_none() {
                return Ok(AdapterDispatch::Unsupported(
                    "Godot buffer capture requires Godot 4.4+ scene:rq_screenshot".into(),
                ));
            }
            let vp_id = self.root_viewport_id();
            let mut out = Vec::new();
            let mut changed_debug_draw = false;
            for kind in kinds {
                let Some(mode_enum) = debug_draw_for_buffer_kind(kind) else {
                    continue;
                };
                if mode_enum != 0 || changed_debug_draw {
                    let _ = self
                        .send_cmd(
                            set_cmd,
                            vec![
                                GodotVariant::Int(vp_id as i64),
                                GodotVariant::String("debug_draw".into()),
                                GodotVariant::Int(mode_enum),
                            ],
                        )
                        .await;
                    changed_debug_draw = true;
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }
                if let Some(frame) = self.capture_rq_screenshot().await {
                    out.push(BufferCapture { kind, frame });
                }
            }
            if changed_debug_draw {
                let _ = self
                    .send_cmd(
                        set_cmd,
                        vec![
                            GodotVariant::Int(vp_id as i64),
                            GodotVariant::String("debug_draw".into()),
                            GodotVariant::Int(0),
                        ],
                    )
                    .await;
            }
            Ok(AdapterDispatch::Handled(out))
        })
    }

    fn set_debug_draw(&mut self, mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        let cmd = self.dialect.set_prop_cmd;
        Box::pin(async move {
            let root_id = self.root_viewport_id();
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
        let suspend_step = self.dialect.supports_suspend_step;
        Box::pin(async move {
            match op {
                ClockOp::Pause => {
                    if suspend_step {
                        self.send_cmd("scene:suspend_changed", vec![GodotVariant::Bool(true)])
                            .await?;
                    } else {
                        self.send_cmd("break", Vec::new()).await?;
                    }
                    self.clock.paused = true;
                }
                ClockOp::Resume => {
                    if suspend_step {
                        self.send_cmd("scene:suspend_changed", vec![GodotVariant::Bool(false)])
                            .await?;
                    } else {
                        self.send_cmd("continue", Vec::new()).await?;
                    }
                    self.clock.paused = false;
                }
                ClockOp::Step { frames } => {
                    if !self.clock.paused {
                        if suspend_step {
                            self.send_cmd("scene:suspend_changed", vec![GodotVariant::Bool(true)])
                                .await?;
                            self.clock.paused = true;
                        } else {
                            return Ok(AdapterDispatch::Unsupported(
                                "Godot <4.4 remote-debug stepping ('next') requires paused script-debugger state; call 'clock pause' first".into(),
                            ));
                        }
                    }
                    for _ in 0..frames {
                        if suspend_step {
                            self.send_cmd("scene:next_frame", Vec::new()).await?;
                        } else {
                            self.send_cmd("next", Vec::new()).await?;
                        }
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
                    self.send_cmd(
                        "scene:speed_changed",
                        vec![GodotVariant::Float(f64::from(scale))],
                    )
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
                let bus = props.get("bus").and_then(Value::as_str).map(str::to_string);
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

fn godot_mouse_button(button: &str) -> (u8, u8) {
    match button.trim().to_ascii_lowercase().as_str() {
        "right" | "r" | "secondary" => (2u8, 2u8),
        "middle" | "m" | "wheel" => (3u8, 4u8),
        _ => (1u8, 1u8),
    }
}

fn encode_godot_prop_value(entity: Option<&WorldEntity>, key: &str, value: &Value) -> GodotVariant {
    if let Value::Array(items) = value
        && items.len() == 2
        && items.iter().all(Value::is_number)
    {
        let cached_is_vec2 = entity
            .and_then(|e| e.properties.get(key))
            .and_then(Value::as_array)
            .is_some_and(|a| a.len() == 2 && a.iter().all(Value::is_number));
        let key_is_vec2 = matches!(
            key,
            "position"
                | "global_position"
                | "size"
                | "scale"
                | "offset"
                | "velocity"
                | "pivot_offset"
                | "custom_minimum_size"
                | "gravity_direction"
        );
        if cached_is_vec2 || key_is_vec2 {
            return GodotVariant::Vector2(
                items[0].as_f64().unwrap_or(0.0) as f32,
                items[1].as_f64().unwrap_or(0.0) as f32,
            );
        }
    }
    GodotVariant::from_json(value)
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

fn read_project_viewport_size(target_path: &Path) -> (u32, u32) {
    let proj_file = if target_path.is_dir() {
        target_path.join("project.godot")
    } else if target_path.file_name().and_then(|n| n.to_str()) == Some("project.godot") {
        target_path.to_path_buf()
    } else {
        return (1152, 648);
    };
    let Ok(text) = std::fs::read_to_string(proj_file) else {
        return (1152, 648);
    };
    let mut width: Option<u32> = None;
    let mut height: Option<u32> = None;
    for line in text.lines() {
        let t = line.trim();
        if let Some(v) = t.strip_prefix("window/size/viewport_width=") {
            width = v.trim().parse::<u32>().ok().filter(|&n| n >= 64);
        } else if let Some(v) = t.strip_prefix("window/size/viewport_height=") {
            height = v.trim().parse::<u32>().ok().filter(|&n| n >= 64);
        }
    }
    (width.unwrap_or(1152), height.unwrap_or(648))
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn sample_entity(id: u64, name: &str, kind: &str) -> WorldEntity {
        WorldEntity {
            id,
            parent_id: None,
            name: name.into(),
            kind: kind.into(),
            path: format!("/root/{name}"),
            tags: Vec::new(),
            components: Vec::new(),
            active: true,
            transform: farsite_game_proto::Transform3D::default(),
            screen_rect: None,
            in_frustum: true,
            distance_to_camera: None,
            properties: BTreeMap::new(),
        }
    }

    #[test]
    fn encode_godot_prop_value_distinguishes_2d_and_3d_entities() {
        let node2d = sample_entity(1, "Player", "CharacterBody2D");
        let v2 =
            encode_godot_prop_value(Some(&node2d), "position", &serde_json::json!([12.0, 34.0]));
        assert!(
            matches!(v2, GodotVariant::Vector2(x, y) if (x - 12.0).abs() < 0.001 && (y - 34.0).abs() < 0.001)
        );

        let node3d = sample_entity(2, "Hero", "CharacterBody3D");
        let v3 = encode_godot_prop_value(
            Some(&node3d),
            "position",
            &serde_json::json!([1.0, 2.0, 3.0]),
        );
        assert!(
            matches!(v3, GodotVariant::Vector3(v) if (v.x - 1.0).abs() < 0.001 && (v.y - 2.0).abs() < 0.001 && (v.z - 3.0).abs() < 0.001)
        );
    }
}
