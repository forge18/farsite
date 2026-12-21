//! `UnrealAdapter`: static 7-area `EngineAdapter` for Unreal Engine 5.0 through current.
//!
//! Owns the built-in `RemoteControl` HTTP client (`-RCWebControlEnable`, port 30010) and
//! `SessionFrontend`/`MessageBus` UDP receiver at the top of the struct, delegating Slate
//! Accessibility (`Accessibility.Enable 1`), raw mouse/gamepad input, and live compositor
//! filmstrip capture to Core Providers via `AdapterDispatch::UseCoreDefault`.

use crate::client::{MessageBusUdpReceiver, RemoteControlClient, RemoteControlWsClient};
use crate::dialect::{
    UnrealDialect, UnrealVersion, buffer_kind_to_ue_target, debug_draw_to_ue_viewmode,
};
use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, AudioCapture, BufferCapture, EngineAdapter,
    EntityIdTable, FrameCapture, LogRingBuffer, RaycastHit,
};
use farsite_game_proto::{
    AudioSnapshot, AudioSourceState, BufferKind, CameraState, CapabilitySet, CapabilitySource,
    ClockOp, ClockState, DebugDrawMode, DiagnosticCode, EntityRef, GameDiagnostic, GameEngineKind,
    InputEvent, LaunchConfig, LogEntry, LogLevel, PerfMetrics, Quat, TargetInfo, Transform3D,
    UiActionOp, UiNode, UiState, Vec3, WorldEntity, decode_wav_to_f32,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use tokio::process::{Child, Command};

/// Engine adapter for Unreal Engine 5.0–current (PIE / Dev builds).
pub struct UnrealAdapter {
    rc: Option<RemoteControlClient>,
    ws: Option<RemoteControlWsClient>,
    udp: Option<MessageBusUdpReceiver>,
    child: Option<Child>,
    dialect: UnrealDialect,
    ids: EntityIdTable,
    logs: LogRingBuffer,
    screenshot_dir: Option<PathBuf>,
    saved_dir: Option<PathBuf>,
    log_file_path: Option<PathBuf>,
    log_file_offset: u64,
    current_viewmode: String,
    audio_analyzing: bool,
    audio_muted: bool,
    audio_seq: u64,
    world_context: Option<String>,
    target: Option<TargetInfo>,
    scene_name: String,
    scene_epoch: u64,
    clock: ClockState,
    entities: Vec<WorldEntity>,
    ui_nodes: Vec<UiNode>,
    camera: Option<CameraState>,
    perf: PerfMetrics,
}

impl Default for UnrealAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl UnrealAdapter {
    pub fn new() -> Self {
        Self {
            rc: None,
            ws: None,
            udp: None,
            child: None,
            dialect: UnrealDialect::default(),
            ids: EntityIdTable::new(),
            logs: LogRingBuffer::default(),
            screenshot_dir: None,
            saved_dir: None,
            log_file_path: None,
            log_file_offset: 0,
            current_viewmode: "lit".into(),
            audio_analyzing: false,
            audio_muted: false,
            audio_seq: 0,
            world_context: None,
            target: None,
            scene_name: "PersistentLevel".into(),
            scene_epoch: 1,
            clock: ClockState {
                tick: 1,
                ..ClockState::default()
            },
            entities: Vec::new(),
            ui_nodes: Vec::new(),
            camera: None,
            perf: PerfMetrics::default(),
        }
    }

    pub fn with_version(mut self, version: UnrealVersion) -> Self {
        self.dialect = UnrealDialect::for_version(version);
        self
    }

    pub fn with_screenshot_dir(mut self, dir: PathBuf) -> Self {
        self.screenshot_dir = Some(dir);
        self
    }

    pub fn dialect(&self) -> &UnrealDialect {
        &self.dialect
    }

    /// Attach a local UDP `MessageBus` receiver bound to `addr` (e.g. `"127.0.0.1:0"`).
    pub async fn bind_message_bus(&mut self, addr: &str) -> Result<String, GameDiagnostic> {
        let rx = MessageBusUdpReceiver::bind(addr)
            .await
            .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
        let bound = rx.local_addr().to_string();
        self.udp = Some(rx);
        Ok(bound)
    }

    /// Join Unreal's standard `UdpMessaging` multicast group (`230.0.0.1:6666`).
    pub async fn bind_message_bus_multicast(&mut self) -> Result<String, GameDiagnostic> {
        let rx = MessageBusUdpReceiver::bind_multicast(
            crate::client::UE_MESSAGE_BUS_MULTICAST_ADDR,
            crate::client::UE_MESSAGE_BUS_MULTICAST_PORT,
        )
        .await
        .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
        let bound = rx.local_addr().to_string();
        self.udp = Some(rx);
        Ok(bound)
    }

    fn world_context_or_default(&self) -> &str {
        self.world_context
            .as_deref()
            .unwrap_or("/Engine/Transient.World_0")
    }

    /// Connect to an Unreal `RemoteControl` or PixelStreaming WebSocket (`ws://host:30020`).
    pub async fn connect_ws(&mut self, ws_url: &str) -> Result<(), GameDiagnostic> {
        let ws = RemoteControlWsClient::connect(ws_url)
            .await
            .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
        self.ws = Some(ws);
        Ok(())
    }

    /// Await up to `timeout` for at least one UDP `MessageBus` telemetry datagram and drain it.
    pub async fn wait_message_bus(&mut self, timeout: std::time::Duration) {
        if let Some(ref udp) = self.udp {
            udp.recv_and_drain_into(&mut self.logs, &mut self.perf, timeout)
                .await;
        }
    }

    fn require_rc(&self) -> Result<RemoteControlClient, GameDiagnostic> {
        self.rc.clone().ok_or_else(|| {
            diag(
                DiagnosticCode::Detached,
                "UnrealAdapter is not attached to a RemoteControl HTTP endpoint",
            )
        })
    }

    fn resolve_object_path(&self, raw: &str) -> Result<String, GameDiagnostic> {
        if let Ok(eref) = raw.parse::<EntityRef>() {
            return self
                .ids
                .resolve(eref.entity_id)
                .map(str::to_string)
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        format!("unknown Unreal entity ref {eref}"),
                    )
                });
        }
        Ok(raw.to_string())
    }

    fn find_player_controller_path(&self) -> Option<String> {
        self.entities
            .iter()
            .find(|e| {
                e.kind.contains("PlayerController")
                    || e.path.contains("PlayerController")
                    || e.name.contains("PlayerController")
            })
            .map(|e| e.path.clone())
    }

    fn parse_world_payload(&mut self, payload: &Value) {
        if let Some(level) = payload
            .get("level")
            .or_else(|| payload.get("MapName"))
            .and_then(Value::as_str)
        {
            if level != self.scene_name && !self.entities.is_empty() {
                self.scene_epoch += 1;
            }
            self.scene_name = level.to_string();
        }
        if let Some(paused) = payload.get("paused").and_then(Value::as_bool) {
            self.clock.paused = paused;
        }
        if let Some(ts) = payload.get("time_scale").and_then(Value::as_f64) {
            self.clock.time_scale = ts as f32;
        }
        if let Some(actors) = payload
            .get("OutActors")
            .or_else(|| payload.get("actors"))
            .or_else(|| payload.get("ReturnValue"))
            .and_then(Value::as_array)
        {
            let prev_props: std::collections::HashMap<u64, BTreeMap<String, Value>> = self
                .entities
                .iter()
                .filter(|e| e.properties.len() > 1)
                .map(|e| (e.id, e.properties.clone()))
                .collect();
            let mut parsed = Vec::with_capacity(actors.len());
            for actor in actors {
                if let Some(mut entity) = self.parse_actor(actor) {
                    if let Some(old) = prev_props.get(&entity.id) {
                        for (k, v) in old {
                            entity.properties.entry(k.clone()).or_insert_with(|| v.clone());
                        }
                    }
                    if self.world_context.is_none()
                        && let Some((world_prefix, _)) = entity.path.split_once(':')
                    {
                        self.world_context = Some(world_prefix.to_string());
                    }
                    parsed.push(entity);
                }
            }
            self.entities = parsed;
        }
        if let Some(cam) = payload.get("camera") {
            self.camera = parse_camera(cam);
        }
    }

    fn parse_actor(&mut self, actor: &Value) -> Option<WorldEntity> {
        if let Some(path) = actor.as_str() {
            let id = self.ids.intern(path);
            let name = path.rsplit('.').next().unwrap_or(path).to_string();
            let kind = infer_ue_actor_class(&name);
            let mut properties = BTreeMap::new();
            properties.insert("object_path".into(), Value::String(path.to_string()));
            return Some(WorldEntity {
                id,
                parent_id: None,
                name,
                kind: kind.clone(),
                path: path.to_string(),
                tags: Vec::new(),
                components: vec![kind],
                active: true,
                transform: Transform3D::default(),
                screen_rect: None,
                in_frustum: true,
                distance_to_camera: None,
                properties,
            });
        }
        let path = actor
            .get("path")
            .or_else(|| actor.get("objectPath"))
            .and_then(Value::as_str)?;
        let id = self.ids.intern(path);
        let name = actor
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(path))
            .to_string();
        let kind = actor
            .get("class")
            .or_else(|| actor.get("kind"))
            .and_then(Value::as_str)
            .unwrap_or("AActor")
            .to_string();
        let pos = parse_vec3(actor.get("location").or_else(|| actor.get("position")));
        let mut properties = BTreeMap::new();
        properties.insert("object_path".into(), Value::String(path.to_string()));
        if let Some(obj) = actor.get("properties").and_then(Value::as_object) {
            for (k, v) in obj {
                properties.insert(k.clone(), v.clone());
            }
        }
        let tags = actor
            .get("tags")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let components = actor
            .get("components")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| vec![kind.clone()]);

        Some(WorldEntity {
            id,
            parent_id: None,
            name,
            kind,
            path: path.to_string(),
            tags,
            components,
            active: actor.get("active").and_then(Value::as_bool).unwrap_or(true),
            transform: Transform3D {
                position: pos,
                ..Transform3D::default()
            },
            screen_rect: None,
            in_frustum: actor.get("in_frustum").and_then(Value::as_bool).unwrap_or(true),
            distance_to_camera: actor
                .get("distance")
                .and_then(Value::as_f64)
                .map(|d| d as f32),
            properties,
        })
    }

    fn collect_pngs(&self, prefix: Option<&str>) -> Vec<(std::time::SystemTime, PathBuf)> {
        let Some(dir) = self.screenshot_dir.as_ref() else {
            return Vec::new();
        };
        let mut dirs = vec![dir.clone()];
        if let Ok(entries) = std::fs::read_dir(dir) {
            for e in entries.flatten() {
                let p = e.path();
                if p.is_dir() {
                    dirs.push(p);
                }
            }
        }
        let mut pngs = Vec::new();
        for d in dirs {
            let Ok(entries) = std::fs::read_dir(&d) else {
                continue;
            };
            for e in entries.flatten() {
                let p = e.path();
                let is_png = p
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("png"));
                if !is_png {
                    continue;
                }
                if let Some(pre) = prefix {
                    let matched = p
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.to_ascii_lowercase().contains(&pre.to_ascii_lowercase()));
                    if !matched {
                        continue;
                    }
                }
                let mtime = std::fs::metadata(&p)
                    .and_then(|m| m.modified())
                    .unwrap_or(std::time::UNIX_EPOCH);
                pngs.push((mtime, p));
            }
        }
        pngs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        pngs
    }
}

