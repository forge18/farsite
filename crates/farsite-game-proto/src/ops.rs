//! Capability negotiation, CLI/IPC commands, input/clock operations, and external plugin RPC types.

use crate::{
    EntityRef, FilmstripReport, GAME_IPC_PROTOCOL_VERSION, GameAssertOp, GameDiagnostic,
    GameProbeOp, WaitGameSpec, WorldDiff, WorldMap, WorldZoomView,
};
use farsite_core::{Rect, ShotFormat, WirePayload};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameEngineKind {
    #[default]
    Auto,
    Godot,
    Unreal,
    Unity,
    #[serde(rename = "gamemaker")]
    GameMaker,
    #[serde(rename = "rpgmaker")]
    RpgMaker,
    #[serde(rename = "gdevelop")]
    GDevelop,
    Sdk,
    External,
}

impl GameEngineKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Godot => "godot",
            Self::Unreal => "unreal",
            Self::Unity => "unity",
            Self::GameMaker => "gamemaker",
            Self::RpgMaker => "rpgmaker",
            Self::GDevelop => "gdevelop",
            Self::Sdk => "sdk",
            Self::External => "external",
        }
    }
}

/// Non-engine game frameworks supported by out-of-process, binding-agnostic adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GameFrameworkKind {
    #[serde(rename = "sdl3")]
    Sdl3,
    #[serde(rename = "raylib")]
    Raylib,
    #[serde(rename = "monogame")]
    MonoGame,
    #[serde(rename = "libgdx")]
    LibGdx,
    #[serde(rename = "love")]
    Love,
    #[serde(rename = "bevy")]
    Bevy,
    #[serde(rename = "phaser")]
    Phaser,
    #[serde(rename = "sfml")]
    Sfml,
    #[serde(rename = "fna")]
    Fna,
    #[serde(rename = "pygame")]
    Pygame,
    #[serde(rename = "cocos2dx")]
    Cocos2dx,
    #[serde(rename = "renpy")]
    RenPy,
}

impl GameFrameworkKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Sdl3 => "sdl3",
            Self::Raylib => "raylib",
            Self::MonoGame => "monogame",
            Self::LibGdx => "libgdx",
            Self::Love => "love",
            Self::Bevy => "bevy",
            Self::Phaser => "phaser",
            Self::Sfml => "sfml",
            Self::Fna => "fna",
            Self::Pygame => "pygame",
            Self::Cocos2dx => "cocos2dx",
            Self::RenPy => "renpy",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Sdl3 => "SDL3",
            Self::Raylib => "Raylib",
            Self::MonoGame => "MonoGame",
            Self::LibGdx => "LibGDX",
            Self::Love => "LÖVE",
            Self::Bevy => "Bevy",
            Self::Phaser => "Phaser",
            Self::Sfml => "SFML",
            Self::Fna => "FNA",
            Self::Pygame => "Pygame",
            Self::Cocos2dx => "Cocos2d-x",
            Self::RenPy => "Ren'Py",
        }
    }

    /// Default UI module suggested when a user selects this framework without `--ui`.
    pub const fn default_ui(self) -> GameUiKind {
        match self {
            Self::Sdl3 | Self::Sfml => GameUiKind::ImGui,
            Self::Raylib => GameUiKind::Raygui,
            Self::MonoGame | Self::Fna => GameUiKind::Myra,
            Self::LibGdx => GameUiKind::Scene2d,
            Self::Love => GameUiKind::Custom,
            Self::Pygame => GameUiKind::PygameGui,
            Self::Bevy => GameUiKind::BevyUi,
            Self::Phaser => GameUiKind::Dom,
            Self::Cocos2dx => GameUiKind::CocosUi,
            Self::RenPy => GameUiKind::RenPyScreens,
        }
    }

    /// Common UI modules paired with this framework (default listed first).
    pub const fn common_uis(self) -> &'static [GameUiKind] {
        match self {
            Self::Sdl3 | Self::Sfml => &[GameUiKind::ImGui, GameUiKind::RmlUi, GameUiKind::Custom],
            Self::Raylib => &[GameUiKind::Raygui, GameUiKind::ImGui, GameUiKind::Custom],
            Self::MonoGame | Self::Fna => &[GameUiKind::Myra, GameUiKind::ImGui, GameUiKind::Custom],
            Self::LibGdx => &[GameUiKind::Scene2d, GameUiKind::ImGui, GameUiKind::Custom],
            Self::Love => &[GameUiKind::Custom, GameUiKind::ImGui],
            Self::Pygame => &[GameUiKind::PygameGui, GameUiKind::Custom, GameUiKind::ImGui],
            Self::Cocos2dx => &[GameUiKind::CocosUi, GameUiKind::ImGui, GameUiKind::Custom],
            Self::RenPy => &[GameUiKind::RenPyScreens, GameUiKind::Custom],
            Self::Bevy => &[
                GameUiKind::BevyUi,
                GameUiKind::Egui,
                GameUiKind::ImGui,
                GameUiKind::Custom,
            ],
            Self::Phaser => &[GameUiKind::Dom, GameUiKind::Custom],
        }
    }
}

