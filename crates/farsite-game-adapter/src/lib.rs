//! Static 7-area `EngineAdapter` contract and shared adapter scaffolding (`EntityIdTable`,
//! `LogRingBuffer`) for `farsite-game`.
//!
//! Each engine adapter owns its shared connection resource(s) at the top of the struct
//! and implements only the capability methods its engine natively supports. Unimplemented
//! methods default to [`AdapterDispatch::UseCoreDefault`] (routing to Core's Accessibility,
//! OS Input, `wgpu` Filmstrip, or Process Telemetry providers) or [`AdapterDispatch::Unsupported`].

use farsite_game_proto::{
    AudioSnapshot, BufferKind, CameraState, CapabilitySet, ClockOp, ClockState, DebugDrawMode,
    DiagnosticCode, FindGameQuery, FrameworkSpec, GameDiagnostic, GameEngineKind, GameTargetKind,
    InputEvent, LaunchConfig, LogEntry, LogLevel, PerfMetrics, PluginFramePayload, TargetInfo,
    UiActionOp, UiNode, WorldEntity,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;

pub mod json_rpc_adapter;
pub mod rpc;
pub mod sdk_overlay;

pub use json_rpc_adapter::{ExternalPluginAdapter, JsonRpcEngineAdapter, SdkAdapter};
pub use rpc::JsonRpcClient;
pub use sdk_overlay::SdkOverlayAdapter;

/// Object-safe boxed future used by [`EngineAdapter`] methods.
pub type AdapterFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub type AdapterResult<T> = Result<AdapterDispatch<T>, GameDiagnostic>;

/// Outcome of an engine adapter method call.
#[derive(Debug, Clone, PartialEq)]
pub enum AdapterDispatch<T> {
    /// The engine adapter handled the request natively.
    Handled(T),
    /// Delegate to Core's built-in provider (Accessibility UI, OS Input, `wgpu` Filmstrip,
    /// wall-clock timing, or process telemetry).
    UseCoreDefault,
    /// Neither the engine nor a Core default supports this operation.
    Unsupported(String),
}

impl<T> AdapterDispatch<T> {
    pub fn unsupported(reason: impl Into<String>) -> Self {
        Self::Unsupported(reason.into())
    }
}

/// Frame payload returned by an engine adapter's `capture_frame` or `capture_buffers`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "storage", rename_all = "snake_case")]
pub enum FrameCapture {
    Rgba {
        width: u32,
        height: u32,
        bytes: Vec<u8>,
    },
    External(PluginFramePayload),
}

/// Captured audio snippet (PCM samples + optional pre-encoded WAV bytes + signal metering).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioCapture {
    pub sample_rate: u32,
    pub channels: u16,
    pub samples: Vec<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wav_bytes: Option<Vec<u8>>,
    pub snapshot: AudioSnapshot,
}

/// Captured named render buffer (e.g. `SceneDepth`, `BaseColor`, `GBuffer`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BufferCapture {
    pub kind: BufferKind,
    pub frame: FrameCapture,
}

/// Raycast / spatial pick hit returned by `SceneAdapter::raycast`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RaycastHit {
    pub entity_id: u64,
    pub name: String,
    pub distance: Option<f32>,
}

/// Descriptor for an out-of-process third-party adapter plugin (`ExternalPluginAdapter`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalPluginManifest {
    pub name: String,
    pub engine: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    pub capabilities: CapabilitySet,
    /// Optional separately supplied localhost game engine endpoint (e.g. `http://127.0.0.1:8001`)
    /// used to resolve the game PID when the plugin's `handshake` omits `pid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub game_endpoint: Option<String>,
}