impl EngineAdapter for UnrealAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        GameEngineKind::Unreal
    }

    fn capabilities(&self) -> CapabilitySet {
        CapabilitySet {
            lifecycle: CapabilitySource::EngineNative,
            scene: CapabilitySource::EngineNative,
            ui: if self.ui_nodes.is_empty() {
                CapabilitySource::CoreDefault
            } else {
                CapabilitySource::EngineNative
            },
            input: if self.dialect.enhanced_input_console {
                CapabilitySource::EngineNative
            } else {
                CapabilitySource::CoreDefault
            },
            renderer: if self.ws.is_some() || self.screenshot_dir.is_some() {
                CapabilitySource::EngineNative
            } else {
                CapabilitySource::CoreDefault
            },
            clock: CapabilitySource::EngineNative,
            telemetry: CapabilitySource::EngineNative,
            deep_buffers: self.dialect.supports_buffer_vis,
            invoke: true,
            single_step: false,
        }
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        let port = self.dialect.default_rc_port;
        let info_path = self.dialect.info_path;
        Box::pin(async move {
            let mut out = Vec::new();
            let probe = RemoteControlClient::new(&format!("127.0.0.1:{port}"));
            if let Ok(info) = probe.info(info_path).await {
                let title = info
                    .get("ProjectName")
                    .and_then(Value::as_str)
                    .unwrap_or("Unreal RemoteControl")
                    .to_string();
                out.push(TargetInfo {
                    id: format!("http://127.0.0.1:{port}"),
                    engine: GameEngineKind::Unreal,
                    title,
                    pid: info.get("PID").and_then(Value::as_u64).map(|p| p as u32),
                    endpoint: Some(format!("http://127.0.0.1:{port}")),
                });
            }
            if let Some(bin) = discover_unreal_binary() {
                out.push(TargetInfo {
                    id: bin.display().to_string(),
                    engine: GameEngineKind::Unreal,
                    title: format!("UnrealEditor ({})", bin.display()),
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
            let is_uproject = target_p
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("uproject"));
            let mut cmd = if target_p.is_file() && !is_uproject {
                Command::new(target_p)
            } else {
                let bin = discover_unreal_binary().ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        "UnrealEditor binary not found; set UE_EDITOR_BIN or attach to a running -RCWebControlEnable target",
                    )
                })?;
                let mut c = Command::new(&bin);
                if !config.target_path.is_empty() {
                    c.arg(&config.target_path);
                }
                c.arg("-game");
                c
            };
            cmd.args([
                "-RCWebControlEnable",
                "-RCWebInterfaceEnable",
                "-Messaging",
                "-NoCrashDialog",
            ]);
            if config.enable_accessibility {
                cmd.arg(format!("-ExecCmds={}", self.dialect.slate_a11y_cmd));
            }
            cmd.args(&config.args);
            let mut child = cmd
                .spawn()
                .map_err(|e| diag(DiagnosticCode::EngineError, format!("spawn Unreal: {e}")))?;
            let pid = child.id();
            let endpoint = format!("http://127.0.0.1:{}", self.dialect.default_rc_port);
            let probe = RemoteControlClient::new(&endpoint);

            // Wait up to 90s for RemoteControl HTTP to come online while monitoring child exit.
            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(90);
            let mut ready = false;
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(diag(
                        DiagnosticCode::EngineError,
                        format!("Unreal process exited before RemoteControl started (status={status})"),
                    ));
                }
                if probe.info(self.dialect.info_path).await.is_ok() {
                    ready = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            }
            if !ready {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(diag(
                    DiagnosticCode::Timeout,
                    format!("Unreal RemoteControl did not respond at {endpoint} within 90s"),
                ));
            }

            self.child = Some(child);
            let mut info = self.attach_http_endpoint(&endpoint).await?;
            if info.pid.is_none() {
                info.pid = pid;
            }
            if !config.target_path.is_empty() && info.title == "Unreal PIE" {
                info.title = config.target_path;
            }
            self.target = Some(info.clone());
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move { self.attach_http_endpoint(&raw).await })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            self.rc = None;
            self.ws = None;
            self.udp = None;
            if let Some(mut child) = self.child.take() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            self.target = None;
            self.world_context = None;
            self.saved_dir = None;
            self.screenshot_dir = None;
            self.log_file_path = None;
            self.log_file_offset = 0;
            self.current_viewmode = "lit".into();
            self.audio_analyzing = false;
            self.audio_muted = false;
            self.entities.clear();
            self.ui_nodes.clear();
            self.camera = None;
            self.perf = PerfMetrics::default();
            self.clock = ClockState {
                tick: 1,
                ..ClockState::default()
            };
            Ok(())
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            if let Some(ref udp) = self.udp {
                udp.drain_into(&mut self.logs, &mut self.perf);
            }
            if let Some(ref mut ws) = self.ws {
                ws.drain_events(&mut self.logs, &mut self.perf).await;
            }
            let Some(rc) = self.rc.clone() else {
                return Ok(AdapterDispatch::Handled(()));
            };
            let world_ctx = self.world_context_or_default().to_string();
            let get_actors_params = json!({
                "WorldContextObject": world_ctx,
                "ActorClass": "/Script/Engine.Actor",
            });
            let mut cam_mgr_path: Option<String> = None;
            let world_payload = if let Some(batch_path) = self.dialect.batch_path {
                let batch = rc
                    .batch(
                        batch_path,
                        vec![
                            json!({
                                "RequestId": 1,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/Engine.Default__GameplayStatics",
                                    "functionName": "GetAllActorsOfClass",
                                    "parameters": get_actors_params
                                }
                            }),
                            json!({
                                "RequestId": 2,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/Engine.Default__GameplayStatics",
                                    "functionName": "GetCurrentLevelName",
                                    "parameters": {
                                        "WorldContextObject": world_ctx,
                                        "bRemovePrefixString": true
                                    }
                                }
                            }),
                            json!({
                                "RequestId": 3,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/UMG.Default__WidgetBlueprintLibrary",
                                    "functionName": "GetAllWidgetsOfClass",
                                    "parameters": {
                                        "WorldContextObject": world_ctx,
                                        "WidgetClass": "/Script/UMG.UserWidget",
                                        "TopLevelOnly": false
                                    }
                                }
                            }),
                            json!({
                                "RequestId": 4,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/Engine.Default__GameplayStatics",
                                    "functionName": "IsGamePaused",
                                    "parameters": { "WorldContextObject": world_ctx }
                                }
                            }),
                            json!({
                                "RequestId": 5,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/Engine.Default__GameplayStatics",
                                    "functionName": "GetGlobalTimeDilation",
                                    "parameters": { "WorldContextObject": world_ctx }
                                }
                            }),
                            json!({
                                "RequestId": 6,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/Engine.Default__GameplayStatics",
                                    "functionName": "GetTimeSeconds",
                                    "parameters": { "WorldContextObject": world_ctx }
                                }
                            }),
                            json!({
                                "RequestId": 7,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/Engine.Default__GameplayStatics",
                                    "functionName": "GetWorldDeltaSeconds",
                                    "parameters": { "WorldContextObject": world_ctx }
                                }
                            }),
                            json!({
                                "RequestId": 8,
                                "URL": self.dialect.call_path,
                                "Verb": "PUT",
                                "Body": {
                                    "objectPath": "/Script/Engine.Default__GameplayStatics",
                                    "functionName": "GetPlayerCameraManager",
                                    "parameters": {
                                        "WorldContextObject": world_ctx,
                                        "PlayerIndex": 0
                                    }
                                }
                            }),
                        ],
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
                if let Some(responses) = batch.get("Responses").and_then(Value::as_array) {
                    let ok_body = |req_id: i64| -> Option<&Value> {
                        let r = responses
                            .iter()
                            .find(|r| r.get("RequestId").and_then(Value::as_i64) == Some(req_id))?;
                        let code = r.get("ResponseCode").and_then(Value::as_u64).unwrap_or(0);
                        if (200..300).contains(&code) {
                            r.get("ResponseBody")
                        } else {
                            None
                        }
                    };
                    if let Some(lvl) = ok_body(2)
                        .and_then(|b| b.get("ReturnValue"))
                        .and_then(Value::as_str)
                        && !lvl.is_empty()
                    {
                        if lvl != self.scene_name && !self.entities.is_empty() {
                            self.scene_epoch += 1;
                        }
                        self.scene_name = lvl.to_string();
                    }
                    if let Some(widgets) = ok_body(3)
                        .and_then(|b| b.get("FoundWidgets"))
                        .and_then(Value::as_array)
                    {
                        self.ui_nodes = widgets
                            .iter()
                            .filter_map(|w| w.as_str())
                            .map(|wpath| {
                                let id = self.ids.intern(wpath);
                                let name = wpath.rsplit('.').next().unwrap_or(wpath).to_string();
                                let role = infer_umg_role(&name);
                                let actions = match role {
                                    "textbox" => vec!["focus".into(), "set_value".into()],
                                    "button" | "checkbox" => vec!["click".into(), "focus".into()],
                                    _ => vec!["focus".into()],
                                };
                                UiNode {
                                    id,
                                    parent_id: None,
                                    role: role.to_string(),
                                    name: Some(name),
                                    value: None,
                                    rect: None,
                                    states: vec![UiState::Visible, UiState::Enabled],
                                    actions,
                                }
                            })
                            .collect();
                    }
                    if let Some(paused) = ok_body(4)
                        .and_then(|b| b.get("ReturnValue"))
                        .and_then(Value::as_bool)
                    {
                        self.clock.paused = paused;
                    }
                    if let Some(ts) = ok_body(5)
                        .and_then(|b| b.get("ReturnValue"))
                        .and_then(Value::as_f64)
                    {
                        self.clock.time_scale = ts as f32;
                    }
                    if let Some(sim_s) = ok_body(6)
                        .and_then(|b| b.get("ReturnValue"))
                        .and_then(Value::as_f64)
                    {
                        self.clock.sim_time_secs = sim_s;
                        self.clock.tick = self.clock.tick.saturating_add(1);
                    }
                    if let Some(dt_s) = ok_body(7)
                        .and_then(|b| b.get("ReturnValue"))
                        .and_then(Value::as_f64)
                        && dt_s > 0.0
                        && dt_s.is_finite()
                    {
                        let ms = (dt_s * 1000.0) as f32;
                        self.perf.frame_time_ms = Some(ms);
                        self.perf.fps = Some(1000.0 / ms);
                    }
                    if let Some(cm) = ok_body(8)
                        .and_then(|b| b.get("ReturnValue"))
                        .and_then(Value::as_str)
                        && (cm.contains('/') || cm.contains('.'))
                    {
                        cam_mgr_path = Some(cm.to_string());
                    }
                    if let Some(first) = responses.first() {
                        let code = first
                            .get("ResponseCode")
                            .and_then(Value::as_u64)
                            .unwrap_or(200);
                        if !(200..300).contains(&code) {
                            return Err(diag(
                                DiagnosticCode::EngineError,
                                format!(
                                    "UE RemoteControl batch sub-request failed with HTTP {code}: {}",
                                    first.get("ResponseBody").unwrap_or(first)
                                ),
                            ));
                        }
                        first.get("ResponseBody").cloned().unwrap_or(batch)
                    } else {
                        batch
                    }
                } else {
                    batch
                }
            } else {
                // UE 5.0 sequential fallback (no `/remote/batch`).
                let actors = rc
                    .call_function(
                        self.dialect.call_path,
                        "/Script/Engine.Default__GameplayStatics",
                        "GetAllActorsOfClass",
                        get_actors_params,
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
                if let Ok(lvl_v) = rc
                    .call_function(
                        self.dialect.call_path,
                        "/Script/Engine.Default__GameplayStatics",
                        "GetCurrentLevelName",
                        json!({ "WorldContextObject": world_ctx, "bRemovePrefixString": true }),
                    )
                    .await
                    && let Some(lvl) = lvl_v.get("ReturnValue").and_then(Value::as_str)
                    && !lvl.is_empty()
                {
                    if lvl != self.scene_name && !self.entities.is_empty() {
                        self.scene_epoch += 1;
                    }
                    self.scene_name = lvl.to_string();
                }
                if let Ok(cm_v) = rc
                    .call_function(
                        self.dialect.call_path,
                        "/Script/Engine.Default__GameplayStatics",
                        "GetPlayerCameraManager",
                        json!({ "WorldContextObject": world_ctx, "PlayerIndex": 0 }),
                    )
                    .await
                    && let Some(cm) = cm_v.get("ReturnValue").and_then(Value::as_str)
                    && (cm.contains('/') || cm.contains('.'))
                {
                    cam_mgr_path = Some(cm.to_string());
                }
                actors
            };
            self.parse_world_payload(&world_payload);

            // Hydrate live camera transform & FOV from APlayerCameraManager.
            if let Some(cm_path) = cam_mgr_path {
                self.hydrate_camera(&rc, &cm_path).await;
            }
            // Hydrate actor world locations in a single batch (capped at 48 actors).
            if let Some(batch_path) = self.dialect.batch_path {
                self.hydrate_actor_locations(&rc, batch_path).await;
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

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        let nodes = self.ui_nodes.clone();
        Box::pin(async move {
            if nodes.is_empty() {
                Ok(AdapterDispatch::UseCoreDefault)
            } else {
                Ok(AdapterDispatch::Handled(nodes))
            }
        })
    }

    fn ui_action(
        &mut self,
        ui_id: u64,
        op: &UiActionOp,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let op = op.clone();
        Box::pin(async move {
            if !self.ui_nodes.iter().any(|n| n.id == ui_id) {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            let Some(path) = self.ids.resolve(ui_id).map(str::to_string) else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            let rc = self.require_rc()?;
            match op {
                UiActionOp::Focus => {
                    let _ = rc
                        .call_function(self.dialect.call_path, &path, "SetKeyboardFocus", json!({}))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                }
                UiActionOp::SetValue { value } => {
                    if rc
                        .call_function(
                            self.dialect.call_path,
                            &path,
                            "SetText",
                            json!({ "InText": value }),
                        )
                        .await
                        .is_err()
                    {
                        if let Ok(num) = value.trim().parse::<f32>() {
                            let _ = rc
                                .call_function(
                                    self.dialect.call_path,
                                    &path,
                                    "SetValue",
                                    json!({ "InValue": num }),
                                )
                                .await
                                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                        } else if matches!(
                            value.trim().to_ascii_lowercase().as_str(),
                            "true" | "false" | "1" | "0"
                        ) {
                            let checked = matches!(
                                value.trim().to_ascii_lowercase().as_str(),
                                "true" | "1"
                            );
                            let _ = rc
                                .call_function(
                                    self.dialect.call_path,
                                    &path,
                                    "SetIsChecked",
                                    json!({ "InIsChecked": checked }),
                                )
                                .await
                                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                        } else {
                            return Err(diag(
                                DiagnosticCode::EngineError,
                                format!("UMG widget '{path}' rejected SetText/SetValue/SetIsChecked"),
                            ));
                        }
                    }
                }
                UiActionOp::Click => {
                    // Stock UE5 UMG `UButton` does not expose a generic BlueprintCallable Click
                    // trigger without Slate events; delegate to Core OS Accessibility/pointer click.
                    return Ok(AdapterDispatch::UseCoreDefault);
                }
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        let cam = self.camera.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(cam)) })
    }

    fn raycast(&mut self, x: f32, y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context_or_default().to_string();
            let mut pc_path = self.find_player_controller_path();
            if pc_path.is_none()
                && let Ok(pc_resp) = rc
                    .call_function(
                        self.dialect.call_path,
                        "/Script/Engine.Default__GameplayStatics",
                        "GetPlayerController",
                        json!({ "WorldContextObject": wc, "PlayerIndex": 0 }),
                    )
                    .await
                && let Some(p) = pc_resp.get("ReturnValue").and_then(Value::as_str)
                && (p.contains('/') || p.contains('.'))
            {
                pc_path = Some(p.to_string());
            }
            let Some(pc_path) = pc_path else {
                return Ok(AdapterDispatch::Unsupported(
                    "Unreal raycast requires an active APlayerController in the scene".into(),
                ));
            };

            // Verified UE5 BlueprintCallable chain: DeprojectScreenPositionToWorld -> LineTraceSingle.
            let deproj = rc
                .call_function(
                    self.dialect.call_path,
                    &pc_path,
                    "DeprojectScreenPositionToWorld",
                    json!({ "ScreenX": x, "ScreenY": y }),
                )
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            let start = parse_vec3(deproj.get("WorldLocation"));
            let dir = parse_vec3(deproj.get("WorldDirection"));
            let end = Vec3 {
                x: start.x + dir.x * 100_000.0,
                y: start.y + dir.y * 100_000.0,
                z: start.z + dir.z * 100_000.0,
            };
            let res = rc
                .call_function(
                    self.dialect.call_path,
                    "/Script/Engine.Default__KismetSystemLibrary",
                    "LineTraceSingle",
                    json!({
                        "WorldContextObject": wc,
                        "Start": { "X": start.x, "Y": start.y, "Z": start.z },
                        "End": { "X": end.x, "Y": end.y, "Z": end.z },
                        "TraceChannel": "TraceTypeQuery1",
                        "bTraceComplex": false,
                        "ActorsToIgnore": [],
                        "DrawDebugType": "None",
                        "bIgnoreSelf": true,
                    }),
                )
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;

            let mut hits = Vec::new();
            if let Some(hit) = res.get("OutHit").or_else(|| res.get("HitResult"))
                && let Some(actor_path) = hit
                    .get("HitObjectHandle")
                    .and_then(|h| h.get("Actor"))
                    .or_else(|| hit.get("Actor"))
                    .and_then(Value::as_str)
                && !actor_path.is_empty()
                && actor_path != "None"
            {
                let id = self.ids.intern(actor_path);
                let name = actor_path
                    .rsplit('.')
                    .next()
                    .unwrap_or(actor_path)
                    .to_string();
                let distance = hit
                    .get("Distance")
                    .and_then(Value::as_f64)
                    .map(|d| d as f32);
                hits.push(RaycastHit {
                    entity_id: id,
                    name,
                    distance,
                });
            }
            Ok(AdapterDispatch::Handled(hits))
        })
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        Box::pin(async move {
            let rc = self.require_rc()?;
            let Some(path) = self.ids.resolve(entity_id).map(str::to_string) else {
                return Err(diag(
                    DiagnosticCode::Detached,
                    format!("Unreal entity {entity_id} not found in EntityIdTable"),
                ));
            };
            let val = rc
                .get_property(self.dialect.property_path, &path, None)
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            let mut props = BTreeMap::new();
            if let Some(obj) = val.as_object() {
                for (k, v) in obj {
                    props.insert(k.clone(), v.clone());
                }
            }
            if let Some(e) = self.entities.iter_mut().find(|e| e.id == entity_id) {
                for (k, v) in &props {
                    e.properties.insert(k.clone(), v.clone());
                }
            }
            Ok(AdapterDispatch::Handled(props))
        })
    }

    fn set_prop(
        &mut self,
        entity_id: u64,
        key: &str,
        value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let key = key.to_string();
        Box::pin(async move {
            let rc = self.require_rc()?;
            let Some(path) = self.ids.resolve(entity_id).map(str::to_string) else {
                return Err(diag(
                    DiagnosticCode::Detached,
                    format!("Unreal entity {entity_id} not found in EntityIdTable"),
                ));
            };
            let _ = rc
                .set_property(self.dialect.property_path, &path, &key, value.clone())
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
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
            let rc = self.require_rc()?;
            let mut out = BTreeMap::new();
            let mut seen = std::collections::HashSet::new();
            for entity_id in ids {
                if !seen.insert(entity_id) {
                    continue;
                }
                let Some(path) = self.ids.resolve(entity_id).map(str::to_string) else {
                    continue;
                };
                if let Ok(val) = rc
                    .get_property(self.dialect.property_path, &path, None)
                    .await
                    && let Some(obj) = val.as_object()
                {
                    let mut props = BTreeMap::new();
                    for (k, v) in obj {
                        props.insert(k.clone(), v.clone());
                    }
                    if let Some(e) = self.entities.iter_mut().find(|e| e.id == entity_id) {
                        for (k, v) in &props {
                            e.properties.insert(k.clone(), v.clone());
                        }
                    }
                    out.insert(entity_id, props);
                }
            }
            Ok(AdapterDispatch::Handled(out))
        })
    }

    fn invoke(
        &mut self,
        target: &str,
        method: &str,
        args: &[Value],
    ) -> AdapterFuture<'_, AdapterResult<Value>> {
        let target = target.to_string();
        let method = method.to_string();
        let args = args.to_vec();
        Box::pin(async move {
            let rc = self.require_rc()?;
            let obj_path = self.resolve_object_path(&target)?;
            let params = if args.is_empty() {
                Value::Object(Map::new())
            } else if args.len() == 1 && args[0].is_object() {
                args[0].clone()
            } else {
                return Err(diag(
                    DiagnosticCode::InvalidQuery,
                    "Unreal RemoteControl /remote/object/call requires a named JSON parameter object (e.g. '{\"ParamName\": value}')",
                ));
            };
            let result = rc
                .call_function(self.dialect.call_path, &obj_path, &method, params)
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            Ok(AdapterDispatch::Handled(result))
        })
    }

    fn send_input(&mut self, event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        let event = event.clone();
        Box::pin(async move {
            if !self.dialect.enhanced_input_console {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            match event {
                InputEvent::KeyPress { key, duration_ms } => {
                    let fkey = ue_fkey_name(&key);
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.+key {fkey}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                        tokio::time::sleep(std::time::Duration::from_millis(ms.min(5_000))).await;
                    }
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.-key {fkey}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::KeyDown { key } => {
                    let fkey = ue_fkey_name(&key);
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.+key {fkey}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::KeyUp { key } => {
                    let fkey = ue_fkey_name(&key);
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.-key {fkey}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::TextType { text } => {
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    for ch in text.chars() {
                        let fkey = ue_fkey_name(&ch.to_string());
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.+key {fkey}"),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.-key {fkey}"),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::KeyChord { keys, duration_ms } => {
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    let mapped: Vec<String> = keys.iter().map(|k| ue_fkey_name(k)).collect();
                    for k in &mapped {
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.+key {k}"),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    }
                    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                        tokio::time::sleep(std::time::Duration::from_millis(ms.min(5_000))).await;
                    }
                    for k in mapped.iter().rev() {
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.-key {k}"),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::MouseClick { x, y, button } => {
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    if let Some(pc) = self.find_player_controller_path() {
                        let _ = rc
                            .call_function(
                                self.dialect.call_path,
                                &pc,
                                "SetMouseLocation",
                                json!({ "X": x.round() as i32, "Y": y.round() as i32 }),
                            )
                            .await;
                    }
                    let ue_btn = ue_mouse_button_fkey(&button);
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.+key {ue_btn}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.-key {ue_btn}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::MouseMove { x, y } => {
                    let rc = self.require_rc()?;
                    let Some(pc) = self.find_player_controller_path() else {
                        return Ok(AdapterDispatch::UseCoreDefault);
                    };
                    let _ = rc
                        .call_function(
                            self.dialect.call_path,
                            &pc,
                            "SetMouseLocation",
                            json!({ "X": x.round() as i32, "Y": y.round() as i32 }),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::MouseDrag {
                    from_x,
                    from_y,
                    to_x,
                    to_y,
                    button,
                    duration_ms,
                } => {
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    let Some(pc) = self.find_player_controller_path() else {
                        return Ok(AdapterDispatch::UseCoreDefault);
                    };
                    let ue_btn = ue_mouse_button_fkey(&button);
                    let _ = rc
                        .call_function(
                            self.dialect.call_path,
                            &pc,
                            "SetMouseLocation",
                            json!({ "X": from_x.round() as i32, "Y": from_y.round() as i32 }),
                        )
                        .await;
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.+key {ue_btn}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    let dur = duration_ms.unwrap_or(80).clamp(16, 5_000);
                    let n = ((dur / 16) as u32).clamp(2, 60);
                    let step_ms = dur / u64::from(n);
                    for i in 1..=n {
                        let t = i as f32 / n as f32;
                        let nx = from_x + (to_x - from_x) * t;
                        let ny = from_y + (to_y - from_y) * t;
                        let _ = rc
                            .call_function(
                                self.dialect.call_path,
                                &pc,
                                "SetMouseLocation",
                                json!({ "X": nx.round() as i32, "Y": ny.round() as i32 }),
                            )
                            .await;
                        if step_ms > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(step_ms)).await;
                        }
                    }
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.-key {ue_btn}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::MouseScroll { dx: _, dy, x, y } => {
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    if let (Some(px), Some(py), Some(pc)) =
                        (x, y, self.find_player_controller_path())
                    {
                        let _ = rc
                            .call_function(
                                self.dialect.call_path,
                                &pc,
                                "SetMouseLocation",
                                json!({ "X": px.round() as i32, "Y": py.round() as i32 }),
                            )
                            .await;
                    }
                    if dy.abs() > f32::EPSILON {
                        let ue_key = if dy > 0.0 {
                            "MouseScrollUp"
                        } else {
                            "MouseScrollDown"
                        };
                        let count = dy.abs().round().clamp(1.0, 20.0) as u32;
                        for _ in 0..count {
                            let _ = rc
                                .exec_console_with_world(
                                    self.dialect.call_path,
                                    wc.as_deref(),
                                    &format!("Input.+key {ue_key}"),
                                )
                                .await
                                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                            let _ = rc
                                .exec_console_with_world(
                                    self.dialect.call_path,
                                    wc.as_deref(),
                                    &format!("Input.-key {ue_key}"),
                                )
                                .await
                                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                        }
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::MouseDelta { dx, dy } => {
                    let rc = self.require_rc()?;
                    let Some(pc) = self.find_player_controller_path() else {
                        return Ok(AdapterDispatch::UseCoreDefault);
                    };
                    if dx.abs() > f32::EPSILON {
                        let _ = rc
                            .call_function(
                                self.dialect.call_path,
                                &pc,
                                "AddYawInput",
                                json!({ "Val": dx * 0.1 }),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    }
                    if dy.abs() > f32::EPSILON {
                        let _ = rc
                            .call_function(
                                self.dialect.call_path,
                                &pc,
                                "AddPitchInput",
                                json!({ "Val": dy * 0.1 }),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::GamepadButton {
                    button,
                    duration_ms,
                } => {
                    let Some(ue_key) = gamepad_button_to_ue_fkey(&button) else {
                        return Err(diag(
                            DiagnosticCode::InvalidQuery,
                            format!("unknown gamepad button '{button}'"),
                        ));
                    };
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.+key {ue_key}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                        tokio::time::sleep(std::time::Duration::from_millis(ms.min(5_000))).await;
                    }
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            wc.as_deref(),
                            &format!("Input.-key {ue_key}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::GamepadAxis {
                    axis,
                    value,
                    duration_ms,
                } => {
                    let Some(ue_key) = gamepad_axis_to_ue_fkey(&axis, value) else {
                        return Ok(AdapterDispatch::UseCoreDefault);
                    };
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    if value.abs() > 0.1 {
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.+key {ue_key}"),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                        if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                            tokio::time::sleep(std::time::Duration::from_millis(ms.min(5_000)))
                                .await;
                            let _ = rc
                                .exec_console_with_world(
                                    self.dialect.call_path,
                                    wc.as_deref(),
                                    &format!("Input.-key {ue_key}"),
                                )
                                .await;
                        }
                    } else {
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.-key {ue_key}"),
                            )
                            .await;
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
                InputEvent::GamepadState {
                    axes,
                    buttons,
                    duration_ms,
                } => {
                    let rc = self.require_rc()?;
                    let wc = self.world_context.clone();
                    let mut held_keys: Vec<&'static str> = Vec::new();
                    for (axis, value) in &axes {
                        if value.abs() > 0.1
                            && let Some(ue_key) = gamepad_axis_to_ue_fkey(axis, *value)
                        {
                            let _ = rc
                                .exec_console_with_world(
                                    self.dialect.call_path,
                                    wc.as_deref(),
                                    &format!("Input.+key {ue_key}"),
                                )
                                .await
                                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                            held_keys.push(ue_key);
                        }
                    }
                    for button in &buttons {
                        let Some(ue_key) = gamepad_button_to_ue_fkey(button) else {
                            return Err(diag(
                                DiagnosticCode::InvalidQuery,
                                format!("unknown gamepad button '{button}'"),
                            ));
                        };
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.+key {ue_key}"),
                            )
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                        held_keys.push(ue_key);
                    }
                    let ms = duration_ms.unwrap_or(50).min(5_000);
                    if ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
                    }
                    for ue_key in held_keys {
                        let _ = rc
                            .exec_console_with_world(
                                self.dialect.call_path,
                                wc.as_deref(),
                                &format!("Input.-key {ue_key}"),
                            )
                            .await;
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
            }
        })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        Box::pin(async move {
            if let Some(ref mut ws) = self.ws {
                ws.drain_events(&mut self.logs, &mut self.perf).await;
                if let Some(raw) = ws.take_latest_frame()
                    && let Ok(frame) = decode_image_to_frame(&raw)
                {
                    return Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                        width: frame.width,
                        height: frame.height,
                        bytes: frame.rgba,
                    }));
                }
            }
            if let (Some(rc), Some(_)) = (self.rc.clone(), self.screenshot_dir.as_ref()) {
                let before_max = self
                    .collect_pngs(Some("farsite_shot"))
                    .into_iter()
                    .map(|(t, _)| t)
                    .max();
                let wc = self.world_context.clone();
                if rc
                    .exec_console_with_world(
                        self.dialect.call_path,
                        wc.as_deref(),
                        "HighResShot 1 filename=farsite_shot.png",
                    )
                    .await
                    .is_ok()
                {
                    for _ in 0..80 {
                        let pngs = self.collect_pngs(Some("farsite_shot"));
                        if let Some((mtime, path)) = pngs.last() {
                            let is_fresh = before_max.is_none_or(|old| *mtime > old);
                            if is_fresh
                                && let Ok(bytes) = std::fs::read(path)
                                && bytes.ends_with(b"IEND\xaeB`\x82")
                                && let Ok(frame) = decode_image_to_frame(&bytes)
                            {
                                let _ = std::fs::remove_file(path);
                                return Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                                    width: frame.width,
                                    height: frame.height,
                                    bytes: frame.rgba,
                                }));
                            }
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(35)).await;
                    }
                }
            }
            Ok(AdapterDispatch::UseCoreDefault)
        })
    }

    fn capture_buffers(
        &mut self,
        kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        let kinds = if kinds.is_empty() {
            vec![BufferKind::Depth, BufferKind::BaseColor, BufferKind::Normals]
        } else {
            kinds.to_vec()
        };
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context.clone();
            let restore_vm = self.current_viewmode.clone();
            let mut captures = Vec::new();
            for kind in kinds {
                let target_name = buffer_kind_to_ue_target(kind);
                let before_max = self
                    .collect_pngs(Some(target_name))
                    .into_iter()
                    .map(|(t, _)| t)
                    .max();
                let _ = rc
                    .exec_console_with_world(
                        self.dialect.call_path,
                        wc.as_deref(),
                        &format!("r.BufferVisualizationTarget {target_name}"),
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                let _ = rc
                    .exec_console_with_world(
                        self.dialect.call_path,
                        wc.as_deref(),
                        "viewmode visualizebuffer",
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                let _ = rc
                    .exec_console_with_world(
                        self.dialect.call_path,
                        wc.as_deref(),
                        &format!("HighResShot 1 filename={target_name}.png"),
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                let mut found = None;
                for _ in 0..80 {
                    let pngs = self.collect_pngs(Some(target_name));
                    if let Some((mtime, path)) = pngs.last() {
                        let is_fresh = before_max.is_none_or(|old| *mtime > old);
                        if is_fresh
                            && let Ok(bytes) = std::fs::read(path)
                            && bytes.ends_with(b"IEND\xaeB`\x82")
                            && let Ok(frame) = decode_image_to_frame(&bytes)
                        {
                            let _ = std::fs::remove_file(path);
                            found = Some(FrameCapture::Rgba {
                                width: frame.width,
                                height: frame.height,
                                bytes: frame.rgba,
                            });
                            break;
                        }
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(35)).await;
                }
                if let Some(frame) = found {
                    captures.push(BufferCapture { kind, frame });
                }
            }
            let _ = rc
                .exec_console_with_world(
                    self.dialect.call_path,
                    wc.as_deref(),
                    &format!("viewmode {restore_vm}"),
                )
                .await;
            Ok(AdapterDispatch::Handled(captures))
        })
    }

    fn set_debug_draw(
        &mut self,
        mode: DebugDrawMode,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context.clone();
            let vm = debug_draw_to_ue_viewmode(mode);
            let _ = rc
                .exec_console_with_world(
                    self.dialect.call_path,
                    wc.as_deref(),
                    &format!("viewmode {vm}"),
                )
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            self.current_viewmode = vm.to_string();
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let c = self.clock.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(c)) })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let op = op.clone();
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context_or_default().to_string();
            match op {
                ClockOp::Pause => {
                    let _ = rc
                        .call_function(
                            self.dialect.call_path,
                            "/Script/Engine.Default__GameplayStatics",
                            "SetGamePaused",
                            json!({ "WorldContextObject": wc, "bPaused": true }),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.paused = true;
                }
                ClockOp::Resume => {
                    let _ = rc
                        .call_function(
                            self.dialect.call_path,
                            "/Script/Engine.Default__GameplayStatics",
                            "SetGamePaused",
                            json!({ "WorldContextObject": wc, "bPaused": false }),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.paused = false;
                }
                ClockOp::TimeScale { scale } => {
                    let _ = rc
                        .exec_console_with_world(
                            self.dialect.call_path,
                            self.world_context.as_deref(),
                            &format!("slomo {scale}"),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.time_scale = scale;
                }
                ClockOp::Step { .. } => {
                    return Ok(AdapterDispatch::Unsupported(
                        "Unreal Engine RemoteControl does not support deterministic single-frame stepping".into(),
                    ));
                }
                ClockOp::Status => {}
            }
            Ok(AdapterDispatch::Handled(self.clock.clone()))
        })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        Box::pin(async move {
            if let Some(ref saved) = self.saved_dir {
                tail_unreal_logs(
                    saved,
                    &mut self.log_file_path,
                    &mut self.log_file_offset,
                    &mut self.logs,
                );
            }
            if self.udp.is_none() && self.ws.is_none() && self.log_file_path.is_none() {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            Ok(AdapterDispatch::Handled(self.logs.drain_since(since_seq)))
        })
    }

    fn perf_metrics(&mut self) -> AdapterFuture<'_, AdapterResult<PerfMetrics>> {
        let p = self.perf.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(p)) })
    }

    fn scene_load(&mut self, path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        let level = path.to_string();
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context_or_default().to_string();
            let _ = rc
                .call_function(
                    self.dialect.call_path,
                    "/Script/Engine.Default__GameplayStatics",
                    "OpenLevel",
                    json!({
                        "WorldContextObject": wc,
                        "LevelName": level,
                        "bAbsolute": true,
                    }),
                )
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn console_command(&mut self, command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        let cmd = command.to_string();
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context.clone();
            let res = rc
                .exec_console_with_world(self.dialect.call_path, wc.as_deref(), &cmd)
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            Ok(AdapterDispatch::Handled(res))
        })
    }

    fn audio_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<AudioSnapshot>> {
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context_or_default().to_string();

            // Enable master-submix FFT analysis once per session (zero OS permissions).
            if !self.audio_analyzing
                && rc
                    .call_function(
                        self.dialect.call_path,
                        "/Script/AudioMixer.Default__AudioMixerBlueprintLibrary",
                        "StartAnalyzingOutput",
                        json!({ "WorldContextObject": wc }),
                    )
                    .await
                    .is_ok()
            {
                self.audio_analyzing = true;
                tokio::time::sleep(std::time::Duration::from_millis(40)).await;
            }

            let mut rms_db = None;
            let mut peak_db = None;
            let mut silent = true;
            let mut clipping = false;
            if let Ok(resp) = rc
                .call_function(
                    self.dialect.call_path,
                    "/Script/AudioMixer.Default__AudioMixerBlueprintLibrary",
                    "GetMagnitudeForFrequencies",
                    json!({
                        "WorldContextObject": wc,
                        "Frequencies": [60.0, 125.0, 250.0, 500.0, 1000.0, 2000.0, 4000.0, 8000.0]
                    }),
                )
                .await
                && let Some(mags) = resp.get("Magnitudes").and_then(Value::as_array)
            {
                let vals: Vec<f32> = mags
                    .iter()
                    .filter_map(|v| v.as_f64().map(|f| (f as f32).abs()))
                    .filter(|v| v.is_finite())
                    .collect();
                if !vals.is_empty() {
                    let peak = vals.iter().copied().fold(0.0f32, f32::max);
                    let mean_sq = vals.iter().map(|v| v * v).sum::<f32>() / vals.len() as f32;
                    let rms = mean_sq.sqrt();
                    rms_db = Some(if rms > 1e-6 { 20.0 * rms.log10() } else { -120.0 });
                    peak_db = Some(if peak > 1e-6 { 20.0 * peak.log10() } else { -120.0 });
                    silent = peak < 1e-4;
                    clipping = peak >= 0.99;
                }
            }

            // Collect sound/audio actors and query attached UAudioComponent state.
            let mut active_sources = Vec::new();
            for ent in self.entities.iter().filter(|e| {
                let n = e.name.to_ascii_lowercase();
                let k = e.kind.to_ascii_lowercase();
                n.contains("sound") || n.contains("audio") || k.contains("sound") || k.contains("audio")
            }) {
                let mut playing = false;
                let mut volume = None;
                let mut clip = None;
                if let Ok(comp_resp) = rc
                    .call_function(
                        self.dialect.call_path,
                        &ent.path,
                        "K2_GetComponentsByClass",
                        json!({ "ComponentClass": "/Script/Engine.AudioComponent" }),
                    )
                    .await
                    && let Some(comps) = comp_resp.get("ReturnValue").and_then(Value::as_array)
                    && let Some(comp_path) = comps.first().and_then(Value::as_str)
                {
                    if let Ok(ip) = rc
                        .call_function(self.dialect.call_path, comp_path, "IsPlaying", json!({}))
                        .await
                        && let Some(b) = ip.get("ReturnValue").and_then(Value::as_bool)
                    {
                        playing = b;
                    }
                    if let Ok(props) = rc
                        .get_property(self.dialect.property_path, comp_path, None)
                        .await
                    {
                        if let Some(v) = props.get("VolumeMultiplier").and_then(Value::as_f64) {
                            volume = Some(v as f32);
                        }
                        if let Some(c) = props.get("Sound").and_then(Value::as_str)
                            && !c.is_empty()
                        {
                            clip = Some(c.to_string());
                        }
                    }
                } else if let Ok(props) = rc
                    .get_property(self.dialect.property_path, &ent.path, None)
                    .await
                {
                    if let Some(a) = props.get("bIsActive").and_then(Value::as_bool) {
                        playing = a;
                    }
                    if let Some(v) = props.get("VolumeMultiplier").and_then(Value::as_f64) {
                        volume = Some(v as f32);
                    }
                    if let Some(c) = props.get("Sound").and_then(Value::as_str)
                        && !c.is_empty()
                    {
                        clip = Some(c.to_string());
                    }
                }
                if playing {
                    silent = false;
                }
                active_sources.push(AudioSourceState {
                    name: ent.name.clone(),
                    entity_id: Some(ent.id),
                    clip,
                    playing,
                    volume,
                    bus: None,
                });
            }

            Ok(AdapterDispatch::Handled(AudioSnapshot {
                active_sources,
                rms_db,
                peak_db,
                silent: silent || self.audio_muted,
                clipping,
                muted: self.audio_muted,
                latency_ms: None,
                source: Some("unreal_audio_mixer".into()),
            }))
        })
    }

    fn audio_capture(
        &mut self,
        duration_ms: u64,
    ) -> AdapterFuture<'_, AdapterResult<AudioCapture>> {
        Box::pin(async move {
            let rc = self.require_rc()?;
            let Some(saved) = self.saved_dir.clone() else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            let wc = self.world_context_or_default().to_string();
            let clamped = duration_ms.clamp(100, 10_000);
            self.audio_seq = self.audio_seq.wrapping_add(1);
            let wav_name = format!("farsite_audio_{}_{}", std::process::id(), self.audio_seq);

            if rc
                .call_function(
                    self.dialect.call_path,
                    "/Script/AudioMixer.Default__AudioMixerBlueprintLibrary",
                    "StartRecordingOutput",
                    json!({
                        "WorldContextObject": wc,
                        "ExpectedDuration": (clamped as f32 / 1000.0).max(0.2),
                    }),
                )
                .await
                .is_err()
            {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            tokio::time::sleep(std::time::Duration::from_millis(clamped)).await;
            let _ = rc
                .call_function(
                    self.dialect.call_path,
                    "/Script/AudioMixer.Default__AudioMixerBlueprintLibrary",
                    "StopRecordingOutput",
                    json!({
                        "WorldContextObject": wc,
                        "ExportType": "WavFile",
                        "Name": wav_name,
                        "Path": "",
                    }),
                )
                .await;

            let bounced = saved.join("BouncedWavFiles").join(format!("{wav_name}.wav"));
            for _ in 0..40 {
                if let Ok(raw) = std::fs::read(&bounced)
                    && let Some((sr, ch, samples)) = decode_wav_to_f32(&raw)
                {
                    let _ = std::fs::remove_file(&bounced);
                    let snapshot = AudioSnapshot::from_pcm_f32(&samples, "unreal_audio_mixer");
                    return Ok(AdapterDispatch::Handled(AudioCapture {
                        sample_rate: sr,
                        channels: ch,
                        samples,
                        wav_bytes: Some(raw),
                        snapshot,
                    }));
                }
                tokio::time::sleep(std::time::Duration::from_millis(35)).await;
            }
            Ok(AdapterDispatch::UseCoreDefault)
        })
    }

    fn audio_set_muted(&mut self, muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let rc = self.require_rc()?;
            let wc = self.world_context.clone();
            let cmd = if muted { "au.Mute 1" } else { "au.Mute 0" };
            let _ = rc
                .exec_console_with_world(self.dialect.call_path, wc.as_deref(), cmd)
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            self.audio_muted = muted;
            Ok(AdapterDispatch::Handled(()))
        })
    }
}

