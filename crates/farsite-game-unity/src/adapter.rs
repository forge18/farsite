//! `UnityAdapter`: static 7-area `EngineAdapter` for Unity 2022.3 LTS through Unity 6.x+.
//!
//! Owns the serialized Mono/IL2CPP `SDB` TCP client and optional `PlayerConnection` TCP client
//! at the top of the struct, performing one bookended `VM_SUSPEND` -> snapshot -> `VM_RESUME`
//! round-trip inside `sync_snapshot()` while delegating live filmstrips and OS input to Core.

use crate::client::{PlayerConnectionClient, SdbClient, SdbWireFormat, discover_unity_players_udp};
use crate::dialect::{UnityDialect, UnityVersion};
use crate::reflection::UnityNativeReflection;
use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, AudioCapture, BufferCapture, EngineAdapter,
    EntityIdTable, FrameCapture, LogRingBuffer, RaycastHit,
};
use farsite_game_proto::{
    AudioSnapshot, BufferKind, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState,
    DebugDrawMode, DiagnosticCode, EntityRef, GameDiagnostic, GameEngineKind, InputEvent,
    LaunchConfig, LogEntry, LogLevel, PerfMetrics, Rect, TargetInfo, Transform3D, UiActionOp,
    UiNode, UiState, Vec3, WorldEntity,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use tokio::process::{Child, Command};

/// Engine adapter for Unity 2022.3 LTS through Unity 6.x+ dev / Play Mode builds.
pub struct UnityAdapter {
    sdb: Option<SdbClient>,
    native_refl: UnityNativeReflection,
    player_conn: Option<PlayerConnectionClient>,
    child: Option<Child>,
    dialect: UnityDialect,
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
    log_file_offset: u64,
}

impl Default for UnityAdapter {
    fn default() -> Self {
        Self::new()
    }
}

impl UnityAdapter {
    pub fn new() -> Self {
        Self {
            sdb: None,
            native_refl: UnityNativeReflection::default(),
            player_conn: None,
            child: None,
            dialect: UnityDialect::default(),
            ids: EntityIdTable::new(),
            logs: LogRingBuffer::default(),
            target: None,
            scene_name: "SampleScene".into(),
            scene_epoch: 1,
            clock: ClockState {
                tick: 1,
                ..ClockState::default()
            },
            entities: Vec::new(),
            ui_nodes: Vec::new(),
            camera: None,
            perf: PerfMetrics::default(),
            log_file_offset: 0,
        }
    }

    pub fn with_version(mut self, version: UnityVersion) -> Self {
        self.dialect = UnityDialect::for_version(version);
        self
    }

    pub fn dialect(&self) -> &UnityDialect {
        &self.dialect
    }

    fn require_sdb(&self) -> Result<&SdbClient, GameDiagnostic> {
        self.sdb.as_ref().ok_or_else(|| {
            diag(
                DiagnosticCode::Detached,
                "UnityAdapter is not attached to a Mono/IL2CPP SDB peer",
            )
        })
    }

    fn resolve_target_key(&self, raw: &str) -> Result<String, GameDiagnostic> {
        if let Ok(eref) = raw.parse::<EntityRef>() {
            return self
                .ids
                .resolve(eref.entity_id)
                .map(str::to_string)
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        format!("unknown Unity entity ref {eref}"),
                    )
                });
        }
        Ok(raw.to_string())
    }

    fn ingest_snapshot_json(&mut self, snap: &Value) {
        if let Some(scene) = snap.get("scene").and_then(Value::as_str) {
            if scene != self.scene_name && !self.entities.is_empty() {
                self.scene_epoch += 1;
            }
            self.scene_name = scene.to_string();
        }
        if let Some(ts) = snap.get("timeScale").and_then(Value::as_f64) {
            self.clock.time_scale = ts as f32;
            self.clock.paused = ts == 0.0;
        }
        if let Some(objs) = snap.get("gameObjects").and_then(Value::as_array) {
            self.entities = objs
                .iter()
                .filter_map(|o| self.parse_game_object(o))
                .collect();
        }
        if let Some(ui) = snap.get("ui").and_then(Value::as_array) {
            self.ui_nodes = ui.iter().filter_map(|u| self.parse_ui_element(u)).collect();
        }
        if let Some(cam) = snap.get("camera") {
            self.camera = parse_camera(cam);
        }
    }

    fn parse_game_object(&mut self, obj: &Value) -> Option<WorldEntity> {
        let key = obj
            .get("instanceId")
            .and_then(Value::as_i64)
            .map(|i| format!("go:{i}"))
            .or_else(|| obj.get("path").and_then(Value::as_str).map(str::to_string))?;
        let id = self.ids.intern(&key);
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("GameObject")
            .to_string();
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or(&name)
            .to_string();
        let components = obj
            .get("components")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_else(|| vec!["Transform".into()]);
        let kind = components
            .iter()
            .find(|c| c.as_str() != "Transform")
            .cloned()
            .unwrap_or_else(|| "GameObject".into());
        let mut properties = BTreeMap::new();
        if let Some(map) = obj.get("properties").and_then(Value::as_object) {
            for (k, v) in map {
                properties.insert(k.clone(), v.clone());
            }
        }
        let tags = obj
            .get("tag")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty() && *t != "Untagged")
            .map(|t| vec![t.to_string()])
            .unwrap_or_default();

        Some(WorldEntity {
            id,
            parent_id: None,
            name,
            kind,
            path,
            tags,
            components,
            active: obj.get("active").and_then(Value::as_bool).unwrap_or(true),
            transform: Transform3D {
                position: parse_vec3(obj.get("position")),
                ..Transform3D::default()
            },
            screen_rect: None,
            in_frustum: obj
                .get("inFrustum")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            distance_to_camera: obj
                .get("distance")
                .and_then(Value::as_f64)
                .map(|d| d as f32),
            properties,
        })
    }

    fn parse_ui_element(&mut self, item: &Value) -> Option<UiNode> {
        let key = item
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| {
                item.get("instanceId")
                    .and_then(Value::as_i64)
                    .map(|i| format!("ui:{i}"))
            })?;
        let id = self.ids.intern(&key);
        let role = item
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("button")
            .to_string();
        let name = item.get("name").and_then(Value::as_str).map(str::to_string);
        let value = item
            .get("value")
            .and_then(Value::as_str)
            .map(str::to_string);
        let rect = item.get("rect").and_then(|r| {
            Some(Rect {
                x: r.get("x")?.as_f64()? as f32,
                y: r.get("y")?.as_f64()? as f32,
                width: r.get("width")?.as_f64()? as f32,
                height: r.get("height")?.as_f64()? as f32,
            })
        });
        let mut states = Vec::new();
        if item.get("visible").and_then(Value::as_bool).unwrap_or(true) {
            states.push(UiState::Visible);
        }
        if item
            .get("interactable")
            .and_then(Value::as_bool)
            .unwrap_or(true)
        {
            states.push(UiState::Enabled);
        }
        let actions = match role.as_str() {
            "button" | "checkbox" => vec!["click".into(), "focus".into()],
            "textbox" => vec!["focus".into(), "set_value".into()],
            _ => vec!["focus".into()],
        };
        Some(UiNode {
            id,
            parent_id: None,
            role,
            name,
            value,
            rect,
            states,
            actions,
        })
    }
}

