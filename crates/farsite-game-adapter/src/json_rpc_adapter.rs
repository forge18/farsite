//! Shared JSON-RPC-backed [`SdkAdapter`] (custom C/C++/SDL3/ImGui/RmlUi/Rust/Lua/Python
//! dev SDKs) and [`ExternalPluginAdapter`] (out-of-process third-party engine plugins such
//! as Bevy BRP).

use crate::rpc::JsonRpcClient;
use crate::{
    AdapterDispatch, AdapterFuture, AdapterResult, BufferCapture, EngineAdapter, EntityIdTable,
    ExternalPluginManifest, FrameCapture, LogRingBuffer, RaycastHit,
};
use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_proto::{
    AudioSnapshot, BufferKind, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState,
    DebugDrawMode, DiagnosticCode, EntityRef, GameDiagnostic, GameEngineKind, InputEvent,
    LaunchConfig, LogEntry, LogLevel, PerfMetrics, PluginFramePayload, TargetInfo, UiActionOp,
    UiNode, WorldEntity,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::Path;

/// Generic JSON-RPC adapter instantiated as either [`GameEngineKind::Sdk`] (`SdkAdapter`)
/// or [`GameEngineKind::External`] (`ExternalPluginAdapter`).
pub struct JsonRpcEngineAdapter {
    kind: GameEngineKind,
    client: Option<JsonRpcClient>,
    caps: CapabilitySet,
    ids: EntityIdTable,
    logs: LogRingBuffer,
    target: Option<TargetInfo>,
    scene_name: String,
    scene_epoch: u64,
    clock: ClockState,
    entities: Vec<WorldEntity>,
    ui_nodes: Vec<UiNode>,
    camera: Option<CameraState>,
    perf: PerfMetrics,
    audio: Option<AudioSnapshot>,
    audio_snapshot_rpc: bool,
    gamepad_supported: bool,
}

/// Built-in adapter for custom-engine dev SDKs (`sdk://127.0.0.1:<port>`).
pub type SdkAdapter = JsonRpcEngineAdapter;

/// Built-in adapter for out-of-process third-party engine plugins (`plugin://...` or manifest).
pub type ExternalPluginAdapter = JsonRpcEngineAdapter;

impl JsonRpcEngineAdapter {
    pub fn new_sdk() -> Self {
        Self::new(GameEngineKind::Sdk)
    }

    pub fn new_external() -> Self {
        Self::new(GameEngineKind::External)
    }

    fn new(kind: GameEngineKind) -> Self {
        let src = if kind == GameEngineKind::Sdk {
            CapabilitySource::Sdk
        } else {
            CapabilitySource::EngineNative
        };
        Self {
            kind,
            client: None,
            caps: CapabilitySet {
                lifecycle: src,
                scene: src,
                ui: src,
                input: CapabilitySource::CoreDefault,
                renderer: CapabilitySource::CoreDefault,
                clock: src,
                telemetry: src,
                deep_buffers: false,
                invoke: true,
                single_step: true,
            },
            ids: EntityIdTable::new(),
            logs: LogRingBuffer::default(),
            target: None,
            scene_name: "CustomScene".into(),
            scene_epoch: 1,
            clock: ClockState {
                tick: 1,
                ..ClockState::default()
            },
            entities: Vec::new(),
            ui_nodes: Vec::new(),
            camera: None,
            perf: PerfMetrics::default(),
            audio: None,
            audio_snapshot_rpc: false,
            gamepad_supported: true,
        }
    }

    fn require_client(&mut self) -> Result<&mut JsonRpcClient, GameDiagnostic> {
        self.client.as_mut().ok_or_else(|| GameDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("{:?} adapter is not attached", self.kind),
            target: None,
        })
    }

    async fn handshake(&mut self, endpoint: String) -> Result<TargetInfo, GameDiagnostic> {
        let res = match self.require_client()?.call("handshake", json!({})).await {
            Ok(res) => res,
            Err(err) => {
                if let Some(mut client) = self.client.take() {
                    client.shutdown().await;
                }
                return Err(err);
            }
        };
        self.audio_snapshot_rpc = res
            .get("audio_snapshot_rpc")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        self.gamepad_supported = res
            .get("gamepad_supported")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if let Some(c) = res.get("capabilities")
            && let Ok(parsed) = serde_json::from_value::<CapabilitySet>(c.clone())
        {
            self.caps = parsed;
        }
        let title = res
            .get("title")
            .or_else(|| res.get("name"))
            .and_then(Value::as_str)
            .unwrap_or("Custom Engine")
            .to_string();
        let pid = res.get("pid").and_then(Value::as_u64).map(|p| p as u32);
        let info = TargetInfo {
            id: endpoint.clone(),
            engine: self.kind,
            title,
            pid,
            endpoint: Some(endpoint),
        };
        self.target = Some(info.clone());
        Ok(info)
    }

    fn ingest_snapshot(&mut self, val: &Value) {
        if let Some(scene) = val.get("scene").and_then(Value::as_str) {
            if scene != self.scene_name && !self.entities.is_empty() {
                self.scene_epoch += 1;
            }
            self.scene_name = scene.to_string();
        }
        if let Some(clk) = val.get("clock")
            && let Ok(parsed) = serde_json::from_value::<ClockState>(clk.clone())
        {
            self.clock = parsed;
        }
        if let Some(cam) = val.get("camera") {
            self.camera = serde_json::from_value::<CameraState>(cam.clone()).ok();
        }
        if let Some(ents) = val.get("entities")
            && let Ok(mut parsed) = serde_json::from_value::<Vec<WorldEntity>>(ents.clone())
        {
            for e in &mut parsed {
                if e.id == 0 {
                    e.id = self.ids.intern(&e.path);
                } else {
                    self.ids.intern(&format!("id:{}", e.id));
                }
            }
            self.entities = parsed;
        }
        if let Some(ui) = val.get("ui")
            && let Ok(parsed) = serde_json::from_value::<Vec<UiNode>>(ui.clone())
        {
            self.ui_nodes = parsed;
        }
        if let Some(perf) = val.get("perf")
            && let Ok(parsed) = serde_json::from_value::<PerfMetrics>(perf.clone())
        {
            self.perf = parsed;
        }
        if let Some(audio) = val.get("audio")
            && let Ok(parsed) = serde_json::from_value::<AudioSnapshot>(audio.clone())
        {
            self.audio = Some(parsed);
        }
        if let Some(logs) = val.get("logs").and_then(Value::as_array) {
            for item in logs {
                if let Ok(entry) = serde_json::from_value::<LogEntry>(item.clone()) {
                    self.logs.push_entry(entry);
                } else if let Some(msg) = item.get("message").and_then(Value::as_str) {
                    let lvl = match item.get("level").and_then(Value::as_str).unwrap_or("info") {
                        "error" | "fatal" => LogLevel::Error,
                        "warn" | "warning" => LogLevel::Warn,
                        "debug" => LogLevel::Debug,
                        "trace" => LogLevel::Trace,
                        _ => LogLevel::Info,
                    };
                    self.logs.push(lvl, "sdk", msg, None);
                }
            }
        }
    }
}