impl UnrealAdapter {
    async fn attach_http_endpoint(&mut self, raw: &str) -> Result<TargetInfo, GameDiagnostic> {
        let (http_target, explicit_ws) = split_ws_query(raw);
        let rc = RemoteControlClient::new(http_target);
        let info_json = rc
            .info(self.dialect.info_path)
            .await
            .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
        if let Some(ver_str) = info_json
            .get("EngineVersion")
            .or_else(|| info_json.get("version"))
            .and_then(Value::as_str)
            && let Some(ver) = UnrealVersion::parse(ver_str)
        {
            self.dialect = UnrealDialect::for_version(ver);
        } else if let Ok(ver_resp) = rc
            .call_function(
                self.dialect.call_path,
                "/Script/Engine.Default__KismetSystemLibrary",
                "GetEngineVersion",
                json!({}),
            )
            .await
            && let Some(ver_str) = ver_resp.get("ReturnValue").and_then(Value::as_str)
            && let Some(ver) = UnrealVersion::parse(ver_str)
        {
            self.dialect = UnrealDialect::for_version(ver);
        }
        if let Some(dir) = info_json.get("ScreenshotDir").and_then(Value::as_str) {
            self.screenshot_dir = Some(PathBuf::from(dir));
        }
        // Always resolve Saved directory for audio bounce + log tailing even when ScreenshotDir is set.
        if let Ok(saved_resp) = rc
            .call_function(
                self.dialect.call_path,
                "/Script/Engine.Default__KismetSystemLibrary",
                "GetProjectSavedDirectory",
                json!({}),
            )
            .await
            && let Some(saved_dir) = saved_resp.get("ReturnValue").and_then(Value::as_str)
            && !saved_dir.is_empty()
            && Path::new(saved_dir).is_dir()
        {
            let pb = PathBuf::from(saved_dir);
            self.saved_dir = Some(pb.clone());
            if self.screenshot_dir.is_none() {
                self.screenshot_dir = Some(pb.join("Screenshots"));
            }
        }
        if let Some(wc) = info_json
            .get("WorldContextObject")
            .or_else(|| info_json.get("WorldPath"))
            .and_then(Value::as_str)
        {
            self.world_context = Some(wc.to_string());
        } else {
            for engine_obj in [
                "/Engine/Transient.GameEngine_0",
                "/Engine/Transient.UnrealEdEngine_0",
            ] {
                if let Ok(gv_resp) = rc
                    .get_property(self.dialect.property_path, engine_obj, Some("GameViewport"))
                    .await
                    && let Some(gv_path) = gv_resp.get("GameViewport").and_then(Value::as_str)
                    && !gv_path.is_empty()
                {
                    self.world_context = Some(gv_path.to_string());
                    break;
                }
            }
        }
        let ws_url = explicit_ws.map(str::to_string).or_else(|| {
            info_json
                .get("WebSocketUrl")
                .or_else(|| info_json.get("PixelStreamingUrl"))
                .and_then(Value::as_str)
                .map(str::to_string)
        });
        if let Some(url) = ws_url
            && let Ok(ws) = RemoteControlWsClient::connect(&url).await
        {
            self.ws = Some(ws);
        }
        let is_pie = info_json
            .get("IsPIE")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || self
                .world_context
                .as_deref()
                .is_some_and(|w| w.contains("UEDPIE_") || w.contains("UnrealEdEngine"));
        let mut pid = info_json
            .get("GamePID")
            .or_else(|| info_json.get("PID"))
            .or_else(|| info_json.get("pid"))
            .and_then(Value::as_u64)
            .map(|p| p as u32);
        if pid.is_none()
            && let Some(port) = rc
                .host_port()
                .rsplit_once(':')
                .and_then(|(_, p)| p.parse::<u16>().ok())
        {
            pid = farsite_game_platform::resolve_localhost_peer_pid(port);
        }
        let base_title = info_json
            .get("ProjectName")
            .or_else(|| info_json.get("title"))
            .and_then(Value::as_str)
            .unwrap_or(if is_pie { "Unreal PIE" } else { "Unreal Game" })
            .to_string();
        let title = if is_pie && !base_title.contains("PIE") {
            format!("{base_title} (PIE)")
        } else {
            base_title
        };
        if is_pie && let Some(editor_pid) = pid {
            self.logs.push(
                LogLevel::Info,
                "unreal",
                format!(
                    "attached to Unreal PIE hosted inside UnrealEditor process pid={editor_pid} (OS fallbacks target the editor process)"
                ),
                None,
            );
        }
        let endpoint = format!("http://{}", rc.host_port());
        self.rc = Some(rc);
        let info = TargetInfo {
            id: endpoint.clone(),
            engine: GameEngineKind::Unreal,
            title,
            pid,
            endpoint: Some(endpoint),
        };
        self.target = Some(info.clone());
        Ok(info)
    }