/// Resolve the PID of a local process listening on `127.0.0.1:<port>` (or `::1:<port>`).
/// Used when `attach()` connects to a localhost engine debug port without an explicit PID.
pub fn resolve_localhost_peer_pid(port: u16) -> Option<u32> {
    if port == 0 {
        return None;
    }
    let self_pid = std::process::id();
    #[cfg(target_os = "macos")]
    {
        let out = std::process::Command::new("lsof")
            .args(["-nP", &format!("-iTCP:{port}"), "-sTCP:LISTEN", "-t"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.trim().parse::<u32>().ok())
            .find(|&p| p > 0 && p != self_pid)
    }
    #[cfg(target_os = "windows")]
    {
        let out = std::process::Command::new("netstat")
            .args(["-ano", "-p", "TCP"])
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let needle = format!(":{port}");
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            let cols: Vec<&str> = line.split_whitespace().collect();
            if cols.len() >= 5
                && cols[3].eq_ignore_ascii_case("LISTENING")
                && cols[1].ends_with(&needle)
                && let Ok(p) = cols[4].parse::<u32>()
                && p > 0
                && p != self_pid
            {
                return Some(p);
            }
        }
        None
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let hex_port = format!(":{port:04X}");
        let mut target_inodes = Vec::new();
        for tbl in ["/proc/net/tcp", "/proc/net/tcp6"] {
            if let Ok(text) = std::fs::read_to_string(tbl) {
                for line in text.lines().skip(1) {
                    let cols: Vec<&str> = line.split_whitespace().collect();
                    // state 0A = TCP_LISTEN
                    if cols.len() >= 10 && cols[3] == "0A" && cols[1].ends_with(&hex_port) {
                        target_inodes.push(format!("socket:[{}]", cols[9]));
                    }
                }
            }
        }
        if target_inodes.is_empty() {
            return None;
        }
        let entries = std::fs::read_dir("/proc").ok()?;
        for entry in entries.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u32>() else {
                continue;
            };
            if pid == 0 || pid == self_pid {
                continue;
            }
            let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                if let Ok(link) = std::fs::read_link(fd.path()) {
                    let s = link.to_string_lossy();
                    if target_inodes.iter().any(|inode| s == *inode) {
                        return Some(pid);
                    }
                }
            }
        }
        None
    }
}

/// Bidirectional deterministic `u64 ↔ String` entity key registry for engines that address
/// objects by string paths (Unreal `UObject` paths, Unity refs, SDK/ImGui/RmlUi IDs).
#[derive(Debug, Clone, Default)]
pub struct EntityIdTable {
    key_to_id: HashMap<String, u64>,
    id_to_key: HashMap<u64, String>,
}

impl EntityIdTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Intern an engine-native string handle into a stable non-zero `u64` entity ID.
    pub fn intern(&mut self, key: &str) -> u64 {
        if let Some(&existing) = self.key_to_id.get(key) {
            return existing;
        }
        let mut id = fnv1a_64(key.as_bytes());
        while id == 0 || self.id_to_key.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        self.key_to_id.insert(key.to_string(), id);
        self.id_to_key.insert(id, key.to_string());
        id
    }

    /// Resolve a `WorldSnapshot` numeric entity ID back to its engine-native key.
    pub fn resolve(&self, id: u64) -> Option<&str> {
        self.id_to_key.get(&id).map(String::as_str)
    }

    pub fn len(&self) -> usize {
        self.key_to_id.len()
    }

    pub fn is_empty(&self) -> bool {
        self.key_to_id.is_empty()
    }

    pub fn clear(&mut self) {
        self.key_to_id.clear();
        self.id_to_key.clear();
    }
}

fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    if hash == 0 { 1 } else { hash }
}

/// Bounded per-adapter log ring buffer with monotonic sequence numbers.
#[derive(Debug, Clone)]
pub struct LogRingBuffer {
    entries: VecDeque<LogEntry>,
    next_seq: u64,
    capacity: usize,
}

impl Default for LogRingBuffer {
    fn default() -> Self {
        Self::with_capacity(1024)
    }
}

impl LogRingBuffer {
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            entries: VecDeque::with_capacity(capacity.min(256)),
            next_seq: 1,
            capacity: capacity.max(1),
        }
    }

    pub fn push(
        &mut self,
        level: LogLevel,
        source: impl Into<String>,
        message: impl Into<String>,
        stack: Option<String>,
    ) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(LogEntry {
            seq,
            timestamp_ms: 0,
            level,
            source: source.into(),
            message: message.into(),
            stack,
        });
        seq
    }

    pub fn push_entry(&mut self, mut entry: LogEntry) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        entry.seq = seq;
        if self.entries.len() >= self.capacity {
            self.entries.pop_front();
        }
        self.entries.push_back(entry);
        seq
    }

    pub fn drain_since(&self, since_seq: u64) -> Vec<LogEntry> {
        self.entries
            .iter()
            .filter(|e| e.seq > since_seq)
            .cloned()
            .collect()
    }
}

