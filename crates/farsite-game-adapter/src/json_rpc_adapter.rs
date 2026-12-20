//! Shared JSON-RPC-backed [`SdkAdapter`] (custom C/C++/SDL3/ImGui/RmlUi/Rust/Lua/Python
//! dev SDKs) and [`ExternalPluginAdapter`] (out-of-process third-party engine plugins such
//! as Bevy BRP).

use crate::rpc::JsonRpcClient;
use crate::{
    AdapterDispatch, AdapterFuture, AdapterResult, EngineAdapter, EntityIdTable,
    ExternalPluginManifest, FrameCapture, LogRingBuffer, RaycastHit,
};
use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_proto::{
    CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState, DiagnosticCode, EntityRef,
    GameDiagnostic, GameEngineKind, InputEvent, LaunchConfig, LogEntry, LogLevel, PerfMetrics,
    PluginFramePayload, TargetInfo, UiActionOp, UiNode, WorldEntity,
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
        let res = self.require_client()?.call("handshake", json!({})).await?;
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
        if let Some(logs) = val.get("logs").and_then(Value::as_array) {
            for item in logs {
                if let Ok(entry) = serde_json::from_value::<LogEntry>(item.clone()) {
                    self.logs.push_entry(entry);
                } else if let Some(msg) = item.get("message").and_then(Value::as_str) {
                    let lvl = match item.get("level").and_then(Value::as_str).unwrap_or("info") {
                        "error" => LogLevel::Error,
                        "warn" => LogLevel::Warn,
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
            let client = if path.extension().and_then(|e| e.to_str()) == Some("json") && path.is_file() {
                let raw = std::fs::read_to_string(path).map_err(|e| GameDiagnostic {
                    code: DiagnosticCode::InvalidQuery,
                    message: format!("read plugin manifest {}: {e}", path.display()),
                    target: None,
                })?;
                let manifest: ExternalPluginManifest = serde_json::from_str(&raw).map_err(|e| {
                    GameDiagnostic {
                        code: DiagnosticCode::InvalidQuery,
                        message: format!("parse plugin manifest: {e}"),
                        target: None,
                    }
                })?;
                self.caps = manifest.capabilities;
                JsonRpcClient::spawn_stdio(&manifest.command, &manifest.args)?
            } else {
                JsonRpcClient::spawn_stdio(&config.target_path, &config.args)?
            };
            self.client = Some(client);
            self.handshake(format!("plugin://{}", config.target_path)).await
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let stripped = raw.strip_prefix("plugin://").unwrap_or(&raw);
            let client = if let Some(cmd_line) = stripped.strip_prefix("stdio://") {
                let mut parts = cmd_line.split_whitespace();
                let cmd = parts.next().ok_or_else(|| GameDiagnostic {
                    code: DiagnosticCode::InvalidQuery,
                    message: "empty stdio:// plugin command".into(),
                    target: None,
                })?;
                let args: Vec<String> = parts.map(str::to_string).collect();
                JsonRpcClient::spawn_stdio(cmd, &args)?
            } else if Path::new(stripped).extension().and_then(|e| e.to_str()) == Some("json")
                && Path::new(stripped).is_file()
            {
                let raw_manifest = std::fs::read_to_string(stripped).map_err(|e| GameDiagnostic {
                    code: DiagnosticCode::InvalidQuery,
                    message: format!("read manifest {stripped}: {e}"),
                    target: None,
                })?;
                let m: ExternalPluginManifest = serde_json::from_str(&raw_manifest).map_err(|e| {
                    GameDiagnostic {
                        code: DiagnosticCode::InvalidQuery,
                        message: format!("parse manifest: {e}"),
                        target: None,
                    }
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
                .call("set_prop", json!({ "id": entity_id, "key": key, "value": value }))
                .await?;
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
        let target_str = target
            .parse::<EntityRef>()
            .map(|r| r.entity_id.to_string())
            .unwrap_or_else(|_| target.to_string());
        let method = method.to_string();
        let args = args.to_vec();
        Box::pin(async move {
            let res = self
                .require_client()?
                .call("invoke", json!({ "target": target_str, "method": method, "args": args }))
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

    fn ui_action(
        &mut self,
        ui_id: u64,
        op: &UiActionOp,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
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
        let event = event.clone();
        Box::pin(async move {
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
            let val = self.require_client()?.call("capture_frame", json!({})).await?;
            let payload: PluginFramePayload = serde_json::from_value(val).map_err(|e| GameDiagnostic {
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
                    let bytes = std::fs::read(&name).map_err(|e| GameDiagnostic {
                        code: DiagnosticCode::EngineError,
                        message: format!("read shared-memory frame {name}: {e}"),
                        target: None,
                    })?;
                    if bytes.len() < byte_len {
                        return Err(GameDiagnostic {
                            code: DiagnosticCode::EngineError,
                            message: format!("truncated shm frame: {} < {byte_len}", bytes.len()),
                            target: None,
                        });
                    }
                    Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                        width,
                        height,
                        bytes: bytes[..byte_len].to_vec(),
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

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let c = self.clock.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(c)) })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let op = op.clone();
        Box::pin(async move {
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
}