    async fn hydrate_camera(&mut self, rc: &RemoteControlClient, cm_path: &str) {
        if let Some(batch_path) = self.dialect.batch_path
            && let Ok(batch) = rc
                .batch(
                    batch_path,
                    vec![
                        json!({
                            "RequestId": 1,
                            "URL": self.dialect.call_path,
                            "Verb": "PUT",
                            "Body": { "objectPath": cm_path, "functionName": "GetCameraLocation", "parameters": {} }
                        }),
                        json!({
                            "RequestId": 2,
                            "URL": self.dialect.call_path,
                            "Verb": "PUT",
                            "Body": { "objectPath": cm_path, "functionName": "GetCameraRotation", "parameters": {} }
                        }),
                        json!({
                            "RequestId": 3,
                            "URL": self.dialect.call_path,
                            "Verb": "PUT",
                            "Body": { "objectPath": cm_path, "functionName": "GetFOVAngle", "parameters": {} }
                        }),
                    ],
                )
                .await
                && let Some(resps) = batch.get("Responses").and_then(Value::as_array)
            {
                let get_body = |id: i64| {
                    resps
                        .iter()
                        .find(|r| {
                            r.get("RequestId").and_then(Value::as_i64) == Some(id)
                                && r.get("ResponseCode")
                                    .and_then(Value::as_u64)
                                    .is_some_and(|c| (200..300).contains(&c))
                        })
                        .and_then(|r| r.get("ResponseBody"))
                };
                if let Some(loc_val) = get_body(1).and_then(|b| b.get("ReturnValue")) {
                    let pos = parse_vec3(Some(loc_val));
                    let rot = get_body(2)
                        .and_then(|b| b.get("ReturnValue"))
                        .map(parse_rotator_quat)
                        .unwrap_or_default();
                    let fov = get_body(3)
                        .and_then(|b| b.get("ReturnValue"))
                        .and_then(Value::as_f64)
                        .unwrap_or(90.0) as f32;
                    let viewport = self.camera.as_ref().map(|c| c.viewport).unwrap_or((1280, 720));
                    self.camera = Some(CameraState {
                        name: cm_path.rsplit('.').next().unwrap_or("PlayerCameraManager").to_string(),
                        transform: Transform3D {
                            position: pos,
                            rotation: rot,
                            scale: Vec3 { x: 1.0, y: 1.0, z: 1.0 },
                        },
                        fov_deg: fov,
                        orthographic: false,
                        viewport,
                    });
                }
        }
    }