/// Helper for constructing a standard `Unsupported` diagnostic.
pub fn unsupported_diag(message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code: DiagnosticCode::Unsupported,
        message: message.into(),
        target: None,
    }
}

fn ready_default<'a, T: Send + 'a>() -> AdapterFuture<'a, AdapterResult<T>> {
    Box::pin(async { Ok(AdapterDispatch::UseCoreDefault) })
}

fn ready_unsupported<'a, T: Send + 'a>(op: &'static str) -> AdapterFuture<'a, AdapterResult<T>> {
    Box::pin(async move { Ok(AdapterDispatch::Unsupported(format!("{op} not supported by adapter"))) })
}

/// Fixed 7-area runtime adapter contract shared by `GodotAdapter`, `UnrealAdapter`,
/// `UnityAdapter`, `SdkAdapter`, and `ExternalPluginAdapter`.
pub trait EngineAdapter: Send {
    // ── 1. Lifecycle (required) ──────────────────────────────────────────────

    fn engine_kind(&self) -> GameEngineKind;

    /// Non-engine framework specification `(framework, ui, language)` when backed by a framework adapter.
    fn framework_spec(&self) -> Option<FrameworkSpec> {
        None
    }

    /// Unified target identity for session routing and diagnostics.
    fn target_kind(&self) -> GameTargetKind {
        match self.framework_spec() {
            Some(spec) => GameTargetKind::Framework(spec),
            None => GameTargetKind::Engine {
                engine: self.engine_kind(),
            },
        }
    }

    /// Live active process PID when an adapter upgrades or discovers its target PID after launch/attach.
    fn active_pid(&self) -> Option<u32> {
        None
    }

    /// Optional viewport dimensions `(width, height)` observed passively from logs or runtime diagnostics.
    fn observed_viewport(&self) -> Option<(u32, u32)> {
        None
    }

    /// Optional structured runtime metadata (e.g. framework version, renderer, CLR version) for `diag`.
    fn runtime_metadata(&self) -> Option<Value> {
        None
    }

    fn capabilities(&self) -> CapabilitySet;

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>>;

    fn launch(
        &mut self,
        config: LaunchConfig,
    ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>>;

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>>;

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>>;

    /// Optional batch sync called once at the start of `GameSession::refresh_snapshot` so
    /// adapters can fetch scene/clock/camera/telemetry in one round-trip or VM suspend window.
    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async { Ok(AdapterDispatch::Handled(())) })
    }

    // ── 2. Scene & State (engine-native; optional) ───────────────────────────

    fn scene_name(&mut self) -> AdapterFuture<'_, AdapterResult<(String, u64)>> {
        ready_unsupported("scene_name")
    }

    fn scene_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        ready_unsupported("scene_tree")
    }

    fn find_entities(
        &mut self,
        _query: &FindGameQuery,
    ) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        ready_default()
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        ready_unsupported("camera")
    }

    fn raycast(&mut self, _x: f32, _y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        ready_unsupported("raycast")
    }

    fn get_props(
        &mut self,
        _entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        ready_unsupported("get_props")
    }

    fn set_prop(
        &mut self,
        _entity_id: u64,
        _key: &str,
        _value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        ready_unsupported("set_prop")
    }

    fn watch_props(
        &mut self,
        _entity_ids: &[u64],
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<u64, BTreeMap<String, Value>>>> {
        ready_unsupported("watch_props")
    }

    fn invoke(
        &mut self,
        _target: &str,
        _method: &str,
        _args: &[Value],
    ) -> AdapterFuture<'_, AdapterResult<Value>> {
        ready_unsupported("invoke")
    }

    // ── 3. UI (defaults to Core Accessibility Provider) ──────────────────────

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        ready_default()
    }

    fn ui_action(
        &mut self,
        _ui_id: u64,
        _op: &UiActionOp,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        ready_default()
    }

    // ── 4. Input (defaults to Core OS Input Provider) ────────────────────────

    fn send_input(&mut self, _event: &InputEvent) -> AdapterFuture<'_, AdapterResult<()>> {
        ready_default()
    }

    // ── 5. Renderer (defaults to Core Compositor -> wgpu Filmstrip) ──────────

    fn capture_frame(&mut self) -> AdapterFuture<'_, AdapterResult<FrameCapture>> {
        ready_default()
    }

    fn capture_buffers(
        &mut self,
        _kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        ready_unsupported("capture_buffers")
    }

    fn set_debug_draw(&mut self, _mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        ready_unsupported("set_debug_draw")
    }

    // ── 6. Clock (defaults to wall-clock fallback) ───────────────────────────

    fn clock_state(&mut self) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        ready_default()
    }

    fn clock_op(&mut self, _op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        ready_unsupported("clock_op")
    }

    // ── 7. Telemetry (defaults to Core process stdout/stderr + OS stats) ─────

    fn drain_logs(&mut self, _since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        ready_default()
    }

    fn perf_metrics(&mut self) -> AdapterFuture<'_, AdapterResult<PerfMetrics>> {
        ready_default()
    }

    /// Engine-native audio sources and/or signal metering (falls back to OS per-process loopback).
    fn audio_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<AudioSnapshot>> {
        ready_default()
    }

    /// Engine-native short audio clip capture (falls back to OS per-process loopback).
    fn audio_capture(
        &mut self,
        _duration_ms: u64,
    ) -> AdapterFuture<'_, AdapterResult<AudioCapture>> {
        ready_default()
    }

    /// Mute/unmute engine audio output if supported natively.
    fn audio_set_muted(&mut self, _muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        ready_unsupported("audio_set_muted")
    }

    /// Load/switch to a scene or level by engine path/name (e.g. `res://...`, `Level2`, `/Game/Maps/...`).
    fn scene_load(&mut self, _path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        ready_unsupported("scene_load")
    }

    /// Execute an engine-native developer console command (e.g. UE5 `ExecuteConsoleCommand`).
    fn console_command(&mut self, _command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        ready_unsupported("console_command")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MinimalAdapter;

    impl EngineAdapter for MinimalAdapter {
        fn engine_kind(&self) -> GameEngineKind {
            GameEngineKind::External
        }
        fn capabilities(&self) -> CapabilitySet {
            CapabilitySet::default()
        }
        fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn launch(&mut self, c: LaunchConfig) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
            Box::pin(async move {
                Ok(TargetInfo { id: "t1".into(), engine: c.engine, title: c.target_path, pid: None, endpoint: None })
            })
        }
        fn attach(&mut self, id: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
            let id = id.to_string();
            Box::pin(async move {
                Ok(TargetInfo { id, engine: GameEngineKind::External, title: "stub".into(), pid: None, endpoint: None })
            })
        }
        fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
            Box::pin(async { Ok(()) })
        }
    }

    #[test]
    fn engine_adapter_is_object_safe_and_shared_tables_work() {
        let _boxed: Box<dyn EngineAdapter> = Box::new(MinimalAdapter);
        assert_eq!(unsupported_diag("no invoke").code, DiagnosticCode::Unsupported);

        let mut ids = EntityIdTable::new();
        let a = ids.intern("/Game/Maps/Main.Main:PersistentLevel.Hero_0");
        let b = ids.intern("/Game/Maps/Main.Main:PersistentLevel.Hero_0");
        let c = ids.intern("/Game/Maps/Main.Main:PersistentLevel.Boss_0");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(ids.resolve(a), Some("/Game/Maps/Main.Main:PersistentLevel.Hero_0"));

        let mut logs = LogRingBuffer::with_capacity(2);
        let s1 = logs.push(LogLevel::Info, "ue5", "boot", None);
        let s2 = logs.push(LogLevel::Warn, "ue5", "warn", None);
        let s3 = logs.push(LogLevel::Error, "ue5", "boom", Some("fn".into()));
        assert_eq!((s1, s2, s3), (1, 2, 3));
        let recent = logs.drain_since(1);
        assert_eq!(recent.len(), 2);
        assert_eq!(recent[1].message, "boom");
    }
}
