//! Shared JSON-RPC-backed [`SdkAdapter`] (custom C/C++/SDL3/ImGui/RmlUi/Rust/Lua/Python
//! dev SDKs) and [`ExternalPluginAdapter`] (out-of-process third-party engine plugins such
//! as Bevy BRP).

use crate::rpc::JsonRpcClient;
use crate::{
    AdapterDispatch, AdapterFuture, AdapterResult, BufferCapture, EngineAdapter, EntityIdTable,
    ExternalPluginManifest, FrameCapture, LogRingBuffer, RaycastHit, resolve_localhost_peer_pid,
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
use std::sync::Arc;

type PidResolverFn = Arc<dyn Fn(u16) -> Option<u32> + Send + Sync>;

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
    clock: Option<ClockState>,
    entities: Vec<WorldEntity>,
    ui_nodes: Vec<UiNode>,
    camera: Option<CameraState>,
    perf: Option<PerfMetrics>,
    audio: Option<AudioSnapshot>,
    audio_snapshot_rpc: bool,
    gamepad_supported: bool,
    sdk_language: Option<String>,
    framework: Option<String>,
    ui_middleware: Option<String>,
    sdk_hints: BTreeMap<String, String>,
    pid_resolver: PidResolverFn,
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
            clock: None,
            entities: Vec::new(),
            ui_nodes: Vec::new(),
            camera: None,
            perf: None,
            audio: None,
            audio_snapshot_rpc: false,
            gamepad_supported: true,
            sdk_language: None,
            framework: None,
            ui_middleware: None,
            sdk_hints: BTreeMap::new(),
            pid_resolver: Arc::new(resolve_localhost_peer_pid),
        }
    }

    /// Override the localhost port -> PID resolver (used by deterministic bridge tests).
    pub fn with_pid_resolver<F>(mut self, resolver: F) -> Self
    where
        F: Fn(u16) -> Option<u32> + Send + Sync + 'static,
    {
        self.pid_resolver = Arc::new(resolver);
        self
    }

    fn require_client(&mut self) -> Result<&mut JsonRpcClient, GameDiagnostic> {
        self.client.as_mut().ok_or_else(|| GameDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("{:?} adapter is not attached", self.kind),
            target: None,
        })
    }

    async fn handshake(
        &mut self,
        endpoint: String,
        supplied_game_endpoint: Option<String>,
    ) -> Result<TargetInfo, GameDiagnostic> {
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
        self.sdk_language = res
            .get("language")
            .and_then(Value::as_str)
            .and_then(|s| sanitize_handshake_str(s, 32));
        self.framework = res
            .get("framework")
            .and_then(Value::as_str)
            .and_then(|s| sanitize_handshake_str(s, 32));
        self.ui_middleware = res
            .get("ui")
            .and_then(Value::as_str)
            .and_then(|s| sanitize_handshake_str(s, 32));
        self.sdk_hints = res
            .get("hints")
            .and_then(Value::as_object)
            .map(|obj| {
                obj.iter()
                    .take(32)
                    .filter_map(|(k, v)| {
                        let key = sanitize_handshake_str(k, 64)?;
                        let val = v.as_str().and_then(|s| sanitize_handshake_str(s, 256))?;
                        Some((key, val))
                    })
                    .collect()
            })
            .unwrap_or_default();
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

        // Explicit handshake `pid` is always authoritative.
        let explicit_pid = res
            .get("pid")
            .and_then(Value::as_u64)
            .filter(|&p| p > 0)
            .map(|p| p as u32);

        let pid = if explicit_pid.is_some() || res["pid_unverified"] == true {
            explicit_pid
        } else {
            // Only resolve from a separately supplied localhost game engine endpoint;
            // never use the plugin process PID or the plugin's own JSON-RPC port.
            let game_ep = res
                .get("game_endpoint")
                .or_else(|| res.get("engine_endpoint"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or(supplied_game_endpoint);
            let plugin_pid = self.client.as_ref().and_then(JsonRpcClient::child_pid);
            let plugin_rpc_port = self.client.as_ref().and_then(JsonRpcClient::rpc_port);
            game_ep
                .as_deref()
                .and_then(parse_localhost_endpoint_port)
                .filter(|&port| Some(port) != plugin_rpc_port)
                .and_then(|port| (self.pid_resolver)(port))
                .filter(|&p| p > 0 && Some(p) != plugin_pid)
        };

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

    /// Return the optional `(language, framework, ui)` metadata advertised during `handshake`.
    pub fn sdk_metadata(&self) -> (Option<&str>, Option<&str>, Option<&str>) {
        (
            self.sdk_language.as_deref(),
            self.framework.as_deref(),
            self.ui_middleware.as_deref(),
        )
    }

    /// Format an actionable `Unsupported` diagnostic using peer-advertised `hints` when present,
    /// falling back to a generic SDK hint + fallback without hardcoding framework internals here.
    fn unsupported_message(&self, capability: &str, detail: &str) -> String {
        if self.kind != GameEngineKind::Sdk {
            return detail.to_string();
        }
        let lang = self.sdk_language.as_deref().unwrap_or("sdk");
        let ctx = match (self.framework.as_deref(), self.ui_middleware.as_deref()) {
            (Some(f), Some(u)) => format!(" [language={lang}, framework={f}, ui={u}]"),
            (Some(f), None) => format!(" [language={lang}, framework={f}]"),
            (None, Some(u)) => format!(" [language={lang}, ui={u}]"),
            (None, None) => format!(" [language={lang}]"),
        };
        let fallback = match capability {
            "set_debug_draw" => "Use `farsite-game shot` or `farsite-game entities` to inspect state without debug overlays.",
            "audio_set_muted" => "Use `farsite-game audio` to inspect live OS per-process audio telemetry without muting.",
            "scene_load" => "Use `farsite-game invoke <target> <method>` if your game exposes a custom level switcher.",
            "console" => "Use `farsite-game invoke <target> <method>` for structured dev commands.",
            "clock_op" | "clock" => "Run real-time verification with `farsite-game wait` instead of deterministic clock stepping.",
            "perf" => "Process CPU/RAM telemetry remains available via Core OS fallback.",
            _ => "Check `farsite-game capabilities` to see which capabilities are active natively vs. via OS Core fallback.",
        };
        let hint = self
            .sdk_hints
            .get(capability)
            .map(String::as_str)
            .unwrap_or(match capability {
                "scene_load" => "Register a `scene_load` RPC handler or expose a level-loading `invoke` command in your SDK.",
                "console" => "Register a `console` RPC handler or expose commands via `invoke` in your SDK.",
                _ => "Wire the corresponding callback in your base SDK or framework module (see `sdks/README.md`).",
            });
        format!("{detail}{ctx}. Hint: {hint} Fallback: {fallback}")
    }

    fn ingest_snapshot(&mut self, val: &Value) {
        if let Some(scene) = val.get("scene").and_then(Value::as_str) {
            if scene != self.scene_name && !self.entities.is_empty() {
                self.scene_epoch += 1;
            }
            self.scene_name = scene.to_string();
        }
        // Preserve distinction between an omitted/null sample and a valid zero-valued sample.
        self.clock = match val.get("clock") {
            Some(clk) if !clk.is_null() => serde_json::from_value::<ClockState>(clk.clone()).ok(),
            _ => None,
        };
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
        // Preserve distinction between an omitted/null perf sample and a valid zero-valued sample.
        self.perf = match val.get("perf") {
            Some(perf) if !perf.is_null() => {
                serde_json::from_value::<PerfMetrics>(perf.clone()).ok()
            }
            _ => None,
        };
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
            let mut supplied_game_endpoint = None;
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
                    supplied_game_endpoint = manifest.game_endpoint;
                    JsonRpcClient::spawn_stdio(&manifest.command, &manifest.args)?
                } else {
                    JsonRpcClient::spawn_stdio(&config.target_path, &config.args)?
                };
            self.client = Some(client);
            self.handshake(
                format!("plugin://{}", config.target_path),
                supplied_game_endpoint,
            )
            .await
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let (base_raw, query_game_endpoint) = split_game_endpoint_query(&raw);
            let stripped = base_raw.strip_prefix("plugin://").unwrap_or(base_raw);
            let mut supplied_game_endpoint = query_game_endpoint;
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
                if supplied_game_endpoint.is_none() {
                    supplied_game_endpoint = m.game_endpoint;
                }
                JsonRpcClient::spawn_stdio(&m.command, &m.args)?
            } else {
                JsonRpcClient::connect_tcp(stripped).await?
            };
            self.client = Some(client);
            self.handshake(raw, supplied_game_endpoint).await
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            if let Some(mut c) = self.client.take() {
                c.shutdown().await;
            }
            self.target = None;
            self.clock = None;
            self.perf = None;
            self.audio = None;
            self.camera = None;
            self.entities.clear();
            self.ui_nodes.clear();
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
            let val = match self
                .require_client()?
                .call("raycast", json!({ "x": x, "y": y }))
                .await
            {
                Ok(v) => v,
                Err(e) if is_rpc_method_not_found(&e) => {
                    return Ok(AdapterDispatch::Unsupported(
                        "SDK/plugin peer does not implement raycast".into(),
                    ));
                }
                Err(e) => return Err(e),
            };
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
                    InputEvent::GamepadAxis { .. }
                        | InputEvent::GamepadButton { .. }
                        | InputEvent::GamepadState { .. }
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
            match self
                .require_client()?
                .call("set_debug_draw", json!({ "mode": mode }))
                .await
            {
                Ok(_) => Ok(AdapterDispatch::Handled(())),
                Err(e) if is_rpc_method_not_found(&e) => Ok(AdapterDispatch::Unsupported(
                    self.unsupported_message(
                        "set_debug_draw",
                        "SDK/plugin peer does not implement set_debug_draw",
                    ),
                )),
                Err(e) => Err(e),
            }
        })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let src = self.caps.clock;
        let clk = self.clock.clone();
        Box::pin(async move {
            if src == CapabilitySource::CoreDefault {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            match clk {
                Some(c) => Ok(AdapterDispatch::Handled(c)),
                None => Ok(AdapterDispatch::Unsupported(
                    "clock sample unavailable: snapshot omitted clock data".into(),
                )),
            }
        })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let src = self.caps.clock;
        let op = op.clone();
        Box::pin(async move {
            if src == CapabilitySource::CoreDefault {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            let val = match self
                .require_client()?
                .call("clock_op", json!({ "op": op }))
                .await
            {
                Ok(v) => v,
                Err(e) if is_rpc_method_not_found(&e) => {
                    return Ok(AdapterDispatch::Unsupported(
                        "SDK/plugin peer does not implement clock_op".into(),
                    ));
                }
                Err(e) => return Err(e),
            };
            if !val.is_null()
                && let Ok(clk) = serde_json::from_value::<ClockState>(val)
            {
                self.clock = Some(clk.clone());
                return Ok(AdapterDispatch::Handled(clk));
            }
            match self.clock.clone() {
                Some(clk) => Ok(AdapterDispatch::Handled(clk)),
                None => Ok(AdapterDispatch::Unsupported(
                    "clock sample unavailable: clock_op returned no clock state".into(),
                )),
            }
        })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        let src = self.caps.telemetry;
        let logs = self.logs.drain_since(since_seq);
        Box::pin(async move {
            if src == CapabilitySource::CoreDefault {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            Ok(AdapterDispatch::Handled(logs))
        })
    }

    fn perf_metrics(&mut self) -> AdapterFuture<'_, AdapterResult<PerfMetrics>> {
        let src = self.caps.telemetry;
        let p = self.perf.clone();
        Box::pin(async move {
            if src == CapabilitySource::CoreDefault {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            match p {
                Some(perf) => Ok(AdapterDispatch::Handled(perf)),
                None => Ok(AdapterDispatch::Unsupported(
                    "perf sample unavailable: snapshot omitted perf data".into(),
                )),
            }
        })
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
                Err(e) if is_rpc_method_not_found(&e) => Ok(AdapterDispatch::Unsupported(
                    self.unsupported_message(
                        "audio_set_muted",
                        "SDK peer does not implement audio_set_muted",
                    ),
                )),
                Err(e) => Err(e),
            }
        })
    }

    fn audio_capture(
        &mut self,
        duration_ms: u64,
    ) -> AdapterFuture<'_, AdapterResult<crate::AudioCapture>> {
        Box::pin(async move {
            match self
                .require_client()?
                .call("audio_capture", json!({ "duration_ms": duration_ms }))
                .await
            {
                Ok(val) => {
                    if let Ok(cap) = serde_json::from_value::<crate::AudioCapture>(val) {
                        Ok(AdapterDispatch::Handled(cap))
                    } else {
                        Ok(AdapterDispatch::UseCoreDefault)
                    }
                }
                Err(e) if is_rpc_method_not_found(&e) => Ok(AdapterDispatch::UseCoreDefault),
                Err(e) => Err(e),
            }
        })
    }

    fn scene_load(&mut self, path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        let path = path.to_string();
        Box::pin(async move {
            match self
                .require_client()?
                .call("scene_load", json!({ "path": path }))
                .await
            {
                Ok(_) => Ok(AdapterDispatch::Handled(())),
                Err(e) if is_rpc_method_not_found(&e) => Ok(AdapterDispatch::Unsupported(
                    self.unsupported_message(
                        "scene_load",
                        "SDK peer does not implement scene_load",
                    ),
                )),
                Err(e) => Err(e),
            }
        })
    }

    fn console_command(&mut self, command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        let command = command.to_string();
        Box::pin(async move {
            match self
                .require_client()?
                .call("console", json!({ "command": command }))
                .await
            {
                Ok(val) => Ok(AdapterDispatch::Handled(val)),
                Err(e) if is_rpc_method_not_found(&e) => Ok(AdapterDispatch::Unsupported(
                    self.unsupported_message("console", "SDK peer does not implement console"),
                )),
                Err(e) => Err(e),
            }
        })
    }
}