    async fn hydrate_actor_locations(&mut self, rc: &RemoteControlClient, batch_path: &str) {
        let targets: Vec<(usize, String)> = self
            .entities
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                e.transform.position == Vec3::ZERO && (e.path.contains('/') || e.path.contains(':'))
            })
            .take(48)
            .map(|(i, e)| (i, e.path.clone()))
            .collect();
        if targets.is_empty() {
            return;
        }
        let reqs: Vec<Value> = targets
            .iter()
            .enumerate()
            .map(|(req_idx, (_, path))| {
                json!({
                    "RequestId": (req_idx + 1) as i64,
                    "URL": self.dialect.call_path,
                    "Verb": "PUT",
                    "Body": {
                        "objectPath": path,
                        "functionName": "K2_GetActorLocation",
                        "parameters": {}
                    }
                })
            })
            .collect();
        if let Ok(batch) = rc.batch(batch_path, reqs).await
            && let Some(resps) = batch.get("Responses").and_then(Value::as_array)
        {
            for r in resps {
                let code = r.get("ResponseCode").and_then(Value::as_u64).unwrap_or(0);
                if !(200..300).contains(&code) {
                    continue;
                }
                if let Some(req_id) = r.get("RequestId").and_then(Value::as_u64)
                    && let Some(&(ent_idx, _)) = targets.get(req_id.saturating_sub(1) as usize)
                    && let Some(ret) = r.pointer("/ResponseBody/ReturnValue")
                    && ret.is_object()
                {
                    let pos = parse_vec3(Some(ret));
                    if let Some(ent) = self.entities.get_mut(ent_idx) {
                        ent.transform.position = pos;
                    }
                }
            }
        }
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

