//! Causal state diffs, temporal filmstrip reports, and structured diagnostics.

use crate::{EntityRef, LogEntry, Vec3};
use farsite_core::Rect;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticCode {
    StaleRef,
    Detached,
    Unsupported,
    InvalidQuery,
    Timeout,
    EngineError,
    TransportError,
    AssertionFailed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameDiagnostic {
    pub code: DiagnosticCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<EntityRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityMoveDelta {
    pub r#ref: EntityRef,
    pub name: String,
    pub from: Vec3,
    pub to: Vec3,
    pub displacement: f32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PropertyDelta {
    pub r#ref: EntityRef,
    pub key: String,
    pub before: Value,
    pub after: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiChange {
    pub r#ref: EntityRef,
    pub role: String,
    pub field: String,
    pub before: Value,
    pub after: Value,
}

/// `O(changed)` bookend state diff between two `WorldSnapshot`s.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorldDiff {
    pub from_tick: u64,
    pub to_tick: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scene_changed: Option<(String, String)>,
    #[serde(default)]
    pub spawned: Vec<EntityRef>,
    #[serde(default)]
    pub despawned: Vec<EntityRef>,
    #[serde(default)]
    pub moved: Vec<EntityMoveDelta>,
    #[serde(default)]
    pub property_changes: Vec<PropertyDelta>,
    #[serde(default)]
    pub ui_changes: Vec<UiChange>,
    #[serde(default)]
    pub errors_appeared: Vec<LogEntry>,
    pub no_effect: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilmstripEventKind {
    Idle,
    Motion,
    Flicker,
    Freeze,
    AnchorDrift,
}

/// Compact event interval folded across consecutive filmstrip frames.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilmstripInterval {
    pub kind: FilmstripEventKind,
    pub start_ms: u64,
    pub end_ms: u64,
    pub start_frame: u32,
    pub end_frame: u32,
    pub peak_changed_pct: f32,
    #[serde(default)]
    pub diff_boxes: Vec<Rect>,
    #[serde(default)]
    pub affected_refs: Vec<EntityRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FilmstripKeyframe {
    pub frame_index: u32,
    pub timestamp_ms: u64,
    pub reason: String,
    pub changed_pct: f32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FilmstripReport {
    pub frames_analyzed: u32,
    pub duration_ms: u64,
    pub used_gpu_compute: bool,
    #[serde(default)]
    pub intervals: Vec<FilmstripInterval>,
    #[serde(default)]
    pub keyframes: Vec<FilmstripKeyframe>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strip_path: Option<String>,
}

/// One recorded step inside an agent-readable post-mortem `TraceBundle`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceStep {
    pub index: usize,
    pub command: String,
    pub scene: String,
    pub tick: u64,
    pub passed: bool,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff: Option<WorldDiff>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filmstrip: Option<FilmstripReport>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<String>,
}

/// Persisted session trace bundle (`farsite-game trace stop <out.json>`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TraceBundle {
    pub session: String,
    pub engine: String,
    pub steps: Vec<TraceStep>,
}

/// Compact `<400`-token post-mortem digest emitted by `trace stop` / `trace inspect`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TraceDigest {
    pub session: String,
    pub engine: String,
    pub total_steps: usize,
    pub failed_steps: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_path: Option<String>,
    #[serde(default)]
    pub highlights: Vec<TraceStep>,
}