fn is_rpc_method_not_found(e: &GameDiagnostic) -> bool {
    e.message.contains("-32601")
        || e.message.contains("method not found")
        || e.message.contains("unknown SDK method")
}

fn sanitize_handshake_str(raw: &str, max_len: usize) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|&c| c >= ' ' && c != '\x7f')
        .take(max_len)
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Split optional `?game_endpoint=...` or `?engine_endpoint=...` query parameter from an attach target.
fn split_game_endpoint_query(raw: &str) -> (&str, Option<String>) {
    let Some((base, query)) = raw.rsplit_once('?') else {
        return (raw, None);
    };
    let mut found = None;
    for pair in query.split('&') {
        if let Some(v) = pair
            .strip_prefix("game_endpoint=")
            .or_else(|| pair.strip_prefix("engine_endpoint="))
            && !v.trim().is_empty()
        {
            found = Some(v.trim().to_string());
            break;
        }
    }
    if found.is_some() {
        (base, found)
    } else {
        (raw, None)
    }
}

/// Extract a port number strictly from a localhost endpoint (`127.0.0.1`, `localhost`, or `[::1]`).
/// Returns `None` for non-localhost hosts or malformed/missing ports.
fn parse_localhost_endpoint_port(endpoint: &str) -> Option<u16> {
    let trimmed = endpoint.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_scheme = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(trimmed);
    let authority = without_scheme.split(['/', '?', '#']).next()?;
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, port_part) = rest.split_once("]:")?;
        if host != "::1" {
            return None;
        }
        return port_part.parse::<u16>().ok().filter(|&p| p > 0);
    }
    let (host, port_part) = authority.rsplit_once(':')?;
    if !matches!(
        host.to_ascii_lowercase().as_str(),
        "127.0.0.1" | "localhost"
    ) {
        return None;
    }
    port_part.parse::<u16>().ok().filter(|&p| p > 0)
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU16, Ordering};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    async fn spawn_mock_rpc_peer(handshake: Value, snapshots: Vec<Value>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        tokio::spawn(async move {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let (r, mut w) = stream.into_split();
            let mut lines = BufReader::new(r).lines();
            let mut snap_idx = 0usize;
            while let Ok(Some(line)) = lines.next_line().await {
                let req: Value = serde_json::from_str(&line).unwrap_or_default();
                let id = req.get("id").and_then(Value::as_u64).unwrap_or(1);
                let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                let resp = match method {
                    "handshake" => json!({ "id": id, "result": handshake }),
                    "snapshot" => {
                        let s = snapshots
                            .get(snap_idx)
                            .or_else(|| snapshots.last())
                            .cloned()
                            .unwrap_or_else(|| json!({ "scene": "Main", "entities": [] }));
                        snap_idx += 1;
                        json!({ "id": id, "result": s })
                    }
                    _ => json!({
                        "id": id,
                        "error": { "code": -32601, "message": "method not found" }
                    }),
                };
                let mut out = serde_json::to_string(&resp).unwrap();
                out.push('\n');
                if w.write_all(out.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        addr
    }

    #[tokio::test]
    async fn explicit_handshake_pid_takes_precedence_over_game_endpoint_lookup() {
        let probed_port = Arc::new(AtomicU16::new(0));
        let probed_bg = Arc::clone(&probed_port);
        let addr = spawn_mock_rpc_peer(
            json!({
                "title": "ExplicitPidGame",
                "pid": 4242,
                "game_endpoint": "http://127.0.0.1:8001",
            }),
            vec![json!({ "scene": "Main", "entities": [] })],
        )
        .await;

        let mut adapter = ExternalPluginAdapter::new_external().with_pid_resolver(move |port| {
            probed_bg.store(port, Ordering::SeqCst);
            Some(9999)
        });
        let info = adapter.attach(&format!("plugin://{addr}")).await.unwrap();
        assert_eq!(info.pid, Some(4242));
        assert_eq!(probed_port.load(Ordering::SeqCst), 0);
        adapter.detach().await.unwrap();
    }

    #[tokio::test]
    async fn omits_pid_resolves_only_from_separate_localhost_game_endpoint() {
        let probed_port = Arc::new(AtomicU16::new(0));
        let probed_bg = Arc::clone(&probed_port);
        let addr = spawn_mock_rpc_peer(
            json!({
                "title": "ResolvedPidGame",
                "game_endpoint": "http://127.0.0.1:8001",
            }),
            vec![json!({ "scene": "Main", "entities": [] })],
        )
        .await;

        let mut adapter = ExternalPluginAdapter::new_external().with_pid_resolver(move |port| {
            probed_bg.store(port, Ordering::SeqCst);
            (port == 8001).then_some(5150)
        });
        let info = adapter.attach(&format!("plugin://{addr}")).await.unwrap();
        assert_eq!(info.pid, Some(5150));
        assert_eq!(probed_port.load(Ordering::SeqCst), 8001);
        adapter.detach().await.unwrap();
    }

    fn plugin_capabilities(clock: &str, telemetry: &str) -> serde_json::Value {
        json!({
            "lifecycle": "engine_native",
            "scene": "engine_native",
            "ui": "core_default",
            "input": "core_default",
            "renderer": "core_default",
            "clock": clock,
            "telemetry": telemetry,
            "deep_buffers": false,
            "invoke": false,
            "single_step": false
        })
    }

    async fn assert_clock_and_perf_unsupported(adapter: &mut ExternalPluginAdapter) {
        adapter.sync_snapshot().await.unwrap();
        assert!(matches!(
            adapter.clock_state().await.unwrap(),
            AdapterDispatch::Unsupported(_)
        ));
        assert!(matches!(
            adapter.perf_metrics().await.unwrap(),
            AdapterDispatch::Unsupported(_)
        ));
    }

    #[tokio::test]
    async fn ignores_remote_host_and_keeps_session_attached() {
        let probed_port = Arc::new(AtomicU16::new(0));
        let probed_bg = Arc::clone(&probed_port);
        let addr = spawn_mock_rpc_peer(
            json!({ "title": "NoPidGame", "game_endpoint": "http://192.168.1.50:8001" }),
            vec![json!({ "scene": "Main", "entities": [] })],
        )
        .await;
        let mut adapter = ExternalPluginAdapter::new_external().with_pid_resolver(move |port| {
            probed_bg.store(port, Ordering::SeqCst);
            Some(7777)
        });
        let info = adapter.attach(&format!("plugin://{addr}")).await.unwrap();
        assert_eq!(info.pid, None);
        assert_eq!(probed_port.load(Ordering::SeqCst), 0);
        assert!(matches!(
            adapter.sync_snapshot().await.unwrap(),
            AdapterDispatch::Handled(())
        ));
        adapter.detach().await.unwrap();
    }

    #[tokio::test]
    async fn keeps_session_attached_when_localhost_pid_lookup_fails() {
        let addr = spawn_mock_rpc_peer(
            json!({ "title": "FailedLookupGame" }),
            vec![json!({ "scene": "Main", "entities": [] })],
        )
        .await;
        let mut adapter = ExternalPluginAdapter::new_external().with_pid_resolver(|_| None);
        let info = adapter
            .attach(&format!(
                "plugin://{addr}?game_endpoint=http://127.0.0.1:8002"
            ))
            .await
            .unwrap();
        assert_eq!(info.pid, None);
        assert!(matches!(
            adapter.sync_snapshot().await.unwrap(),
            AdapterDispatch::Handled(())
        ));
        adapter.detach().await.unwrap();
    }

    #[tokio::test]
    async fn rejects_plugin_own_rpc_port_as_game_endpoint() {
        let addr = spawn_mock_rpc_peer(json!({ "title": "SamePortRejected" }), vec![]).await;
        let rpc_port: u16 = addr.rsplit_once(':').unwrap().1.parse().unwrap();
        let probed = Arc::new(AtomicU16::new(0));
        let probed_bg = Arc::clone(&probed);
        let mut adapter = ExternalPluginAdapter::new_external().with_pid_resolver(move |p| {
            probed_bg.store(p, Ordering::SeqCst);
            Some(8888)
        });
        let info = adapter
            .attach(&format!(
                "plugin://{addr}?game_endpoint=127.0.0.1:{rpc_port}"
            ))
            .await
            .unwrap();
        assert_eq!(info.pid, None);
        assert_eq!(probed.load(Ordering::SeqCst), 0);
        adapter.detach().await.unwrap();
    }

    #[tokio::test]
    async fn clock_and_perf_use_core_default_when_declared_core_default() {
        let addr = spawn_mock_rpc_peer(
            json!({
                "title": "CoreDefaultPlugin",
                "capabilities": plugin_capabilities("core_default", "core_default"),
            }),
            vec![json!({ "scene": "Main", "entities": [] })],
        )
        .await;
        let mut adapter = ExternalPluginAdapter::new_external();
        adapter.attach(&format!("plugin://{addr}")).await.unwrap();
        adapter.sync_snapshot().await.unwrap();
        assert!(matches!(
            adapter.clock_state().await.unwrap(),
            AdapterDispatch::UseCoreDefault
        ));
        assert!(matches!(
            adapter.clock_op(&ClockOp::Status).await.unwrap(),
            AdapterDispatch::UseCoreDefault
        ));
        assert!(matches!(
            adapter.perf_metrics().await.unwrap(),
            AdapterDispatch::UseCoreDefault
        ));
        assert!(matches!(
            adapter.drain_logs(0).await.unwrap(),
            AdapterDispatch::UseCoreDefault
        ));
        adapter.detach().await.unwrap();
    }

    async fn assert_zero_clock_and_perf(adapter: &mut ExternalPluginAdapter) {
        adapter.sync_snapshot().await.unwrap();
        let AdapterDispatch::Handled(clk) = adapter.clock_state().await.unwrap() else {
            panic!()
        };
        assert_eq!(
            (clk.tick, clk.sim_time_secs, clk.time_scale, clk.paused),
            (0, 0.0, 0.0, false)
        );
        let AdapterDispatch::Handled(perf) = adapter.perf_metrics().await.unwrap() else {
            panic!()
        };
        assert_eq!(
            (
                perf.fps,
                perf.frame_time_ms,
                perf.draw_calls,
                perf.memory_mb,
                perf.vram_mb
            ),
            (Some(0.0), Some(0.0), Some(0), Some(0.0), Some(0.0))
        );
    }

    #[tokio::test]
    async fn native_clock_and_perf_distinguish_omitted_and_zero_samples() {
        let zero_snap = json!({
            "scene": "Main",
            "entities": [],
            "clock": { "tick": 0, "sim_time_secs": 0.0, "paused": false, "time_scale": 0.0 },
            "perf": { "fps": 0.0, "frame_time_ms": 0.0, "draw_calls": 0, "memory_mb": 0.0, "vram_mb": 0.0 }
        });
        let empty = json!({ "scene": "Main", "entities": [] });
        let addr = spawn_mock_rpc_peer(
            json!({
                "title": "NativeTelemetryPlugin",
                "capabilities": plugin_capabilities("engine_native", "engine_native"),
            }),
            vec![empty.clone(), zero_snap, empty],
        )
        .await;
        let mut adapter = ExternalPluginAdapter::new_external();
        adapter.attach(&format!("plugin://{addr}")).await.unwrap();

        assert_clock_and_perf_unsupported(&mut adapter).await;
        assert_zero_clock_and_perf(&mut adapter).await;
        assert_clock_and_perf_unsupported(&mut adapter).await;
        adapter.detach().await.unwrap();
    }

    #[tokio::test]
    async fn sdk_handshake_metadata_and_actionable_unsupported_hints() {
        let addr = spawn_mock_rpc_peer(
            json!({
                "title": "SDL3CustomGame", "language": "c", "framework": "sdl3", "ui": "imgui",
                "hints": {
                    "set_debug_draw": "Register via `fg_on_set_debug_draw()`.",
                    "audio_set_muted": "Pass `audio_device` to `fg_sdl3_init()`."
                },
                "capabilities": plugin_capabilities("sdk", "sdk"),
            }),
            vec![json!({ "scene": "Main", "entities": [] })],
        )
        .await;
        let mut adapter = SdkAdapter::new_sdk();
        adapter.attach(&format!("sdk://{addr}")).await.unwrap();
        assert_eq!(adapter.sdk_metadata(), (Some("c"), Some("sdl3"), Some("imgui")));

        let AdapterDispatch::Unsupported(msg) = adapter.set_debug_draw(DebugDrawMode::Wireframe).await.unwrap() else {
            panic!("expected Unsupported for set_debug_draw");
        };
        assert!(msg.contains("framework=sdl3") && msg.contains("ui=imgui") && msg.contains("fg_on_set_debug_draw") && msg.contains("Fallback:"));

        let AdapterDispatch::Unsupported(mute_msg) = adapter.audio_set_muted(true).await.unwrap() else {
            panic!("expected Unsupported for audio_set_muted");
        };
        assert!(mute_msg.contains("fg_sdl3_init"));
        adapter.detach().await.unwrap();
    }

    #[tokio::test]
    async fn sdk_handshake_bounds_and_sanitizes_metadata_and_hints() {
        let mut big_hints = serde_json::Map::new();
        for i in 0..50 {
            big_hints.insert(
                format!("cap_{i}"),
                json!(format!("line1\nline2\x1b[31m {}", "x".repeat(400))),
            );
        }
        let addr = spawn_mock_rpc_peer(
            json!({
                "title": "UntrustedPeer",
                "language": "c\nINJECT",
                "framework": "sdl3\r\t",
                "hints": Value::Object(big_hints),
                "capabilities": plugin_capabilities("sdk", "sdk"),
            }),
            vec![json!({ "scene": "Main", "entities": [] })],
        )
        .await;
        let mut adapter = SdkAdapter::new_sdk();
        adapter.attach(&format!("sdk://{addr}")).await.unwrap();
        assert_eq!(adapter.sdk_metadata(), (Some("cINJECT"), Some("sdl3"), None));
        assert!(adapter.sdk_hints.len() <= 32);
        for v in adapter.sdk_hints.values() {
            assert!(v.len() <= 256);
            assert!(!v.chars().any(|c| c < ' ' || c == '\x7f'));
        }
        adapter.detach().await.unwrap();
    }
}
