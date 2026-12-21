//! Semantic `map`, `zoom`, `find`, `audit`, `wait`, and `assert` wire types for `farsite-game`.

use crate::{EntityRef, Rect, UiNode, WorldEntity, WorldHealthReport};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntityCluster {
    pub kind: String,
    pub count: usize,
    pub in_frustum: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nearest_distance: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sample_ref: Option<EntityRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiSummaryItem {
    pub r#ref: EntityRef,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    pub interactive: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldMap {
    pub scene: String,
    pub scene_epoch: u64,
    pub tick: u64,
    pub paused: bool,
    pub viewport: (u32, u32),
    pub ui_count: usize,
    pub entity_count: usize,
    #[serde(default)]
    pub ui: Vec<UiSummaryItem>,
    #[serde(default)]
    pub clusters: Vec<EntityCluster>,
    pub health: WorldHealthReport,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldZoomView {
    pub scene: String,
    pub tick: u64,
    pub scope: String,
    #[serde(default)]
    pub ui: Vec<(EntityRef, UiNode)>,
    #[serde(default)]
    pub entities: Vec<(EntityRef, WorldEntity)>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindGameHit {
    pub r#ref: EntityRef,
    pub domain: String,
    pub kind: String,
    pub label: String,
    pub score: i32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAuditIssue {
    pub code: String,
    pub message: String,
    pub target: EntityRef,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<EntityRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct UiAuditReport {
    pub passed: bool,
    pub checked_nodes: usize,
    #[serde(default)]
    pub issues: Vec<UiAuditIssue>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Contains,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WaitCondition {
    Scene { name: String },
    UiText { text: String },
    EntityExists { name: String },
    Prop { target: EntityRef, key: String, op: CompareOp, value: Value },
    ErrorLog,
    Ticks { count: u64 },
    AudioPlaying,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WaitGameSpec {
    pub conditions: Vec<WaitCondition>,
    #[serde(default)]
    pub any: bool,
    #[serde(default = "default_wait_timeout")]
    pub timeout_ms: u64,
}

fn default_wait_timeout() -> u64 {
    5000
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "check", rename_all = "snake_case")]
pub enum AudioAssertKind {
    Playing,
    Silent,
    NoClipping,
    Source {
        name: String,
    },
    Band {
        min_hz: f32,
        max_hz: f32,
        #[serde(default = "default_band_min_db")]
        min_db: f32,
        #[serde(default = "default_band_duration_ms")]
        duration_ms: u64,
    },
}

fn default_band_min_db() -> f32 {
    -45.0
}

fn default_band_duration_ms() -> u64 {
    400
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GameAssertOp {
    Prop {
        target: EntityRef,
        key: String,
        op: CompareOp,
        value: Value,
    },
    Exists {
        query: String,
        #[serde(default)]
        ui_only: bool,
    },
    UiAuditClean,
    WiringHealthy,
    FpsMin {
        min_fps: f32,
    },
    VramMax {
        max_mb: f32,
    },
    DiffShot {
        baseline: String,
        #[serde(default)]
        crisp_ui: bool,
        #[serde(default = "default_assert_diff_threshold")]
        threshold: f64,
        #[serde(default)]
        masks: Vec<Rect>,
    },
    Audio {
        check: AudioAssertKind,
    },
    FrameTimeP95 {
        max_ms: f32,
    },
    HitchRate {
        max_pct: f32,
        #[serde(default = "default_hitch_threshold_ms")]
        threshold_ms: f32,
    },
    Pixel {
        x: u32,
        y: u32,
        hex: String,
        #[serde(default = "default_pixel_tolerance")]
        tolerance: u8,
    },
    MemGrowth {
        max_mb: f32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_mb_per_min: Option<f32>,
    },
}

fn default_pixel_tolerance() -> u8 {
    8
}

fn default_hitch_threshold_ms() -> f32 {
    33.3
}

fn default_assert_diff_threshold() -> f64 {
    0.02
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GameAssertReport {
    pub passed: bool,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum GameProbeOp {
    Point { x: f32, y: f32 },
    Pixel { x: u32, y: u32 },
    Refs { refs: Vec<EntityRef>, padding: u32, out: Option<String>, base64: bool },
}
