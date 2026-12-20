//! Capture, screenshot, filmstrip, listen, PDF, readability, and probe wire options.

use super::ShotFormat;
use crate::{Rect, SnapshotRef};
use serde::{Deserialize, Serialize};

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilmstripStart {
    Before,
    DelayMs(u64),
}

impl Default for FilmstripStart {
    fn default() -> Self {
        Self::DelayMs(0)
    }
}

impl std::str::FromStr for FilmstripStart {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim().to_ascii_lowercase();
        if trimmed == "before" {
            return Ok(Self::Before);
        }
        let num = trimmed.strip_suffix("ms").unwrap_or(&trimmed);
        num.parse::<u64>()
            .map(Self::DelayMs)
            .map_err(|_| format!("invalid --shot-start '{s}': expected 'before' or milliseconds (e.g. '0', '200', '200ms')"))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct InlineCaptureOptions {
    #[serde(default)]
    pub shot: bool,
    #[serde(default)]
    pub filmstrip: bool,
    #[serde(default)]
    pub start: FilmstripStart,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    #[serde(default)]
    pub annotate: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
}

impl InlineCaptureOptions {
    pub fn is_active(&self) -> bool {
        self.shot || self.filmstrip
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListenOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    #[serde(default)]
    pub base64: bool,
    #[serde(default)]
    pub transcribe: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcribe_cmd: Option<String>,
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShotOptions {
    pub annotate: bool,
    pub filmstrip: bool,
    pub full_page: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<SnapshotRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    pub base64: bool,
    pub stdout: bool,
    pub format: ShotFormat,
    pub quality: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_width: Option<u32>,
    #[serde(default)]
    pub start: FilmstripStart,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mask: Vec<SnapshotRef>,
    #[serde(default)]
    pub disable_animations: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<(u32, u32, u32, u32)>,
    #[serde(default)]
    pub omit_background: bool,
}

impl Default for ShotOptions {
    fn default() -> Self {
        Self {
            annotate: false,
            filmstrip: false,
            full_page: false,
            target_ref: None,
            out: None,
            base64: false,
            stdout: false,
            format: ShotFormat::Png,
            quality: 78,
            max_width: None,
            start: FilmstripStart::default(),
            duration_ms: None,
            interval_ms: None,
            mask: Vec::new(),
            disable_animations: false,
            clip: None,
            omit_background: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffShotReport {
    pub r#match: bool,
    pub changed_pixels: u64,
    pub total_pixels: u64,
    pub changed_pct: f32,
    pub diff_boxes: Vec<Rect>,
    pub affected_refs: Vec<SnapshotRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub out_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
}


#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PdfOptions {
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<String>,
    #[serde(default)]
    pub landscape: bool,
    #[serde(default = "default_true")]
    pub print_background: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub margin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header_template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer_template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_ranges: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<f32>,
}

impl PdfOptions {
    pub fn from_path(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            format: None,
            landscape: false,
            print_background: true,
            margin: None,
            header_template: None,
            footer_template: None,
            page_ranges: None,
            scale: None,
        }
    }
}


#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFormat {
    #[default]
    Md,
    Text,
    Json,
}


fn default_probe_padding() -> u32 {
    8
}

/// Bidirectional spatial/visual probing (`farsite probe`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ProbeOp {
    /// Stitch tight padded micro-crops of candidate `@gN:eM` refs into one labeled strip.
    Refs {
        refs: Vec<SnapshotRef>,
        #[serde(default = "default_probe_padding")]
        padding: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
        #[serde(default)]
        base64: bool,
    },
    /// Reverse hit-test: resolve screen `(x, y)` to stacked semantic refs.
    Point { x: f32, y: f32 },
    /// Spatial query: return all visible refs intersecting a screen rectangle.
    Box {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
}
