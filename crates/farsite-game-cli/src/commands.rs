//! Clap CLI grammar for `farsite-game`.

use clap::{Parser, Subcommand, ValueEnum};
use farsite_game_proto::{BufferKind, CompareOp, DebugDrawMode, GameEngineKind, ShotFormat};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliEngine {
    Auto,
    Godot,
    Unreal,
    Unity,
    Sdk,
    #[value(alias = "plugin")]
    External,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliDiffMode {
    #[value(name = "3d")]
    Perceptual3d,
    #[value(name = "ui")]
    CrispUi,
}

impl From<CliEngine> for GameEngineKind {
    fn from(value: CliEngine) -> Self {
        match value {
            CliEngine::Auto => Self::Auto,
            CliEngine::Godot => Self::Godot,
            CliEngine::Unreal => Self::Unreal,
            CliEngine::Unity => Self::Unity,
            CliEngine::Sdk => Self::Sdk,
            CliEngine::External => Self::External,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliShotFormat {
    Png,
    Jpeg,
    Webp,
}

impl From<CliShotFormat> for ShotFormat {
    fn from(value: CliShotFormat) -> Self {
        match value {
            CliShotFormat::Png => Self::Png,
            CliShotFormat::Jpeg => Self::Jpeg,
            CliShotFormat::Webp => Self::Webp,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliDebugDraw {
    Normal,
    Wireframe,
    Overdraw,
    Lighting,
    Unshaded,
}

impl From<CliDebugDraw> for DebugDrawMode {
    fn from(value: CliDebugDraw) -> Self {
        match value {
            CliDebugDraw::Normal => Self::Normal,
            CliDebugDraw::Wireframe => Self::Wireframe,
            CliDebugDraw::Overdraw => Self::Overdraw,
            CliDebugDraw::Lighting => Self::Lighting,
            CliDebugDraw::Unshaded => Self::Unshaded,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliBufferKind {
    Color,
    Depth,
    Normals,
    Basecolor,
    Roughness,
    CustomDepth,
    Gbuffer,
}

impl From<CliBufferKind> for BufferKind {
    fn from(value: CliBufferKind) -> Self {
        match value {
            CliBufferKind::Color => Self::Color,
            CliBufferKind::Depth => Self::Depth,
            CliBufferKind::Normals => Self::Normals,
            CliBufferKind::Basecolor => Self::BaseColor,
            CliBufferKind::Roughness => Self::Roughness,
            CliBufferKind::CustomDepth => Self::CustomDepth,
            CliBufferKind::Gbuffer => Self::GBuffer,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliCmp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
}

impl From<CliCmp> for CompareOp {
    fn from(value: CliCmp) -> Self {
        match value {
            CliCmp::Eq => Self::Eq,
            CliCmp::Ne => Self::Ne,
            CliCmp::Lt => Self::Lt,
            CliCmp::Le => Self::Le,
            CliCmp::Gt => Self::Gt,
            CliCmp::Ge => Self::Ge,
            CliCmp::Contains => Self::Contains,
        }
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "farsite-game",
    version,
    about = "Agent-first zero-injection runtime CLI for game engines"
)]
pub struct GameCli {
    #[arg(long, global = true)]
    pub session: Option<String>,
    #[arg(long, global = true)]
    pub engine: Option<CliEngine>,
    #[arg(long, global = true)]
    pub socket: Option<PathBuf>,
    #[arg(long, global = true)]
    pub timeout_ms: Option<u64>,
    #[arg(long, global = true)]
    pub json: bool,
    #[arg(long, global = true, value_delimiter = ',')]
    pub fields: Vec<String>,
    #[command(subcommand)]
    pub command: GameCommand,
}

#[derive(Debug, Subcommand)]
pub enum GameCommand {
    Targets,
    Launch {
        target: String,
        #[arg(long, default_value_t = true, num_args = 0..=1, default_missing_value = "true", action = clap::ArgAction::Set)]
        accessibility: bool,
        #[arg(long)]
        no_accessibility: bool,
        #[arg(last = true)]
        args: Vec<String>,
    },
    Attach {
        target: String,
    },
    Detach,
    Map,
    Zoom {
        scope: String,
    },
    Find {
        #[arg(default_value = "")]
        query: String,
        #[arg(long)]
        ui: bool,
        #[arg(long)]
        world: bool,
        #[arg(long, alias = "type")]
        kind: Option<String>,
        #[arg(long)]
        near: Option<String>,
        #[arg(long)]
        within: Option<f32>,
        #[arg(long)]
        in_frustum: bool,
        #[arg(long)]
        strict: bool,
        #[arg(long, default_value_t = 25)]
        limit: usize,
    },
    Inspect {
        target: String,
    },
    Set {
        target: String,
        assignment: String,
    },
    Call {
        target: String,
        method: String,
        args: Vec<String>,
    },
    Ui {
        #[command(subcommand)]
        op: UiSubcommand,
    },
    Input {
        #[arg(long, global = true)]
        filmstrip: bool,
        #[arg(long, global = true, value_delimiter = ',')]
        watch: Vec<String>,
        #[command(subcommand)]
        op: InputSubcommand,
    },
    Audio {
        #[command(subcommand)]
        op: Option<AudioSubcommand>,
    },
    Clock {
        #[command(subcommand)]
        op: ClockSubcommand,
    },
    Wait {
        #[arg(long)]
        scene: Option<String>,
        #[arg(long)]
        ui_text: Option<String>,
        #[arg(long)]
        entity: Option<String>,
        #[arg(long = "prop")]
        props: Vec<String>,
        #[arg(long)]
        error: bool,
        #[arg(long)]
        ticks: Option<u64>,
        #[arg(long)]
        audio: bool,
        #[arg(long)]
        any: bool,
        #[arg(long, default_value_t = 5000)]
        timeout: u64,
    },
    Assert {
        #[arg(long)]
        not: bool,
        #[command(subcommand)]
        op: AssertSubcommand,
    },
    Probe {
        refs: Vec<String>,
        #[arg(long)]
        at: Option<String>,
        #[arg(long)]
        pixel: Option<String>,
        #[arg(long, default_value_t = 8)]
        padding: u32,
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        base64: bool,
    },
    Shot {
        #[arg(long)]
        annotate: bool,
        #[arg(long = "ref")]
        target: Option<String>,
        #[arg(long, default_value = "png")]
        format: CliShotFormat,
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        base64: bool,
    },
    Buffers {
        #[arg(long)]
        list: bool,
        kinds: Vec<String>,
    },
    DebugDraw {
        mode: CliDebugDraw,
    },
    Filmstrip {
        #[arg(long, default_value_t = 500)]
        duration_ms: u64,
        #[arg(long)]
        duration: Option<String>,
        #[arg(long)]
        frames: Option<u32>,
        #[arg(long)]
        roi: Option<String>,
        #[arg(long)]
        target: Option<String>,
        #[arg(long)]
        strip_out: Option<String>,
    },
    DiffShot {
        baseline: String,
        #[arg(long)]
        crisp_ui: bool,
        #[arg(long)]
        mode: Option<CliDiffMode>,
        #[arg(long, default_value_t = 0.02)]
        threshold: f64,
        #[arg(long = "mask")]
        masks: Vec<String>,
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        base64: bool,
    },
    Scene {
        #[command(subcommand)]
        op: SceneSubcommand,
    },
    Console {
        #[arg(required = true)]
        command: Vec<String>,
    },
    Audit {
        #[command(subcommand)]
        op: AuditSubcommand,
    },
    Diag,
    Trace {
        #[command(subcommand)]
        op: TraceSubcommand,
    },
    Batch {
        #[arg(long)]
        file: Option<PathBuf>,
    },
    Session {
        #[command(subcommand)]
        op: SessionSubcommand,
    },
    Daemon {
        #[command(subcommand)]
        op: Option<DaemonSubcommand>,
    },
    Skill {
        #[command(subcommand)]
        op: SkillSubcommand,
    },
    /// Preview and explicitly install a development SDK.
    Sdk {
        #[command(subcommand)]
        op: SdkSubcommand,
    },
    /// Check host OS permissions, installed engines, and optional project dev-protocol config.
    Doctor {
        /// Optional path to a Defold, Godot, Unity, or Unreal project to inspect.
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Guided per-OS interactive walkthrough for enabling OS permissions and verifying engine setup.
    Setup {
        /// Optional path to a Defold, Godot, Unity, or Unreal project to inspect.
        #[arg(long)]
        project: Option<PathBuf>,
        /// Automatically open each required OS settings pane (e.g. macOS System Settings).
        #[arg(long)]
        open: bool,
        /// Print OS-specific instructions without prompting interactively.
        #[arg(long)]
        non_interactive: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SdkSubcommand {
    /// Detect a project, preview its SDK, and ask before changing files.
    Install {
        /// Project directory or manifest; defaults to the current directory.
        path: Option<PathBuf>,
        /// Choose a language explicitly instead of using the detected recommendation.
        #[arg(long)]
        language: Option<String>,
        /// Override the Defold SDK ZIP URL (by default, the GitHub release matching this CLI).
        #[arg(long)]
        library_url: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum UiSubcommand {
    Click { target: String },
    Focus { target: String },
    Set { target: String, value: String },
}

#[derive(Debug, Subcommand)]
pub enum InputSubcommand {
    Key {
        key: String,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Hold {
        key: String,
        #[arg(long, default_value_t = 500)]
        for_ms: u64,
    },
    Down {
        key: String,
    },
    Up {
        key: String,
    },
    Type {
        text: String,
    },
    Chord {
        keys: Vec<String>,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Click {
        x: f32,
        y: f32,
        #[arg(long, default_value = "left")]
        button: String,
    },
    Move {
        x: f32,
        y: f32,
    },
    Drag {
        from_x: f32,
        from_y: f32,
        to_x: f32,
        to_y: f32,
        #[arg(long, default_value = "left")]
        button: String,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Scroll {
        #[arg(allow_hyphen_values = true)]
        dx: f32,
        #[arg(allow_hyphen_values = true)]
        dy: f32,
        #[arg(long)]
        x: Option<f32>,
        #[arg(long)]
        y: Option<f32>,
    },
    Delta {
        #[arg(allow_hyphen_values = true)]
        dx: f32,
        #[arg(allow_hyphen_values = true)]
        dy: f32,
    },
    GamepadAxis {
        axis: String,
        #[arg(allow_hyphen_values = true)]
        value: f32,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    GamepadButton {
        button: String,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    /// Read OS gamepad state while the attached game is focused; sends no input.
    GamepadRead,
    /// Send composite gamepad state (axes + buttons held simultaneously).
    GamepadState {
        /// Axis assignments in `axis=value` form (repeatable, e.g. `--axis left_x=0.8`).
        #[arg(long = "axis")]
        axes: Vec<String>,
        /// Gamepad buttons to hold simultaneously (repeatable, e.g. `--button a`).
        #[arg(long = "button")]
        buttons: Vec<String>,
        #[arg(long)]
        for_ms: Option<u64>,
    },
    Record {
        #[command(subcommand)]
        op: InputRecordSubcommand,
    },
    Replay {
        file: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum InputRecordSubcommand {
    Start,
    Stop { out: String },
}

#[derive(Debug, Subcommand)]
pub enum AudioSubcommand {
    /// Inspect active audio sources, mute state, RMS/peak levels, and clipping.
    Status,
    /// Mute game audio output (when supported natively by the engine).
    Mute,
    /// Unmute game audio output (when supported natively by the engine).
    Unmute,
    /// Capture a short audio clip (WAV + signal metering) from the engine or OS per-process loopback.
    Capture {
        #[arg(long, default_value_t = 500)]
        duration_ms: u64,
        #[arg(long)]
        out: Option<String>,
        #[arg(long)]
        base64: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClockSubcommand {
    Pause,
    Resume,
    Step {
        #[arg(default_value_t = 1)]
        frames: u32,
    },
    Timescale {
        scale: f32,
    },
    Status,
}

#[derive(Debug, Subcommand)]
pub enum AssertSubcommand {
    Prop {
        target: String,
        key: String,
        cmp: CliCmp,
        value: String,
    },
    Exists {
        query: String,
        #[arg(long)]
        ui: bool,
    },
    Ui,
    Wiring,
    Fps {
        min: f32,
    },
    Vram {
        max_mb: f32,
    },
    FrameTimeP95 {
        max_ms: f32,
    },
    HitchRate {
        max_pct: f32,
        #[arg(long, default_value_t = 33.3)]
        threshold_ms: f32,
    },
    Pixel {
        x: u32,
        y: u32,
        hex: String,
        #[arg(long, default_value_t = 8)]
        tolerance: u8,
    },
    MemGrowth {
        max_mb: f32,
        #[arg(long)]
        max_mb_per_min: Option<f32>,
    },
    DiffShot {
        baseline: String,
        #[arg(long)]
        crisp_ui: bool,
        #[arg(long)]
        mode: Option<CliDiffMode>,
        #[arg(long, default_value_t = 0.02)]
        threshold: f64,
        #[arg(long = "mask")]
        masks: Vec<String>,
    },
    Audio {
        #[command(subcommand)]
        check: AssertAudioSubcommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum AssertAudioSubcommand {
    Playing,
    Silent,
    NoClipping,
    Source {
        name: String,
    },
    Band {
        min_hz: f32,
        max_hz: f32,
        #[arg(long, allow_hyphen_values = true, default_value_t = -45.0)]
        min_db: f32,
        #[arg(long, default_value_t = 400)]
        duration_ms: u64,
    },
}

#[derive(Debug, Subcommand)]
pub enum SceneSubcommand {
    /// Load a scene/level natively in the attached game engine.
    Load { path: String },
}

#[derive(Debug, Subcommand)]
pub enum AuditSubcommand {
    Ui,
    Wiring,
}

#[derive(Debug, Subcommand)]
pub enum TraceSubcommand {
    Start,
    Stop {
        out: String,
    },
    Inspect {
        file: String,
        #[arg(long)]
        failures: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SessionSubcommand {
    List,
    Close { name: Option<String> },
}

#[derive(Debug, Subcommand)]
pub enum DaemonSubcommand {
    Status,
    Stop,
}

#[derive(Debug, Subcommand)]
pub enum SkillSubcommand {
    Print,
}