/// UI middleware or custom UI mode paired with a non-engine framework session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GameUiKind {
    #[serde(rename = "imgui")]
    ImGui,
    #[serde(rename = "rmlui")]
    RmlUi,
    #[serde(rename = "raygui")]
    Raygui,
    #[serde(rename = "myra")]
    Myra,
    #[serde(rename = "pygame_gui", alias = "pygame-gui")]
    PygameGui,
    #[serde(rename = "bevy-ui")]
    BevyUi,
    #[serde(rename = "egui")]
    Egui,
    #[serde(rename = "scene2d")]
    Scene2d,
    #[serde(rename = "dom")]
    Dom,
    #[serde(rename = "cocos-ui")]
    CocosUi,
    #[serde(rename = "renpy-screens")]
    RenPyScreens,
    #[serde(rename = "custom")]
    Custom,
}

impl GameUiKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ImGui => "imgui",
            Self::RmlUi => "rmlui",
            Self::Raygui => "raygui",
            Self::Myra => "myra",
            Self::PygameGui => "pygame_gui",
            Self::BevyUi => "bevy-ui",
            Self::Egui => "egui",
            Self::Scene2d => "scene2d",
            Self::Dom => "dom",
            Self::CocosUi => "cocos-ui",
            Self::RenPyScreens => "renpy-screens",
            Self::Custom => "custom",
        }
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::ImGui => "Dear ImGui",
            Self::RmlUi => "RmlUi",
            Self::Raygui => "raygui",
            Self::Myra => "Myra",
            Self::PygameGui => "pygame_gui",
            Self::BevyUi => "Bevy UI",
            Self::Egui => "egui",
            Self::Scene2d => "Scene2D",
            Self::Dom => "DOM",
            Self::CocosUi => "CocosGUI",
            Self::RenPyScreens => "Ren'Py Screens",
            Self::Custom => "Custom UI",
        }
    }
}

/// Programming language of a framework-backed game (controls `.NET` IPC and Language SDK hints).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GameLanguageKind {
    C,
    Cpp,
    Csharp,
    Gdscript,
    Go,
    Haxe,
    Java,
    Js,
    Lua,
    Odin,
    Python,
    Ruby,
    Rust,
    Ts,
    Zig,
    Other,
}

impl GameLanguageKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::C => "c",
            Self::Cpp => "cpp",
            Self::Csharp => "csharp",
            Self::Gdscript => "gdscript",
            Self::Go => "go",
            Self::Haxe => "haxe",
            Self::Java => "java",
            Self::Js => "js",
            Self::Lua => "lua",
            Self::Odin => "odin",
            Self::Python => "python",
            Self::Ruby => "ruby",
            Self::Rust => "rust",
            Self::Ts => "ts",
            Self::Zig => "zig",
            Self::Other => "other",
        }
    }

    /// Matching `farsite-game sdk install --language <arg>` name when a built-in SDK exists.
    pub const fn sdk_install_language(self) -> Option<&'static str> {
        match self {
            Self::C => Some("c"),
            Self::Cpp => Some("cpp"),
            Self::Csharp => Some("csharp"),
            Self::Gdscript => Some("gdscript"),
            Self::Go => Some("go"),
            Self::Haxe => Some("haxe"),
            Self::Java => Some("java"),
            Self::Js | Self::Ts => Some("typescript"),
            Self::Lua => Some("lua"),
            Self::Odin => Some("odin"),
            Self::Python => Some("python"),
            Self::Ruby => Some("ruby"),
            Self::Rust => Some("rust"),
            Self::Zig => Some("zig"),
            Self::Other => None,
        }
    }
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

/// Validated `(framework, ui, language)` tuple for non-engine framework sessions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FrameworkSpec {
    pub framework: GameFrameworkKind,
    pub ui: GameUiKind,
    pub language: GameLanguageKind,
}

/// Mutually exclusive session target: either an engine or a complete framework tuple.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GameTargetKind {
    Engine { engine: GameEngineKind },
    Framework(FrameworkSpec),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameRequestOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine: Option<GameEngineKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub framework: Option<GameFrameworkKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ui: Option<GameUiKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub language: Option<GameLanguageKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl GameRequestOptions {
    /// Enforce the mutual-exclusion invariant between `--engine` and the complete
    /// `(--framework, --ui, --language)` tuple in one place.
    pub fn resolve_target(&self) -> Result<GameTargetKind, String> {
        let fw_any = self.framework.is_some() || self.ui.is_some() || self.language.is_some();
        if self.engine.is_some() && fw_any {
            return Err(
                "--engine cannot be combined with --framework, --ui, or --language".into(),
            );
        }
        match (self.framework, self.ui, self.language) {
            (Some(framework), Some(ui), Some(language)) => Ok(GameTargetKind::Framework(
                FrameworkSpec {
                    framework,
                    ui,
                    language,
                },
            )),
            (None, None, None) => Ok(GameTargetKind::Engine {
                engine: self.engine.unwrap_or_default(),
            }),
            (Some(fw), None, lang) => {
                let default_ui = fw.default_ui().as_str();
                let uis = fw
                    .common_uis()
                    .iter()
                    .map(|u| u.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                let lang_hint = lang.map_or("<lang>", GameLanguageKind::as_str);
                Err(format!(
                    "--ui is required for {} (default UI module: `{default_ui}`; options: {uis}). Pass `--framework {} --ui {default_ui} --language {lang_hint}`.",
                    fw.display_name(),
                    fw.as_str(),
                ))
            }
            (Some(fw), Some(ui), None) => Err(format!(
                "--language is required with `--framework {} --ui {}` (e.g. `--language <lang>`).",
                fw.as_str(),
                ui.as_str(),
            )),
            _ => Err(
                "--framework, --ui, and --language must be specified together (e.g. --framework raylib --ui imgui --language csharp)"
                    .into(),
            ),
        }
    }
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
