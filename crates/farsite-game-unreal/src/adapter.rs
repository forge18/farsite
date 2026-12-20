//! `UnrealAdapter`: static 7-area `EngineAdapter` for Unreal Engine 5.0 through current.
//!
//! Owns the built-in `RemoteControl` HTTP client (`-RCWebControlEnable`, port 30010) and
//! `SessionFrontend`/`MessageBus` UDP receiver at the top of the struct, delegating Slate
//! Accessibility (`Accessibility.Enable 1`), raw mouse/gamepad input, and live compositor
//! filmstrip capture to Core Providers via `AdapterDispatch::UseCoreDefault`.

use crate::client::{MessageBusUdpReceiver, RemoteControlClient};
use crate::dialect::{
    UnrealDialect, UnrealVersion, buffer_kind_to_ue_target, debug_draw_to_ue_viewmode,
};
use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, BufferCapture, EngineAdapter, EntityIdTable,
    FrameCapture, LogRingBuffer, RaycastHit,
};
use farsite_game_proto::{
    BufferKind, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState, DebugDrawMode,
    DiagnosticCode, EntityRef, GameDiagnostic, GameEngineKind, InputEvent, LaunchConfig, LogEntry,
    PerfMetrics, TargetInfo, Transform3D, Vec3, WorldEntity,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::path::PathBuf;
use tokio::process::{Child, Command};

/// Engine adapter for Unreal Engine 5.0–current (PIE / Dev builds).
pub struct UnrealAdapter {
    rc: Option<RemoteControlClient>,
    udp: Option<MessageBusUdpReceiver>,
    child: Option<Child>,
    dialect: UnrealDialect,
    ids: EntityIdTable,
    logs: LogRingBuffer,
    screenshot_dir: Option<PathBuf>,
    target: Option<TargetInfo>,
    scene_name: String,
    scene_epoch: u64,
    clock: ClockState,
    entities: Vec<WorldEntity>,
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
            udp: None,
            child: None,
            dialect: UnrealDialect::default(),
            ids: EntityIdTable::new(),
            logs: LogRingBuffer::default(),
            screenshot_dir: None,
            target: None,
            scene_name: "PersistentLevel".into(),
            scene_epoch: 1,
            clock: ClockState {
                tick: 1,
                ..ClockState::default()
            },
            entities: Vec::new(),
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
            .get("actors")
            .or_else(|| payload.get("ReturnValue"))
            .and_then(Value::as_array)
        {
            let mut parsed = Vec::with_capacity(actors.len());
            for actor in actors {
                if let Some(entity) = self.parse_actor(actor) {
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

    fn read_latest_png(&self, prefix: Option<&str>) -> Option<Result<FrameCapture, GameDiagnostic>> {
        let dir = self.screenshot_dir.as_ref()?;
        let mut pngs: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.extension().and_then(|e| e.to_str()) == Some("png")
                    && prefix.is_none_or(|pre| {
                        p.file_name()
                            .and_then(|n| n.to_str())
                            .is_some_and(|n| n.to_ascii_lowercase().contains(&pre.to_ascii_lowercase()))
                    })
            })
            .collect();
        pngs.sort();
        let latest = pngs.pop()?;
        let bytes = match std::fs::read(&latest) {
            Ok(b) => b,
            Err(e) => {
                return Some(Err(diag(
                    DiagnosticCode::EngineError,
                    format!("read UE screenshot {}: {e}", latest.display()),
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

impl EngineAdapter for UnrealAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        GameEngineKind::Unreal
    }

    fn capabilities(&self) -> CapabilitySet {
        CapabilitySet {
            lifecycle: CapabilitySource::EngineNative,
            scene: CapabilitySource::EngineNative,
            ui: CapabilitySource::CoreDefault,
            input: if self.dialect.enhanced_input_console {
                CapabilitySource::EngineNative
            } else {
                CapabilitySource::CoreDefault
            },
            renderer: CapabilitySource::CoreDefault,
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
            let bin = discover_unreal_binary().ok_or_else(|| {
                diag(
                    DiagnosticCode::Detached,
                    "UnrealEditor binary not found; set UE_EDITOR_BIN or attach to a running -RCWebControlEnable target",
                )
            })?;
            let mut cmd = Command::new(&bin);
            if !config.target_path.is_empty() {
                cmd.arg(&config.target_path);
            }
            cmd.args([
                "-game",
                "-RCWebControlEnable",
                "-RCWebInterfaceEnable",
                "-Messaging",
            ]);
            if config.enable_accessibility {
                cmd.arg(format!("-ExecCmds={}", self.dialect.slate_a11y_cmd));
            }
            cmd.args(&config.args);
            let child = cmd
                .spawn()
                .map_err(|e| diag(DiagnosticCode::EngineError, format!("spawn Unreal: {e}")))?;
            let pid = child.id();
            self.child = Some(child);
            let endpoint = format!("http://127.0.0.1:{}", self.dialect.default_rc_port);
            self.rc = Some(RemoteControlClient::new(&endpoint));
            let info = TargetInfo {
                id: format!("unreal-{}", pid.unwrap_or(0)),
                engine: GameEngineKind::Unreal,
                title: config.target_path,
                pid,
                endpoint: Some(endpoint),
            };
            self.target = Some(info.clone());
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let rc = RemoteControlClient::new(&raw);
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
            }
            if let Some(dir) = info_json.get("ScreenshotDir").and_then(Value::as_str) {
                self.screenshot_dir = Some(PathBuf::from(dir));
            }
            let pid = info_json
                .get("PID")
                .or_else(|| info_json.get("pid"))
                .and_then(Value::as_u64)
                .map(|p| p as u32);
            let title = info_json
                .get("ProjectName")
                .or_else(|| info_json.get("title"))
                .and_then(Value::as_str)
                .unwrap_or("Unreal PIE")
                .to_string();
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
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            self.rc = None;
            self.udp = None;
            if let Some(mut child) = self.child.take() {
                let _ = child.kill().await;
            }
            self.target = None;
            Ok(())
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            if let Some(ref udp) = self.udp {
                udp.drain_into(&mut self.logs, &mut self.perf);
            }
            let Some(rc) = self.rc.clone() else {
                return Ok(AdapterDispatch::Handled(()));
            };
            let world_payload = if let Some(batch_path) = self.dialect.batch_path {
                let batch = rc
                    .batch(
                        batch_path,
                        vec![json!({
                            "RequestId": 1,
                            "URL": self.dialect.call_path,
                            "Verb": "PUT",
                            "Body": {
                                "objectPath": "/Script/Engine.Default__GameplayStatics",
                                "functionName": "GetAllActorsOfClass",
                                "parameters": {}
                            }
                        })],
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
                batch
                    .get("Responses")
                    .and_then(Value::as_array)
                    .and_then(|r| r.first())
                    .and_then(|r| r.get("ResponseBody"))
                    .cloned()
                    .unwrap_or(batch)
            } else {
                rc.call_function(
                    self.dialect.call_path,
                    "/Script/Engine.Default__GameplayStatics",
                    "GetAllActorsOfClass",
                    json!({}),
                )
                .await
                .map_err(|e| diag(DiagnosticCode::TransportError, e))?
            };
            self.parse_world_payload(&world_payload);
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
        Box::pin(async move {
            let rc = self.require_rc()?;
            let res = rc
                .call_function(
                    self.dialect.call_path,
                    "/Script/Engine.Default__KismetSystemLibrary",
                    "LineTraceByScreenPoint",
                    json!({ "X": x, "Y": y }),
                )
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            let hits = res
                .get("Hits")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|h| {
                            let path = h.get("objectPath").or_else(|| h.get("path")).and_then(Value::as_str)?;
                            let id = self.ids.intern(path);
                            let name = h
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(path))
                                .to_string();
                            let distance = h.get("distance").and_then(Value::as_f64).map(|d| d as f32);
                            Some(RaycastHit { entity_id: id, name, distance })
                        })
                        .collect()
                })
                .unwrap_or_default();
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
            let params = if args.len() == 1 && args[0].is_object() {
                args[0].clone()
            } else {
                let mut m = Map::new();
                for (i, v) in args.into_iter().enumerate() {
                    m.insert(format!("arg{i}"), v);
                }
                Value::Object(m)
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
                InputEvent::KeyPress { key, .. } => {
                    let rc = self.require_rc()?;
                    let _ = rc
                        .exec_console(self.dialect.call_path, &format!("Input.Key {key}"))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    let _ = rc
                        .exec_console(self.dialect.call_path, &format!("Input.-Key {key}"))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    Ok(AdapterDispatch::Handled(()))
                }
                _ => Ok(AdapterDispatch::UseCoreDefault),
            }
        })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        let png_res = self.read_latest_png(None);
        Box::pin(async move {
            match png_res {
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
        let kinds = if kinds.is_empty() {
            vec![BufferKind::Depth, BufferKind::BaseColor, BufferKind::Normals]
        } else {
            kinds.to_vec()
        };
        Box::pin(async move {
            let rc = self.require_rc()?;
            let mut captures = Vec::new();
            for kind in kinds {
                let target_name = buffer_kind_to_ue_target(kind);
                let _ = rc
                    .exec_console(
                        self.dialect.call_path,
                        &format!("r.BufferVisualizationTarget {target_name}"),
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                let _ = rc
                    .exec_console(self.dialect.call_path, "viewmode visualizebuffer")
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                let _ = rc
                    .exec_console(
                        self.dialect.call_path,
                        &format!("HighResShot 1 filename={target_name}.png"),
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                if let Some(Ok(frame)) = self.read_latest_png(Some(target_name)) {
                    captures.push(BufferCapture { kind, frame });
                }
            }
            let _ = rc.exec_console(self.dialect.call_path, "viewmode lit").await;
            Ok(AdapterDispatch::Handled(captures))
        })
    }

    fn set_debug_draw(
        &mut self,
        mode: DebugDrawMode,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let rc = self.require_rc()?;
            let vm = debug_draw_to_ue_viewmode(mode);
            let _ = rc
                .exec_console(self.dialect.call_path, &format!("viewmode {vm}"))
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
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
            match op {
                ClockOp::Pause => {
                    let _ = rc
                        .call_function(
                            self.dialect.call_path,
                            "/Script/Engine.Default__GameplayStatics",
                            "SetGamePaused",
                            json!({ "bPaused": true }),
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
                            json!({ "bPaused": false }),
                        )
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.paused = false;
                }
                ClockOp::TimeScale { scale } => {
                    let _ = rc
                        .exec_console(self.dialect.call_path, &format!("slomo {scale}"))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.time_scale = scale;
                }
                ClockOp::Step { frames } => {
                    let _ = rc
                        .exec_console(self.dialect.call_path, &format!("r.StepFrames {frames}"))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.tick += u64::from(frames);
                    self.clock.sim_time_secs += f64::from(frames) / 60.0;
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
        let p = self.perf.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(p)) })
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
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
    let path_var = std::env::var_os("PATH")?;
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
    None
}