impl EngineAdapter for JsonRpcEngineAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        self.kind
    }

    fn capabilities(&self) -> CapabilitySet {
        self.caps.clone()
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        let kind = self.kind;
        Box::pin(async move {
            let mut out = Vec::new();
            if kind == GameEngineKind::Sdk {
                let addr = "127.0.0.1:9911";
                if let Ok(mut c) = JsonRpcClient::connect_tcp(addr).await
                    && let Ok(hs) = c.call("handshake", json!({})).await
                {
                    out.push(TargetInfo {
                        id: format!("sdk://{addr}"),
                        engine: GameEngineKind::Sdk,
                        title: hs
                            .get("title")
                            .and_then(Value::as_str)
                            .unwrap_or("SDK Game")
                            .to_string(),
                        pid: hs.get("pid").and_then(Value::as_u64).map(|p| p as u32),
                        endpoint: Some(format!("sdk://{addr}")),
                    });
                }
            }
            Ok(out)
        })
    }

    fn launch(
        &mut self,
        config: LaunchConfig,
    ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        Box::pin(async move {
            let path = Path::new(&config.target_path);
            let client =
                if path.extension().and_then(|e| e.to_str()) == Some("json") && path.is_file() {
                    let raw = std::fs::read_to_string(path).map_err(|e| GameDiagnostic {
                        code: DiagnosticCode::InvalidQuery,
                        message: format!("read plugin manifest {}: {e}", path.display()),
                        target: None,
                    })?;
                    let manifest: ExternalPluginManifest =
                        serde_json::from_str(&raw).map_err(|e| GameDiagnostic {
                            code: DiagnosticCode::InvalidQuery,
                            message: format!("parse plugin manifest: {e}"),
                            target: None,
                        })?;
                    self.caps = manifest.capabilities;
                    JsonRpcClient::spawn_stdio(&manifest.command, &manifest.args)?
                } else {
                    JsonRpcClient::spawn_stdio(&config.target_path, &config.args)?
                };
            self.client = Some(client);
            self.handshake(format!("plugin://{}", config.target_path))
                .await
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let stripped = raw.strip_prefix("plugin://").unwrap_or(&raw);
            let client = if let Some(cmd_line) = stripped.strip_prefix("stdio://") {
                let parts = split_quoted_args(cmd_line)?;
                let Some((cmd, args)) = parts.split_first() else {
                    return Err(GameDiagnostic {
                        code: DiagnosticCode::InvalidQuery,
                        message: "empty stdio:// plugin command".into(),
                        target: None,
                    });
                };
                JsonRpcClient::spawn_stdio(cmd, args)?
            } else if Path::new(stripped).extension().and_then(|e| e.to_str()) == Some("json")
                && Path::new(stripped).is_file()
            {
                let raw_manifest =
                    std::fs::read_to_string(stripped).map_err(|e| GameDiagnostic {
                        code: DiagnosticCode::InvalidQuery,
                        message: format!("read manifest {stripped}: {e}"),
                        target: None,
                    })?;
                let m: ExternalPluginManifest =
                    serde_json::from_str(&raw_manifest).map_err(|e| GameDiagnostic {
                        code: DiagnosticCode::InvalidQuery,
                        message: format!("parse manifest: {e}"),
                        target: None,
                    })?;
                self.caps = m.capabilities;
                JsonRpcClient::spawn_stdio(&m.command, &m.args)?
            } else {
                JsonRpcClient::connect_tcp(stripped).await?
            };
            self.client = Some(client);
            self.handshake(raw).await
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            if let Some(mut c) = self.client.take() {
                c.shutdown().await;
            }
            self.target = None;
            Ok(())
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            if self.client.is_some() {
                let snap = self.require_client()?.call("snapshot", json!({})).await?;
                self.ingest_snapshot(&snap);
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
        Box::pin(async move {
            let val = self
                .require_client()?
                .call("raycast", json!({ "x": x, "y": y }))
                .await?;
            let hits = serde_json::from_value::<Vec<RaycastHit>>(val).unwrap_or_default();
            Ok(AdapterDispatch::Handled(hits))
        })
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        Box::pin(async move {
            let val = self
                .require_client()?
                .call("get_props", json!({ "id": entity_id }))
                .await?;
            let props = serde_json::from_value::<BTreeMap<String, Value>>(val).unwrap_or_default();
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
            let _ = self
                .require_client()?
                .call(
                    "set_prop",
                    json!({ "id": entity_id, "key": key, "value": value }),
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
            let mut seen = std::collections::HashSet::new();
            for id in ids {
                if !seen.insert(id) {
                    continue;
                }
                match self
                    .require_client()?
                    .call("get_props", json!({ "id": id }))
                    .await
                {
                    Ok(val) => {
                        if let Ok(props) = serde_json::from_value::<BTreeMap<String, Value>>(val) {
                            if let Some(e) = self.entities.iter_mut().find(|e| e.id == id) {
                                for (k, v) in &props {
                                    e.properties.insert(k.clone(), v.clone());
                                }
                            }
                            out.insert(id, props);
                        }
                    }
                    Err(e)
                        if matches!(
                            e.code,
                            DiagnosticCode::Detached | DiagnosticCode::TransportError
                        ) =>
                    {
                        return Err(e);
                    }
                    Err(_) => {}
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
        let target_str = target
            .parse::<EntityRef>()
            .map(|r| r.entity_id.to_string())
            .unwrap_or_else(|_| target.to_string());
        let method = method.to_string();
        let args = args.to_vec();
        Box::pin(async move {
            let res = self
                .require_client()?
                .call(
                    "invoke",
                    json!({ "target": target_str, "method": method, "args": args }),
                )
                .await?;
            Ok(AdapterDispatch::Handled(res))
        })
    }

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        let ui = self.ui_nodes.clone();
        let src = self.caps.ui;
        Box::pin(async move {
            if src == CapabilitySource::CoreDefault {
                Ok(AdapterDispatch::UseCoreDefault)
            } else {
                Ok(AdapterDispatch::Handled(ui))
            }
        })
    }

    fn ui_action(&mut self, ui_id: u64, op: &UiActionOp) -> AdapterFuture<'_, AdapterResult<()>> {
        let src = self.caps.ui;
        let op = op.clone();
        Box::pin(async move {
            if src == CapabilitySource::CoreDefault {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            let _ = self
                .require_client()?
                .call("ui_action", json!({ "id": ui_id, "op": op }))
                .await?;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn send_input(&mut self, event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        let src = self.caps.input;
        let gamepad_supported = self.gamepad_supported;
        let event = event.clone();
        Box::pin(async move {
            if !gamepad_supported
                && matches!(
                    event,
                    InputEvent::GamepadAxis { .. } | InputEvent::GamepadButton { .. }
                )
            {
                return Ok(AdapterDispatch::Unsupported(
                    "gamepad input is unsupported by this plugin".into(),
                ));
            }
            if src == CapabilitySource::CoreDefault {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            let _ = self
                .require_client()?
                .call("send_input", json!({ "event": event }))
                .await?;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        let src = self.caps.renderer;
        Box::pin(async move {
            if src == CapabilitySource::CoreDefault {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            let val = self
                .require_client()?
                .call("capture_frame", json!({}))
                .await?;
            let payload: PluginFramePayload =
                serde_json::from_value(val).map_err(|e| GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!("invalid capture_frame payload: {e}"),
                    target: None,
                })?;
            match payload {
                PluginFramePayload::SharedMemory {
                    name,
                    width,
                    height,
                    byte_len,
                } => {
                    let bytes = read_shm_or_file(&name, width, height, byte_len)?;
                    Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                        width,
                        height,
                        bytes,
                    }))
                }
                PluginFramePayload::FilePath { path, .. } => {
                    let raw = std::fs::read(&path).map_err(|e| GameDiagnostic {
                        code: DiagnosticCode::EngineError,
                        message: format!("read plugin frame {path}: {e}"),
                        target: None,
                    })?;
                    let frame = decode_image_to_frame(&raw).map_err(|e| GameDiagnostic {
                        code: DiagnosticCode::EngineError,
                        message: e.to_string(),
                        target: None,
                    })?;
                    Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                        width: frame.width,
                        height: frame.height,
                        bytes: frame.rgba,
                    }))
                }
                other => Ok(AdapterDispatch::Handled(FrameCapture::External(other))),
            }
        })
    }

    fn capture_buffers(
        &mut self,
        kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        let deep = self.caps.deep_buffers;
        let kinds = kinds.to_vec();
        Box::pin(async move {
            if !deep {
                return Ok(AdapterDispatch::Unsupported(
                    "deep_buffers not advertised by plugin/SDK capabilities".into(),
                ));
            }
            let val = self
                .require_client()?
                .call("capture_buffers", json!({ "kinds": kinds }))
                .await?;
            let mut out = Vec::new();
            if let Some(items) = val.get("buffers").and_then(Value::as_array) {
                for item in items {
                    let kind_val = item.get("kind").cloned().ok_or_else(|| GameDiagnostic {
                        code: DiagnosticCode::EngineError,
                        message: "buffer entry missing required 'kind' field".into(),
                        target: None,
                    })?;
                    let kind: BufferKind =
                        serde_json::from_value(kind_val).map_err(|e| GameDiagnostic {
                            code: DiagnosticCode::EngineError,
                            message: format!("invalid buffer kind in capture_buffers: {e}"),
                            target: None,
                        })?;
                    let frame_val = item.get("frame").ok_or_else(|| GameDiagnostic {
                        code: DiagnosticCode::EngineError,
                        message: "buffer entry missing required 'frame' field".into(),
                        target: None,
                    })?;
                    let payload: PluginFramePayload = serde_json::from_value(frame_val.clone())
                        .map_err(|e| GameDiagnostic {
                            code: DiagnosticCode::EngineError,
                            message: format!("invalid buffer frame payload: {e}"),
                            target: None,
                        })?;
                    let frame = match payload {
                        PluginFramePayload::FilePath { path, .. } => {
                            let raw = std::fs::read(&path).map_err(|e| GameDiagnostic {
                                code: DiagnosticCode::EngineError,
                                message: format!("read buffer file {path}: {e}"),
                                target: None,
                            })?;
                            let decoded =
                                decode_image_to_frame(&raw).map_err(|e| GameDiagnostic {
                                    code: DiagnosticCode::EngineError,
                                    message: e.to_string(),
                                    target: None,
                                })?;
                            FrameCapture::Rgba {
                                width: decoded.width,
                                height: decoded.height,
                                bytes: decoded.rgba,
                            }
                        }
                        PluginFramePayload::SharedMemory {
                            name,
                            width,
                            height,
                            byte_len,
                        } => {
                            let bytes = read_shm_or_file(&name, width, height, byte_len)?;
                            FrameCapture::Rgba {
                                width,
                                height,
                                bytes,
                            }
                        }
                        other => FrameCapture::External(other),
                    };
                    out.push(BufferCapture { kind, frame });
                }
            }
            Ok(AdapterDispatch::Handled(out))
        })
    }

    fn set_debug_draw(&mut self, mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let _ = self
                .require_client()?
                .call("set_debug_draw", json!({ "mode": mode }))
                .await?;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let clock = self.clock.clone();
        let core = self.caps.clock == CapabilitySource::CoreDefault;
        Box::pin(async move {
            if core {
                Ok(AdapterDispatch::UseCoreDefault)
            } else {
                Ok(AdapterDispatch::Handled(clock))
            }
        })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let op = op.clone();
        let core = self.caps.clock == CapabilitySource::CoreDefault;
        Box::pin(async move {
            if core {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            let val = self
                .require_client()?
                .call("clock_op", json!({ "op": op }))
                .await?;
            if let Ok(clk) = serde_json::from_value::<ClockState>(val) {
                self.clock = clk;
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

    fn audio_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<AudioSnapshot>> {
        Box::pin(async move {
            if self.audio_snapshot_rpc {
                let response = self
                    .require_client()?
                    .call("audio_snapshot", json!({}))
                    .await?;
                return serde_json::from_value::<AudioSnapshot>(response)
                    .map(AdapterDispatch::Handled)
                    .map_err(|err| GameDiagnostic {
                        code: DiagnosticCode::EngineError,
                        message: format!("invalid audio_snapshot payload: {err}"),
                        target: None,
                    });
            }
            if let Some(snap) = self.audio.clone() {
                Ok(AdapterDispatch::Handled(snap))
            } else {
                Ok(AdapterDispatch::UseCoreDefault)
            }
        })
    }

    fn audio_set_muted(&mut self, muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            match self
                .require_client()?
                .call("audio_set_muted", json!({ "muted": muted }))
                .await
            {
                Ok(_) => {
                    if let Some(ref mut a) = self.audio {
                        a.muted = muted;
                    }
                    Ok(AdapterDispatch::Handled(()))
                }
                Err(e)
                    if e.message.contains("-32601")
                        || e.message.contains("not found")
                        || e.message.contains("unknown SDK method") =>
                {
                    Ok(AdapterDispatch::Unsupported(
                        "SDK peer does not implement audio_set_muted".into(),
                    ))
                }
                Err(e) => Err(e),
            }
        })
    }
}

/// Shell-style argument splitter supporting `'...'`, `"..."`, and `\` escapes for `stdio://` targets.
fn split_quoted_args(input: &str) -> Result<Vec<String>, GameDiagnostic> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut has_token = false;

    for ch in input.chars() {
        if escaped {
            if in_double && !matches!(ch, '"' | '\\' | '$' | '`') {
                // Keep literal backslash inside double quotes (e.g. Windows paths).
                cur.push('\\');
            }
            cur.push(ch);
            escaped = false;
            has_token = true;
            continue;
        }
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                cur.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => in_double = false,
                '\\' => escaped = true,
                _ => cur.push(ch),
            }
            continue;
        }
        match ch {
            '\\' => {
                escaped = true;
                has_token = true;
            }
            '\'' => {
                in_single = true;
                has_token = true;
            }
            '"' => {
                in_double = true;
                has_token = true;
            }
            c if c.is_whitespace() => {
                if has_token {
                    out.push(std::mem::take(&mut cur));
                    has_token = false;
                }
            }
            _ => {
                cur.push(ch);
                has_token = true;
            }
        }
    }
    if in_single || in_double || escaped {
        return Err(GameDiagnostic {
            code: DiagnosticCode::InvalidQuery,
            message: format!("unterminated quote or escape in stdio:// command '{input}'"),
            target: None,
        });
    }
    if has_token {
        out.push(cur);
    }
    Ok(out)
}

const MAX_SHM_FRAME_BYTES: usize = 256 * 1024 * 1024;

/// Read an RGBA frame from a file path or POSIX `shm_open` shared-memory object, validating exact dimensions.
fn read_shm_or_file(
    name: &str,
    width: u32,
    height: u32,
    byte_len: usize,
) -> Result<Vec<u8>, GameDiagnostic> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: format!("invalid shared-memory frame dimensions {width}x{height}"),
            target: None,
        })?;
    if expected == 0 || expected > MAX_SHM_FRAME_BYTES || byte_len < expected {
        return Err(GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: format!(
                "invalid shm byte_len {byte_len} for {width}x{height} RGBA (need {expected})"
            ),
            target: None,
        });
    }

    let file_res = (|| -> Result<Vec<u8>, std::io::Error> {
        use std::io::Read as _;
        let file = std::fs::File::open(name)?;
        let meta = file.metadata()?;
        if (meta.len() as usize) < expected {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                format!("file size {} < {expected}", meta.len()),
            ));
        }
        let mut buf = vec![0u8; expected];
        let mut limited = file.take(expected as u64);
        limited.read_exact(&mut buf)?;
        Ok(buf)
    })();

    let bytes = match file_res {
        Ok(b) => b,
        Err(file_err) => {
            #[cfg(unix)]
            {
                read_posix_shm(name, expected).map_err(|shm_err| GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!(
                        "read shared-memory frame {name}: file={file_err}; shm_open={shm_err}"
                    ),
                    target: None,
                })?
            }
            #[cfg(not(unix))]
            {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!("read shared-memory frame {name}: {file_err}"),
                    target: None,
                });
            }
        }
    };

    if bytes.len() < expected {
        return Err(GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: format!("truncated shm frame {name}: {} < {expected}", bytes.len()),
            target: None,
        });
    }
    Ok(bytes)
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn read_posix_shm(name: &str, needed: usize) -> Result<Vec<u8>, String> {
    use std::ffi::{CString, c_void};
    use std::os::fd::FromRawFd;

    const PROT_READ: i32 = 1;
    const MAP_SHARED: i32 = 1;
    const MAP_FAILED: *mut c_void = usize::MAX as *mut c_void;

    unsafe extern "C" {
        fn shm_open(name: *const std::ffi::c_char, oflag: i32, ...) -> i32;
        fn mmap(
            addr: *mut c_void,
            length: usize,
            prot: i32,
            flags: i32,
            fd: i32,
            offset: i64,
        ) -> *mut c_void;
        fn munmap(addr: *mut c_void, length: usize) -> i32;
    }

    let shm_name = if name.starts_with('/') {
        name.to_string()
    } else {
        format!("/{name}")
    };
    let c_name = CString::new(shm_name).map_err(|_| "shm name contains NUL".to_string())?;
    // SAFETY: Variadic POSIX `shm_open` with `O_RDONLY = 0` and mode `0u32`.
    let fd = unsafe { shm_open(c_name.as_ptr(), 0, 0u32) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error().to_string());
    }
    // SAFETY: `fd` is an owned descriptor returned by `shm_open`; `File` closes it on drop
    // and provides portable `fstat` metadata across macOS and Linux.
    let file = unsafe { std::fs::File::from_raw_fd(fd) };
    let meta = file.metadata().map_err(|e| format!("fstat shm: {e}"))?;
    if (meta.len() as usize) < needed {
        return Err(format!(
            "truncated POSIX shm object: {} < {needed}",
            meta.len()
        ));
    }
    // SAFETY: `needed <= meta.len()`, mapping read-only shared view of `fd`.
    let ptr = unsafe { mmap(std::ptr::null_mut(), needed, PROT_READ, MAP_SHARED, fd, 0) };
    if ptr.is_null() || ptr == MAP_FAILED {
        return Err(format!(
            "mmap shm failed: {}",
            std::io::Error::last_os_error()
        ));
    }
    // SAFETY: `ptr` is valid for `needed` readable bytes until `munmap`.
    let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), needed).to_vec() };
    unsafe {
        munmap(ptr, needed);
    }
    Ok(bytes)
}
