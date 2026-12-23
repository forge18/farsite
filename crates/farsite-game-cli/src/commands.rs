//! Clap CLI grammar for `farsite-game`.

mod interact;
mod session;
mod verify;

pub use interact::{
    AudioSubcommand, ClockSubcommand, InputRecordSubcommand, InputSubcommand, SceneSubcommand,
    UiSubcommand,
};
pub use session::{
    CliEngine, CliFramework, CliLanguage, CliUi, DaemonSubcommand, SdkSubcommand,
    SessionSubcommand, SkillSubcommand, TraceSubcommand,
};
pub use verify::{
    AssertAudioSubcommand, AssertSubcommand, AuditSubcommand, CliBufferKind, CliCmp, CliDebugDraw,
    CliDiffMode, CliShotFormat,
};

use clap::{Parser, Subcommand};
use std::path::PathBuf;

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
    #[arg(long, conflicts_with = "engine")]
    pub framework: Option<CliFramework>,
    #[arg(id = "framework_ui", long = "ui", conflicts_with = "engine")]
    pub ui: Option<CliUi>,
    #[arg(id = "framework_language", long = "language", conflicts_with = "engine")]
    pub language: Option<CliLanguage>,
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
    /// Start an already-built game binary/.app/.dll/.jar/.py or explicit runtime command (pass args after `--`).
    Launch {
        /// Built game executable/.app, runnable artifact (.dll/.jar/.py), or explicit runtime command.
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
