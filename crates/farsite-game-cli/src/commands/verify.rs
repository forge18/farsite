//! Verification, assertion, audit, and visual capture CLI value enums and subcommands.

use clap::{Subcommand, ValueEnum};
use farsite_game_proto::{BufferKind, CompareOp, DebugDrawMode, ShotFormat};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliDiffMode {
    #[value(name = "3d")]
    Perceptual3d,
    #[value(name = "ui")]
    CrispUi,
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
pub enum AuditSubcommand {
    Ui,
    Wiring,
}