fn split_ws_query(raw: &str) -> (&str, Option<&str>) {
    if let Some((base, query)) = raw.split_once('?') {
        let ws = query.split('&').find_map(|kv| kv.strip_prefix("ws="));
        (base, ws)
    } else {
        (raw, None)
    }
}

fn parse_vec3(v: Option<&Value>) -> Vec3 {
    let Some(val) = v else {
        return Vec3::ZERO;
    };
    if let Some(arr) = val.as_array()
        && arr.len() >= 3
    {
        return Vec3 {
            x: arr[0].as_f64().unwrap_or(0.0) as f32,
            y: arr[1].as_f64().unwrap_or(0.0) as f32,
            z: arr[2].as_f64().unwrap_or(0.0) as f32,
        };
    }
    if let Some(obj) = val.as_object() {
        return Vec3 {
            x: obj.get("X").or_else(|| obj.get("x")).and_then(Value::as_f64).unwrap_or(0.0) as f32,
            y: obj.get("Y").or_else(|| obj.get("y")).and_then(Value::as_f64).unwrap_or(0.0) as f32,
            z: obj.get("Z").or_else(|| obj.get("z")).and_then(Value::as_f64).unwrap_or(0.0) as f32,
        };
    }
    Vec3::ZERO
}

fn parse_camera(v: &Value) -> Option<CameraState> {
    let obj = v.as_object()?;
    Some(CameraState {
        name: obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("PlayerCameraManager")
            .to_string(),
        transform: Transform3D {
            position: parse_vec3(obj.get("location").or_else(|| obj.get("position"))),
            ..Transform3D::default()
        },
        fov_deg: obj.get("fov").and_then(Value::as_f64).unwrap_or(90.0) as f32,
        orthographic: obj.get("orthographic").and_then(Value::as_bool).unwrap_or(false),
        viewport: (
            obj.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32,
            obj.get("height").and_then(Value::as_u64).unwrap_or(720) as u32,
        ),
    })
}