impl EngineAdapter for UnityAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        GameEngineKind::Unity
    }

    fn capabilities(&self) -> CapabilitySet {
        let is_native = self
            .sdb
            .as_ref()
            .is_some_and(|s| matches!(s.wire_format(), SdbWireFormat::NativeBinary { .. }));
        CapabilitySet {
            lifecycle: CapabilitySource::EngineNative,
            scene: CapabilitySource::EngineNative,
            ui: CapabilitySource::EngineNative,
            input: if is_native && self.native_refl.has_input_system() {
                CapabilitySource::EngineNative
            } else {
                CapabilitySource::CoreDefault
            },
            renderer: if !is_native || self.native_refl.has_screen_capture() {
                CapabilitySource::EngineNative
            } else {
                CapabilitySource::CoreDefault
            },
            clock: CapabilitySource::EngineNative,
            telemetry: CapabilitySource::EngineNative,
            deep_buffers: self.dialect.supports_frame_debugger && self.player_conn.is_some(),
            invoke: true,
            single_step: !is_native || self.native_refl.has_editor_step(),
        }
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        let port = self.dialect.default_sdb_port;
        Box::pin(async move {
            let mut out = Vec::new();
            let endpoint = format!("127.0.0.1:{port}");
            if let Ok(sdb) = SdbClient::connect(&endpoint).await {
                out.push(TargetInfo {
                    id: sdb.endpoint().to_string(),
                    engine: GameEngineKind::Unity,
                    title: format!("Unity SDB ({})", sdb.vm_version()),
                    pid: None,
                    endpoint: Some(sdb.endpoint().to_string()),
                });
            }
            for udp_player in
                discover_unity_players_udp(std::time::Duration::from_millis(1200)).await
            {
                if !out.iter().any(|t| t.id == udp_player.id) {
                    out.push(udp_player);
                }
            }
            if let Some(bin) = discover_unity_binary() {
                out.push(TargetInfo {
                    id: bin.display().to_string(),
                    engine: GameEngineKind::Unity,
                    title: format!("Unity ({})", bin.display()),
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
            let standalone_bin = resolve_unity_standalone_executable(target_p);
            let mut cmd = if let Some(exe) = standalone_bin {
                let mut c = Command::new(exe);
                c.args(&config.args);
                c
            } else {
                let bin = discover_unity_binary().ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        "Unity binary not found; set UNITY_BIN, pass a standalone Unity player executable/.app, or attach to sdb://127.0.0.1:56000",
                    )
                })?;
                let mut c = Command::new(&bin);
                if !config.target_path.is_empty() {
                    c.arg("-projectPath").arg(&config.target_path);
                }
                c.args(&config.args);
                c
            };

            let mut child = cmd
                .spawn()
                .map_err(|e| diag(DiagnosticCode::EngineError, format!("spawn Unity: {e}")))?;
            let pid = child.id();

            // Poll for the spawned Unity player/editor SDB TCP endpoint (up to 15s).
            let mut candidate_ports = Vec::new();
            if let Some(p) = pid {
                candidate_ports.push(56000 + (p % 1000) as u16);
            }
            candidate_ports.push(self.dialect.default_sdb_port);
            for offset in 1..=8u16 {
                candidate_ports.push(56000 + offset);
            }
            candidate_ports.sort_unstable();
            candidate_ports.dedup();

            let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(15);
            let mut connected_sdb: Option<SdbClient> = None;
            while tokio::time::Instant::now() < deadline {
                if let Ok(Some(status)) = child.try_wait() {
                    return Err(diag(
                        DiagnosticCode::EngineError,
                        format!("Unity process exited before SDB connected (status={status})"),
                    ));
                }
                // First inspect listening TCP ports directly owned by the spawned Unity child PID:
                // Unity standalone players bind SDB to `56000 + (PlayerGuid % 1000)` and PlayerConnection
                // to `55000..=55999`, which avoids macOS/Windows UDP multicast flakiness.
                let mut ports_to_try = candidate_ports.clone();
                let mut discovered_player_ep: Option<String> = None;
                if let Some(p) = pid {
                    for lp in resolve_pid_listening_ports(p) {
                        if (56000..=56999).contains(&lp) && !ports_to_try.contains(&lp) {
                            ports_to_try.insert(0, lp);
                        } else if (55000..=55999).contains(&lp) && discovered_player_ep.is_none() {
                            discovered_player_ep = Some(format!("127.0.0.1:{lp}"));
                        }
                    }
                }
                for &port in &ports_to_try {
                    let addr = format!("127.0.0.1:{port}");
                    if let Ok(sdb) = SdbClient::connect(&addr).await {
                        connected_sdb = Some(sdb);
                        break;
                    }
                }
                if connected_sdb.is_some() {
                    if let Some(player_ep) = discovered_player_ep
                        && let Ok(pc) = PlayerConnectionClient::connect(&player_ep).await
                    {
                        self.player_conn = Some(pc);
                    }
                    break;
                }
                for udp_player in
                    discover_unity_players_udp(std::time::Duration::from_millis(250)).await
                {
                    if let Some(ep) = udp_player.endpoint
                        && let Ok(sdb) = SdbClient::connect(&ep).await
                    {
                        if let Some((_, query)) = ep.split_once('?') {
                            for kv in query.split('&') {
                                if let Some(val) = kv.strip_prefix("player=")
                                    && !val.is_empty()
                                {
                                    discovered_player_ep = Some(val.to_string());
                                }
                            }
                        }
                        connected_sdb = Some(sdb);
                        break;
                    }
                }
                if let Some(player_ep) = discovered_player_ep
                    && let Ok(pc) = PlayerConnectionClient::connect(&player_ep).await
                {
                    self.player_conn = Some(pc);
                }
                if connected_sdb.is_some() {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }

            let Some(sdb) = connected_sdb else {
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(diag(
                    DiagnosticCode::Timeout,
                    "Unity did not expose an SDB debugger port within 15s (ensure Development Build + Script Debugging is enabled)",
                ));
            };

            if let Some(ver) = UnityVersion::parse(sdb.vm_version()) {
                self.dialect = UnityDialect::for_version(ver);
            }
            let endpoint = sdb.endpoint().to_string();
            self.sdb = Some(sdb);
            self.native_refl.clear();
            self.log_file_offset = 0;
            self.child = Some(child);

            // Wait briefly for `MonoManager ReloadAssembly` to load `UnityEngine.CoreModule`
            // on freshly spawned standalone builds before the daemon requests its first snapshot.
            if let Some(ref sdb_ref) = self.sdb
                && matches!(sdb_ref.wire_format(), SdbWireFormat::NativeBinary { .. })
            {
                let _ = self
                    .native_refl
                    .wait_until_scene_ready(sdb_ref, std::time::Duration::from_secs(10))
                    .await;
            }

            let resolved_pid = if pid.is_some() {
                pid
            } else if let Some(ref sdb_ref) = self.sdb
                && matches!(sdb_ref.wire_format(), SdbWireFormat::NativeBinary { .. })
            {
                self.native_refl.read_process_pid(sdb_ref).await
            } else {
                None
            };

            let info = TargetInfo {
                id: format!("unity-{}", resolved_pid.unwrap_or(0)),
                engine: GameEngineKind::Unity,
                title: config.target_path,
                pid: resolved_pid,
                endpoint: Some(endpoint),
            };
            self.target = Some(info.clone());
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            let (sdb_part, player_part) = split_player_query(&raw);
            let sdb = SdbClient::connect(sdb_part)
                .await
                .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
            if let Some(ver) = UnityVersion::parse(sdb.vm_version()) {
                self.dialect = UnityDialect::for_version(ver);
            }
            let endpoint = sdb.endpoint().to_string();
            let title = if sdb.vm_version().is_empty() {
                "Unity Player".to_string()
            } else {
                format!("Unity {}", sdb.vm_version())
            };
            let is_native = matches!(sdb.wire_format(), SdbWireFormat::NativeBinary { .. });
            self.sdb = Some(sdb);
            self.native_refl.clear();
            self.log_file_offset = 0;

            if let Some(p_addr) = player_part {
                let pc = PlayerConnectionClient::connect(p_addr)
                    .await
                    .map_err(|e| diag(DiagnosticCode::TransportError, e))?;
                self.player_conn = Some(pc);
            }

            let mut pid = if is_native && let Some(ref sdb_ref) = self.sdb {
                self.native_refl.read_process_pid(sdb_ref).await
            } else {
                None
            };
            if pid.is_none()
                && let Some(port) = extract_port_from_endpoint(sdb_part)
            {
                pid = farsite_game_platform::resolve_localhost_peer_pid(port);
            }

            let info = TargetInfo {
                id: endpoint.clone(),
                engine: GameEngineKind::Unity,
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
            self.sdb = None;
            self.native_refl.clear();
            self.player_conn = None;
            if let Some(mut child) = self.child.take() {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
            self.target = None;
            self.entities.clear();
            self.ui_nodes.clear();
            self.camera = None;
            self.perf = PerfMetrics::default();
            self.log_file_offset = 0;
            self.clock = ClockState {
                tick: 1,
                ..ClockState::default()
            };
            Ok(())
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            if let Some(ref mut pc) = self.player_conn {
                pc.poll_telemetry(&mut self.logs, &mut self.perf).await;
            }
            let is_native = self
                .sdb
                .as_ref()
                .is_some_and(|s| matches!(s.wire_format(), SdbWireFormat::NativeBinary { .. }));
            if is_native {
                if let Some(ref sdb) = self.sdb {
                    let snap = self
                        .native_refl
                        .capture_snapshot(sdb, &mut self.ids)
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    if snap.scene_name != self.scene_name && !self.entities.is_empty() {
                        self.scene_epoch += 1;
                    }
                    self.scene_name = snap.scene_name;
                    self.clock.time_scale = snap.time_scale;
                    self.clock.paused = snap.time_scale == 0.0;
                    if let Some(fc) = snap.frame_count {
                        self.clock.tick = fc.max(1);
                    }
                    if let Some(t) = snap.sim_time_secs {
                        self.clock.sim_time_secs = t;
                    }
                    if let Some(ft) = snap.frame_time_ms {
                        self.perf.frame_time_ms = Some(ft);
                        if ft > 0.0 {
                            self.perf.fps = Some(1000.0 / ft);
                        }
                    }
                    if let Some(mem) = snap.memory_mb {
                        self.perf.memory_mb = Some(mem);
                    }
                    // Preserve hydrated properties for entities still present in the live snapshot.
                    let prev_props: std::collections::HashMap<u64, BTreeMap<String, Value>> = self
                        .entities
                        .iter()
                        .filter(|e| !e.properties.is_empty())
                        .map(|e| (e.id, e.properties.clone()))
                        .collect();
                    let mut next_entities = snap.entities;
                    for ent in &mut next_entities {
                        if let Some(old) = prev_props.get(&ent.id) {
                            for (k, v) in old {
                                ent.properties.entry(k.clone()).or_insert_with(|| v.clone());
                            }
                        }
                    }
                    self.entities = next_entities;
                    self.ui_nodes = snap.ui_nodes;
                    self.camera = snap.camera;
                }
            } else if let Some(ref sdb) = self.sdb {
                // Single serialized VM_SUSPEND -> snapshot -> VM_RESUME round-trip!
                let snap = sdb
                    .invoke_suspended(
                        "UnityEngine.SceneManagement.SceneManager",
                        "GetActiveSceneSnapshot",
                        &json!({ "includeUiToolkit": self.dialect.supports_ui_toolkit_query }),
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                self.ingest_snapshot_json(&snap);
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
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                let hits = self
                    .native_refl
                    .raycast_screen_point(sdb, &mut self.ids, x, y)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                return Ok(AdapterDispatch::Handled(hits));
            }
            let sdb = self.require_sdb()?;
            let res = sdb
                .invoke_suspended(
                    "UnityEngine.Physics",
                    "RaycastScreenPoint",
                    &json!({ "x": x, "y": y }),
                )
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            let hits = res
                .get("hits")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|h| {
                            let key = h
                                .get("instanceId")
                                .and_then(Value::as_i64)
                                .map(|i| format!("go:{i}"))
                                .or_else(|| {
                                    h.get("path").and_then(Value::as_str).map(str::to_string)
                                })?;
                            let entity_id = self.ids.intern(&key);
                            let name = h
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or("GameObject")
                                .to_string();
                            let distance =
                                h.get("distance").and_then(Value::as_f64).map(|d| d as f32);
                            Some(RaycastHit {
                                entity_id,
                                name,
                                distance,
                            })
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
            let key = self
                .ids
                .resolve(entity_id)
                .map(str::to_string)
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        format!("Unity entity {entity_id} not found"),
                    )
                })?;
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            let props = if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                self.native_refl
                    .get_entity_props(sdb, &key)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?
            } else {
                let sdb = self.require_sdb()?;
                let val = sdb
                    .get_object_values(&key)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                let mut props = BTreeMap::new();
                if let Some(obj) = val.as_object() {
                    for (k, v) in obj {
                        props.insert(k.clone(), v.clone());
                    }
                }
                props
            };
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
        let field = key.to_string();
        Box::pin(async move {
            let obj_key = self
                .ids
                .resolve(entity_id)
                .map(str::to_string)
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        format!("Unity entity {entity_id} not found"),
                    )
                })?;
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                self.native_refl
                    .set_entity_prop(sdb, &obj_key, &field, &value)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            } else {
                let sdb = self.require_sdb()?;
                sdb.set_object_value(&obj_key, &field, &value)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            }
            if let Some(e) = self.entities.iter_mut().find(|e| e.id == entity_id) {
                e.properties.insert(field, value);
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
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            let mut out = BTreeMap::new();
            let mut seen = std::collections::HashSet::new();
            for entity_id in ids {
                if !seen.insert(entity_id) {
                    continue;
                }
                let Some(key) = self.ids.resolve(entity_id).map(str::to_string) else {
                    continue;
                };
                let props_opt = if is_native {
                    let sdb = self.sdb.as_ref().unwrap();
                    self.native_refl.get_entity_props(sdb, &key).await.ok()
                } else {
                    let sdb = self.require_sdb()?;
                    sdb.get_object_values(&key).await.ok().and_then(|val| {
                        let obj = val.as_object()?;
                        let mut m = BTreeMap::new();
                        for (k, v) in obj {
                            m.insert(k.clone(), v.clone());
                        }
                        Some(m)
                    })
                };
                if let Some(props) = props_opt {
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
            let key = self.resolve_target_key(&target)?;
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            let res = if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                self.native_refl
                    .invoke_member(sdb, &key, &method, &args)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?
            } else {
                let sdb = self.require_sdb()?;
                sdb.invoke_suspended(&key, &method, &Value::Array(args))
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?
            };
            Ok(AdapterDispatch::Handled(res))
        })
    }

    fn send_input(&mut self, event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        let event = event.clone();
        Box::pin(async move {
            if let Some(ref sdb) = self.sdb
                && matches!(sdb.wire_format(), SdbWireFormat::NativeBinary { .. })
            {
                match self.native_refl.send_input_event(sdb, &event).await {
                    Ok(true) => return Ok(AdapterDispatch::Handled(())),
                    Ok(false) => return Ok(AdapterDispatch::UseCoreDefault),
                    Err(e) => return Err(diag(DiagnosticCode::EngineError, e)),
                }
            }
            Ok(AdapterDispatch::UseCoreDefault)
        })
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

    fn ui_action(&mut self, ui_id: u64, op: &UiActionOp) -> AdapterFuture<'_, AdapterResult<()>> {
        let op = op.clone();
        Box::pin(async move {
            let Some(key) = self.ids.resolve(ui_id).map(str::to_string) else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            let sdb = self.require_sdb()?;
            if matches!(sdb.wire_format(), SdbWireFormat::NativeBinary { .. }) {
                let sdb = self.sdb.as_ref().unwrap();
                match self.native_refl.invoke_ui_action(sdb, &key, &op).await {
                    Ok(true) => return Ok(AdapterDispatch::Handled(())),
                    Ok(false) => return Ok(AdapterDispatch::UseCoreDefault),
                    Err(e) => return Err(diag(DiagnosticCode::EngineError, e)),
                }
            }
            let (method, args) = match op {
                UiActionOp::Click => ("Click", json!([])),
                UiActionOp::Focus => ("Focus", json!([])),
                UiActionOp::SetValue { value } => ("SetText", json!([value])),
            };
            let _ = sdb
                .invoke_suspended(&key, method, &args)
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        Box::pin(async move {
            if let Some(ref sdb) = self.sdb {
                if matches!(sdb.wire_format(), SdbWireFormat::NativeBinary { .. }) {
                    if let Ok(Some(raw)) = self.native_refl.capture_screenshot_png(sdb).await
                        && let Ok(frame) = decode_image_to_frame(&raw)
                    {
                        return Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                            width: frame.width,
                            height: frame.height,
                            bytes: frame.rgba,
                        }));
                    }
                } else if let Ok(val) = sdb
                    .invoke_suspended(
                        "UnityEngine.ScreenCapture",
                        "CaptureScreenshotAsPngPath",
                        &json!([]),
                    )
                    .await
                    && let Some(path) = val
                        .as_str()
                        .or_else(|| val.get("path").and_then(Value::as_str))
                    && let Ok(raw) = std::fs::read(path)
                    && let Ok(frame) = decode_image_to_frame(&raw)
                {
                    return Ok(AdapterDispatch::Handled(FrameCapture::Rgba {
                        width: frame.width,
                        height: frame.height,
                        bytes: frame.rgba,
                    }));
                }
            }
            Ok(AdapterDispatch::UseCoreDefault)
        })
    }

    fn set_debug_draw(&mut self, mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                self.native_refl
                    .set_wireframe(sdb, mode)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            } else {
                let sdb = self.require_sdb()?;
                let wireframe = matches!(mode, DebugDrawMode::Wireframe);
                let _ = sdb
                    .invoke_suspended("UnityEngine.GL", "set_wireframe", &json!([wireframe]))
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn capture_buffers(
        &mut self,
        kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        let kinds = if kinds.is_empty() {
            vec![BufferKind::Color, BufferKind::Depth]
        } else {
            kinds.to_vec()
        };
        Box::pin(async move {
            let Some(ref mut pc) = self.player_conn else {
                return Ok(AdapterDispatch::Unsupported(
                    "Unity FrameDebugger buffers require a PlayerConnection endpoint (?player=host:port)".into(),
                ));
            };
            let bufs = pc
                .capture_frame_debugger_buffers(&kinds, &mut self.logs, &mut self.perf)
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            Ok(AdapterDispatch::Handled(bufs))
        })
    }

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let c = self.clock.clone();
        Box::pin(async move { Ok(AdapterDispatch::Handled(c)) })
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        let op = op.clone();
        Box::pin(async move {
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                self.native_refl
                    .apply_clock_op(sdb, &op)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                match op {
                    ClockOp::Pause => {
                        self.clock.paused = true;
                        self.clock.time_scale = 0.0;
                    }
                    ClockOp::Resume => {
                        self.clock.paused = false;
                        self.clock.time_scale = 1.0;
                    }
                    ClockOp::TimeScale { scale } => {
                        self.clock.time_scale = scale;
                        self.clock.paused = scale == 0.0;
                    }
                    ClockOp::Step { frames } => {
                        self.clock.tick += u64::from(frames);
                        self.clock.sim_time_secs += f64::from(frames) / 60.0;
                    }
                    ClockOp::Status => {}
                }
                return Ok(AdapterDispatch::Handled(self.clock.clone()));
            }
            let sdb = self.require_sdb()?;
            match op {
                ClockOp::Pause => {
                    let _ = sdb
                        .invoke_suspended("UnityEngine.Time", "set_timeScale", &json!([0.0]))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.paused = true;
                    self.clock.time_scale = 0.0;
                }
                ClockOp::Resume => {
                    let _ = sdb
                        .invoke_suspended("UnityEngine.Time", "set_timeScale", &json!([1.0]))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.paused = false;
                    self.clock.time_scale = 1.0;
                }
                ClockOp::TimeScale { scale } => {
                    let _ = sdb
                        .invoke_suspended("UnityEngine.Time", "set_timeScale", &json!([scale]))
                        .await
                        .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    self.clock.time_scale = scale;
                    self.clock.paused = scale == 0.0;
                }
                ClockOp::Step { frames } => {
                    for _ in 0..frames {
                        let _ = sdb
                            .invoke_suspended("UnityEditor.EditorApplication", "Step", &json!([]))
                            .await
                            .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                    }
                    self.clock.tick += u64::from(frames);
                    self.clock.sim_time_secs += f64::from(frames) / 60.0;
                }
                ClockOp::Status => {}
            }
            Ok(AdapterDispatch::Handled(self.clock.clone()))
        })
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        Box::pin(async move {
            if let Some(log_path) = self.native_refl.console_log_path().map(str::to_string) {
                tail_unity_log_file(&log_path, &mut self.log_file_offset, &mut self.logs);
            }
            if self.player_conn.is_none() && self.native_refl.console_log_path().is_none() {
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
        let scene = path.to_string();
        Box::pin(async move {
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                self.native_refl
                    .load_scene(sdb, &scene)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            } else {
                let sdb = self.require_sdb()?;
                let _ = sdb
                    .invoke_suspended(
                        "UnityEngine.SceneManagement.SceneManager",
                        "LoadScene",
                        &json!([scene]),
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn audio_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<AudioSnapshot>> {
        Box::pin(async move {
            let Some(ref sdb) = self.sdb else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            if !matches!(sdb.wire_format(), SdbWireFormat::NativeBinary { .. }) {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            let audio_targets: Vec<(u64, String, String)> = self
                .entities
                .iter()
                .filter(|e| e.components.iter().any(|c| c == "AudioSource"))
                .filter_map(|e| {
                    let key = self.ids.resolve(e.id)?.to_string();
                    Some((e.id, e.name.clone(), key))
                })
                .collect();
            let snap = self
                .native_refl
                .read_audio_snapshot(sdb, &audio_targets)
                .await
                .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
            Ok(AdapterDispatch::Handled(snap))
        })
    }

    fn audio_capture(
        &mut self,
        duration_ms: u64,
    ) -> AdapterFuture<'_, AdapterResult<AudioCapture>> {
        Box::pin(async move {
            let Some(ref sdb) = self.sdb else {
                return Ok(AdapterDispatch::UseCoreDefault);
            };
            if !matches!(sdb.wire_format(), SdbWireFormat::NativeBinary { .. }) {
                return Ok(AdapterDispatch::UseCoreDefault);
            }
            match self.native_refl.capture_audio_clip(sdb, duration_ms).await {
                Ok(Some(cap)) => Ok(AdapterDispatch::Handled(cap)),
                Ok(None) => Ok(AdapterDispatch::UseCoreDefault),
                Err(e) => Err(diag(DiagnosticCode::EngineError, e)),
            }
        })
    }

    fn audio_set_muted(&mut self, muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let is_native = matches!(
                self.require_sdb()?.wire_format(),
                SdbWireFormat::NativeBinary { .. }
            );
            if is_native {
                let sdb = self.sdb.as_ref().unwrap();
                self.native_refl
                    .set_audio_muted(sdb, muted)
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                Ok(AdapterDispatch::Handled(()))
            } else {
                let sdb = self.require_sdb()?;
                let _ = sdb
                    .invoke_suspended("UnityEngine.AudioListener", "set_pause", &json!([muted]))
                    .await
                    .map_err(|e| diag(DiagnosticCode::EngineError, e))?;
                Ok(AdapterDispatch::Handled(()))
            }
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

fn split_player_query(raw: &str) -> (&str, Option<&str>) {
    if let Some((base, query)) = raw.split_once('?') {
        let player = query.split('&').find_map(|kv| kv.strip_prefix("player="));
        (base, player)
    } else {
        (raw, None)
    }
}

fn extract_port_from_endpoint(raw: &str) -> Option<u16> {
    let stripped = raw
        .trim()
        .trim_start_matches("sdb://")
        .trim_start_matches("unity://");
    stripped.rsplit_once(':')?.1.parse::<u16>().ok()
}

fn resolve_pid_listening_ports(pid: u32) -> Vec<u16> {
    let mut ports = Vec::new();
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("lsof")
            .args(["-nP", "-a", "-p", &pid.to_string(), "-iTCP", "-sTCP:LISTEN"])
            .output()
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
                if let Some(port) = line
                    .split_whitespace()
                    .find(|tok| tok.contains(':'))
                    .and_then(|tok| tok.rsplit(':').next())
                    .and_then(|p| p.parse::<u16>().ok())
                    && !ports.contains(&port)
                {
                    ports.push(port);
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Ok(out) = std::process::Command::new("ss").args(["-tlnp"]).output()
            && out.status.success()
        {
            let needle = format!("pid={pid},");
            let needle_end = format!("pid={pid})");
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if !line.contains(&needle) && !line.contains(&needle_end) {
                    continue;
                }
                if let Some(port) = line
                    .split_whitespace()
                    .nth(3)
                    .and_then(|tok| tok.rsplit(':').next())
                    .and_then(|p| p.parse::<u16>().ok())
                    && !ports.contains(&port)
                {
                    ports.push(port);
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        if let Ok(out) = std::process::Command::new("netstat")
            .args(["-ano", "-p", "tcp"])
            .output()
            && out.status.success()
        {
            let pid_s = pid.to_string();
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 5
                    && cols[3].eq_ignore_ascii_case("LISTENING")
                    && cols[4] == pid_s
                    && let Some(port) = cols[1]
                        .rsplit(':')
                        .next()
                        .and_then(|p| p.parse::<u16>().ok())
                    && !ports.contains(&port)
                {
                    ports.push(port);
                }
            }
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = pid;
    }
    ports
}

fn resolve_unity_standalone_executable(path: &Path) -> Option<PathBuf> {
    if path.is_file() {
        return Some(path.to_path_buf());
    }
    #[cfg(target_os = "macos")]
    if path.extension().and_then(|e| e.to_str()) == Some("app") && path.is_dir() {
        let macos_dir = path.join("Contents/MacOS");
        if let Ok(entries) = std::fs::read_dir(&macos_dir) {
            for e in entries.flatten() {
                if e.path().is_file() {
                    return Some(e.path());
                }
            }
        }
    }
    None
}

fn tail_unity_log_file(path: &str, offset: &mut u64, logs: &mut LogRingBuffer) {
    let Ok(mut file) = std::fs::File::open(path) else {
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
    // Cap initial read on huge pre-existing logs to the last 32 KiB.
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
            let lower = t.to_ascii_lowercase();
            let level = if lower.contains("exception")
                || lower.contains("error:")
                || lower.starts_with("error ")
                || lower.contains("assert")
            {
                LogLevel::Error
            } else if lower.contains("warning:") || lower.starts_with("warning ") {
                LogLevel::Warn
            } else {
                LogLevel::Info
            };
            logs.push(level, "unity", t, None);
        }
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
            x: obj.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            y: obj.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32,
            z: obj.get("z").and_then(Value::as_f64).unwrap_or(0.0) as f32,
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
            .unwrap_or("Main Camera")
            .to_string(),
        transform: Transform3D {
            position: parse_vec3(obj.get("position")),
            ..Transform3D::default()
        },
        fov_deg: obj.get("fov").and_then(Value::as_f64).unwrap_or(60.0) as f32,
        orthographic: obj
            .get("orthographic")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        viewport: (
            obj.get("width").and_then(Value::as_u64).unwrap_or(1280) as u32,
            obj.get("height").and_then(Value::as_u64).unwrap_or(720) as u32,
        ),
    })
}

fn discover_unity_binary() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("UNITY_BIN") {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Ok(entries) = std::fs::read_dir("/Applications/Unity/Hub/Editor") {
            let mut versions: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join("Unity.app/Contents/MacOS/Unity"))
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
        if let Ok(entries) = std::fs::read_dir(r"C:\Program Files\Unity\Hub\Editor") {
            let mut versions: Vec<PathBuf> = entries
                .flatten()
                .map(|e| e.path().join(r"Editor\Unity.exe"))
                .filter(|p| p.is_file())
                .collect();
            versions.sort();
            if let Some(latest) = versions.pop() {
                return Some(latest);
            }
        }
    }
    if let Some(path_var) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let p = dir.join("Unity");
            // On case-insensitive macOS filesystems, avoid mistaking Homebrew's `unity` CLI for Unity Editor.
            #[cfg(target_os = "macos")]
            if p.canonicalize()
                .ok()
                .and_then(|c| c.file_name().map(|n| n.to_string_lossy().into_owned()))
                .is_some_and(|n| n.starts_with("unity-darwin") || n == "unity")
            {
                continue;
            }
            if p.is_file() {
                return Some(p);
            }
            #[cfg(windows)]
            {
                let exe = dir.join("Unity.exe");
                if exe.is_file() {
                    return Some(exe);
                }
            }
        }
    }
    None
}
