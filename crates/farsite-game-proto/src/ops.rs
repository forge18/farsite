//! Capability negotiation, CLI/IPC commands, input/clock operations, and external plugin RPC types.

use crate::{
    EntityRef, FilmstripReport, GAME_IPC_PROTOCOL_VERSION, GameAssertOp, GameDiagnostic,
    GameProbeOp, WaitGameSpec, WorldDiff, WorldMap, WorldZoomView,
};
use farsite_core::{Rect, ShotFormat, WirePayload};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameEngineKind {
    #[default]
    Auto,
    Godot,
    Unreal,
    Unity,
    Sdk,
    External,
}

/// Indicates how each of the 7 static capability areas is satisfied for a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilitySource {
    EngineNative,
    CoreDefault,
    Sdk,
    #[default]
    Unsupported,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilitySet {
    pub lifecycle: CapabilitySource,
    pub scene: CapabilitySource,
    pub ui: CapabilitySource,
    pub input: CapabilitySource,
    pub renderer: CapabilitySource,
    pub clock: CapabilitySource,
    pub telemetry: CapabilitySource,
    #[serde(default)]
    pub deep_buffers: bool,
    #[serde(default)]
    pub invoke: bool,
    #[serde(default)]
    pub single_step: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetInfo {
    pub id: String,
    pub engine: GameEngineKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchConfig {
    pub engine: GameEngineKind,
    pub target_path: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub enable_accessibility: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FindGameQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub ui_only: bool,
    #[serde(default)]
    pub world_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near: Option<EntityRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<f32>,
    #[serde(default)]
    pub in_frustum: bool,
    #[serde(default)]
    pub strict: bool,
    #[serde(default = "default_find_limit")]
    pub limit: usize,
}

fn default_find_limit() -> usize {
    25
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub enum ZoomScope {
    Ui,
    Frustum,
    Radius { meters: f32 },
    Entity { target: EntityRef },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum UiActionOp {
    Click,
    Focus,
    SetValue { value: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum InputEvent {
    KeyPress {
        key: String,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    KeyDown {
        key: String,
    },
    KeyUp {
        key: String,
    },
    TextType {
        text: String,
    },
    KeyChord {
        keys: Vec<String>,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    MouseMove {
        x: f32,
        y: f32,
    },
    MouseClick {
        x: f32,
        y: f32,
        #[serde(default = "default_mouse_button")]
        button: String,
    },
    MouseDrag {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        #[serde(default = "default_mouse_button")]
        button: String,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    MouseScroll {
        dx: f32,
        dy: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f32>,
    },
    MouseDelta {
        dx: f32,
        dy: f32,
    },
    GamepadAxis {
        axis: String,
        value: f32,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    GamepadButton {
        button: String,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
    /// Composite gamepad input applying multiple axes and buttons atomically for `duration_ms`.
    GamepadState {
        #[serde(default)]
        axes: Vec<(String, f32)>,
        #[serde(default)]
        buttons: Vec<String>,
        #[serde(default)]
        duration_ms: Option<u64>,
    },
}

fn default_mouse_button() -> String {
    "left".to_string()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AudioOp {
    Status,
    Mute,
    Unmute,
    Capture {
        #[serde(default = "default_audio_capture_ms")]
        duration_ms: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
        #[serde(default)]
        base64: bool,
    },
}

fn default_audio_capture_ms() -> u64 {
    500
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ClockOp {
    Pause,
    Resume,
    Step { frames: u32 },
    TimeScale { scale: f32 },
    Status,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BufferKind {
    Color,
    Depth,
    Normals,
    BaseColor,
    Roughness,
    CustomDepth,
    GBuffer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugDrawMode {
    Normal,
    Wireframe,
    Overdraw,
    Lighting,
    Unshaded,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FilmstripOptions {
    #[serde(default = "default_filmstrip_ms")]
    pub duration_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frames: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roi: Option<Rect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<EntityRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_out: Option<String>,
}

fn default_filmstrip_ms() -> u64 {
    500
}

fn default_diff_threshold() -> f64 {
    0.02
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameRequestOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<GameEngineKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum GameIpcCommand {
    Targets,
    Launch(LaunchConfig),
    Attach {
        target: String,
    },
    Detach,
    Map,
    Zoom(ZoomScope),
    Find(FindGameQuery),
    Inspect {
        target: EntityRef,
    },
    SetProp {
        target: EntityRef,
        key: String,
        value: Value,
    },
    Call {
        target: String,
        method: String,
        #[serde(default)]
        args: Vec<Value>,
    },
    UiAction {
        target: EntityRef,
        op: UiActionOp,
    },
    Input {
        event: InputEvent,
        #[serde(default)]
        filmstrip: Option<FilmstripOptions>,
        #[serde(default)]
        watch: Vec<String>,
    },
    InputGamepadReadTarget,
    InputRecordStart,
    InputRecordStop {
        out: String,
    },
    InputReplay {
        file: String,
    },
    Clock(ClockOp),
    Audio(AudioOp),
    SceneLoad {
        path: String,
    },
    Console {
        command: String,
    },
    Wait(WaitGameSpec),
    Assert {
        op: GameAssertOp,
        #[serde(default)]
        negate: bool,
    },
    Probe(GameProbeOp),
    Shot {
        #[serde(default)]
        annotate: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<EntityRef>,
        #[serde(default)]
        format: ShotFormat,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
        #[serde(default)]
        base64: bool,
    },
    BuffersList,
    Buffers {
        #[serde(default)]
        kinds: Vec<BufferKind>,
    },
    DebugDraw {
        mode: DebugDrawMode,
    },
    Filmstrip(FilmstripOptions),
    DiffShot {
        baseline: String,
        #[serde(default)]
        crisp_ui: bool,
        #[serde(default = "default_diff_threshold")]
        threshold: f64,
        #[serde(default)]
        masks: Vec<Rect>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
        #[serde(default)]
        base64: bool,
    },
    AuditUi,
    AuditWiring,
    Diag,
    TraceStart,
    TraceStop {
        out: String,
    },
    TraceInspect {
        file: String,
        #[serde(default)]
        failures_only: bool,
    },
    Batch {
        steps: Vec<GameIpcRequest>,
    },
    SessionList,
    SessionClose {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    DaemonStatus,
    DaemonStop,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameIpcRequest {
    pub options: GameRequestOptions,
    pub command: GameIpcCommand,
}

impl WirePayload for GameIpcRequest {
    fn timeout_ms(&self) -> Option<u64> {
        self.options.timeout_ms
    }

    fn protocol_version() -> u32 {
        GAME_IPC_PROTOCOL_VERSION
    }

    fn client_version() -> &'static str {
        env!("CARGO_PKG_VERSION")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum GameIpcResponse {
    Map(Box<WorldMap>),
    Zoom(Box<WorldZoomView>),
    Text {
        content: String,
    },
    Json {
        value: Value,
    },
    Diff {
        diff: Box<WorldDiff>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        filmstrip: Option<Box<FilmstripReport>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        diagnostic: Option<GameDiagnostic>,
    },
    Error {
        diagnostic: GameDiagnostic,
    },
}

/// Frame handoff envelope used by external plugins and custom-engine dev SDKs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "transport", rename_all = "snake_case")]
pub enum PluginFramePayload {
    SharedMemory {
        name: String,
        width: u32,
        height: u32,
        byte_len: usize,
    },
    FilePath {
        path: String,
        width: u32,
        height: u32,
    },
    GpuHandle {
        kind: String,
        handle: u64,
        width: u32,
        height: u32,
    },
}

/// Out-of-process JSON-RPC envelope shared by `ExternalPluginAdapter` and `SdkAdapter`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRpcRequest {
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRpcError {
    pub code: i32,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PluginRpcResponse {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<PluginRpcError>,
}