fn discover_unreal_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("UE_EDITOR_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join("UnrealEditor");
            if p.is_file() {
                return Some(p);
            }
            #[cfg(windows)]
            {
                let exe = dir.join("UnrealEditor.exe");
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = std::fs::read_dir("/Users/Shared/Epic Games") {
            let mut versions: Vec<PathBuf> = entries
                .flatten()
                .map(|e| {
                    e.path()
                        .join("Engine/Binaries/Mac/UnrealEditor.app/Contents/MacOS/UnrealEditor")
                })
                .filter(|p| p.is_file())
                .collect();
            versions.sort();
            if let Some(latest) = versions.pop() {
                return Some(latest);
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\Epic Games") {
            let mut versions: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join(r"Engine\Binaries\Win64\UnrealEditor.exe"))
                .filter(|p| p.is_file())
                .collect();
            versions.sort();
            if let Some(latest) = versions.pop() {
                return Some(latest);
            }
        }
    }
    None
}

fn gamepad_button_to_ue_fkey(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "a" | "south" | "cross" => Some("Gamepad_FaceButton_Bottom"),
        "b" | "east" | "circle" => Some("Gamepad_FaceButton_Right"),
        "x" | "west" | "square" => Some("Gamepad_FaceButton_Left"),
        "y" | "north" | "triangle" => Some("Gamepad_FaceButton_Top"),
        "lb" | "l1" | "leftshoulder" | "left_bumper" => Some("Gamepad_LeftShoulder"),
        "rb" | "r1" | "rightshoulder" | "right_bumper" => Some("Gamepad_RightShoulder"),
        "lt" | "l2" | "lefttrigger" | "left_trigger" => Some("Gamepad_LeftTrigger"),
        "rt" | "r2" | "righttrigger" | "right_trigger" => Some("Gamepad_RightTrigger"),
        "start" | "menu" | "options" => Some("Gamepad_Special_Right"),
        "select" | "back" | "view" | "share" => Some("Gamepad_Special_Left"),
        "ls" | "l3" | "leftstick" | "left_stick" => Some("Gamepad_LeftThumbstick"),
        "rs" | "r3" | "rightstick" | "right_stick" => Some("Gamepad_RightThumbstick"),
        "dpad_up" | "up" => Some("Gamepad_DPad_Up"),
        "dpad_down" | "down" => Some("Gamepad_DPad_Down"),
        "dpad_left" | "left" => Some("Gamepad_DPad_Left"),
        "dpad_right" | "right" => Some("Gamepad_DPad_Right"),
        _ => None,
    }
}

fn infer_umg_role(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("button") || lower.contains("btn") {
        "button"
    } else if lower.contains("input") || lower.contains("textbox") || lower.contains("editable") {
        "textbox"
    } else if lower.contains("check") || lower.contains("toggle") {
        "checkbox"
    } else if lower.contains("slider") {
        "slider"
    } else if lower.contains("text") || lower.contains("label") {
        "label"
    } else {
        "panel"
    }
}

fn infer_ue_actor_class(name: &str) -> String {
    let stripped = name
        .rsplit_once('_')
        .and_then(|(prefix, suffix)| {
            if suffix.chars().all(|c| c.is_ascii_digit()) && !prefix.is_empty() {
                Some(prefix)
            } else {
                None
            }
        })
        .unwrap_or(name);
    if stripped.is_empty() {
        "AActor".into()
    } else {
        stripped.to_string()
    }
}

fn parse_rotator_quat(v: &Value) -> Quat {
    let pitch = v.get("Pitch").and_then(Value::as_f64).unwrap_or(0.0).to_radians() * 0.5;
    let yaw = v.get("Yaw").and_then(Value::as_f64).unwrap_or(0.0).to_radians() * 0.5;
    let roll = v.get("Roll").and_then(Value::as_f64).unwrap_or(0.0).to_radians() * 0.5;
    let (sp, cp) = pitch.sin_cos();
    let (sy, cy) = yaw.sin_cos();
    let (sr, cr) = roll.sin_cos();
    Quat {
        x: (cr * sp * sy - sr * cp * cy) as f32,
        y: (-cr * sp * cy - sr * cp * sy) as f32,
        z: (cr * cp * sy - sr * sp * cy) as f32,
        w: (cr * cp * cy + sr * sp * sy) as f32,
    }
}

/// Map normalized key names to Unreal Engine `FKey` names (`EKeys::*`).
pub fn ue_fkey_name(raw: &str) -> String {
    let trimmed = if raw == " " { " " } else { raw.trim() };
    if trimmed.len() == 1 {
        let ch = trimmed.chars().next().unwrap();
        if ch.is_ascii_alphabetic() {
            return ch.to_ascii_uppercase().to_string();
        }
        return match ch {
            ' ' => "SpaceBar".into(),
            '0' => "Zero".into(),
            '1' => "One".into(),
            '2' => "Two".into(),
            '3' => "Three".into(),
            '4' => "Four".into(),
            '5' => "Five".into(),
            '6' => "Six".into(),
            '7' => "Seven".into(),
            '8' => "Eight".into(),
            '9' => "Nine".into(),
            '-' => "Hyphen".into(),
            '=' => "Equals".into(),
            ',' => "Comma".into(),
            '.' => "Period".into(),
            '/' => "Slash".into(),
            '\\' => "Backslash".into(),
            ';' => "Semicolon".into(),
            '\'' => "Apostrophe".into(),
            '`' => "Tilde".into(),
            '[' => "LeftBracket".into(),
            ']' => "RightBracket".into(),
            _ => trimmed.to_string(),
        };
    }
    match trimmed.to_ascii_lowercase().as_str() {
        "space" => "SpaceBar".into(),
        "esc" | "escape" => "Escape".into(),
        "enter" | "return" => "Enter".into(),
        "tab" => "Tab".into(),
        "backspace" | "bksp" => "BackSpace".into(),
        "delete" | "del" => "Delete".into(),
        "insert" => "Insert".into(),
        "home" => "Home".into(),
        "end" => "End".into(),
        "pageup" | "pgup" => "PageUp".into(),
        "pagedown" | "pgdn" => "PageDown".into(),
        "left" | "arrowleft" => "Left".into(),
        "right" | "arrowright" => "Right".into(),
        "up" | "arrowup" => "Up".into(),
        "down" | "arrowdown" => "Down".into(),
        "shift" | "lshift" | "leftshift" => "LeftShift".into(),
        "rshift" | "rightshift" => "RightShift".into(),
        "ctrl" | "control" | "lctrl" | "leftctrl" => "LeftControl".into(),
        "rctrl" | "rightctrl" => "RightControl".into(),
        "alt" | "lalt" | "leftalt" | "option" => "LeftAlt".into(),
        "ralt" | "rightalt" => "RightAlt".into(),
        "meta" | "cmd" | "command" | "super" => "LeftCommand".into(),
        "f1" => "F1".into(),
        "f2" => "F2".into(),
        "f3" => "F3".into(),
        "f4" => "F4".into(),
        "f5" => "F5".into(),
        "f6" => "F6".into(),
        "f7" => "F7".into(),
        "f8" => "F8".into(),
        "f9" => "F9".into(),
        "f10" => "F10".into(),
        "f11" => "F11".into(),
        "f12" => "F12".into(),
        _ => trimmed.to_string(),
    }
}

fn ue_mouse_button_fkey(button: &str) -> &'static str {
    match button.trim().to_ascii_lowercase().as_str() {
        "right" | "r" | "secondary" => "RightMouseButton",
        "middle" | "m" | "wheel" => "MiddleMouseButton",
        _ => "LeftMouseButton",
    }
}

fn gamepad_axis_to_ue_fkey(axis: &str, value: f32) -> Option<&'static str> {
    match axis.trim().to_ascii_lowercase().as_str() {
        "lx" | "left_x" | "leftx" | "left_stick_x" => {
            Some(if value >= 0.0 { "Gamepad_LeftStick_Right" } else { "Gamepad_LeftStick_Left" })
        }
        "ly" | "left_y" | "lefty" | "left_stick_y" => {
            Some(if value >= 0.0 { "Gamepad_LeftStick_Up" } else { "Gamepad_LeftStick_Down" })
        }
        "rx" | "right_x" | "rightx" | "right_stick_x" => {
            Some(if value >= 0.0 { "Gamepad_RightStick_Right" } else { "Gamepad_RightStick_Left" })
        }
        "ry" | "right_y" | "righty" | "right_stick_y" => {
            Some(if value >= 0.0 { "Gamepad_RightStick_Up" } else { "Gamepad_RightStick_Down" })
        }
        "lt" | "l2" | "left_trigger" | "lefttrigger" => Some("Gamepad_LeftTrigger"),
        "rt" | "r2" | "right_trigger" | "righttrigger" => Some("Gamepad_RightTrigger"),
        _ => None,
    }
}

fn tail_unreal_logs(
    saved_dir: &Path,
    tracked_path: &mut Option<PathBuf>,
    offset: &mut u64,
    logs: &mut LogRingBuffer,
) {
    let logs_dir = saved_dir.join("Logs");
    let newest = std::fs::read_dir(&logs_dir)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e.eq_ignore_ascii_case("log"))
        })
        .max_by_key(|p| {
            std::fs::metadata(p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::UNIX_EPOCH)
        });
    let Some(path) = newest else {
        return;
    };
    if tracked_path.as_ref() != Some(&path) {
        *tracked_path = Some(path.clone());
        *offset = 0;
    }
    let Ok(mut file) = std::fs::File::open(&path) else {
        return;
    };
    let Ok(meta) = file.metadata() else {
        return;
    };
    let len = meta.len();
    if len < *offset {
        *offset = 0;
    }
    if len == *offset {
        return;
    }
    if *offset == 0 && len > 32 * 1024 {
        *offset = len - 32 * 1024;
    }
    if file.seek(SeekFrom::Start(*offset)).is_err() {
        return;
    }
    let mut chunk = String::new();
    if file.read_to_string(&mut chunk).is_ok() {
        *offset = len;
        for line in chunk.lines() {
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            let level = if t.contains("Error:") || t.contains("Fatal:") {
                LogLevel::Error
            } else if t.contains("Warning:") {
                LogLevel::Warn
            } else {
                LogLevel::Info
            };
            logs.push(level, "unreal.log", t, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ue_fkey_name_and_actor_class_inference_handle_standard_inputs() {
        assert_eq!(ue_fkey_name("space"), "SpaceBar");
        assert_eq!(ue_fkey_name("esc"), "Escape");
        assert_eq!(ue_fkey_name("enter"), "Enter");
        assert_eq!(ue_fkey_name("shift"), "LeftShift");
        assert_eq!(ue_fkey_name("0"), "Zero");
        assert_eq!(ue_fkey_name("5"), "Five");
        assert_eq!(ue_fkey_name("w"), "W");
        assert_eq!(ue_fkey_name("f12"), "F12");

        assert_eq!(infer_ue_actor_class("PlayerStart_0"), "PlayerStart");
        assert_eq!(infer_ue_actor_class("DirectionalLight_1"), "DirectionalLight");
        assert_eq!(infer_ue_actor_class("CameraActor_2"), "CameraActor");
        assert_eq!(infer_ue_actor_class("StaticMeshActor_4"), "StaticMeshActor");
        assert_eq!(infer_ue_actor_class("CustomThing"), "CustomThing");
    }
}
