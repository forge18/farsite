//! Engine-agnostic `WorldSnapshot` IR: dual-tree UI + 2D/3D world entities,
//! camera state, simulation clock, telemetry, and health diagnostics.

use crate::EntityRef;
use farsite_core::Rect;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    pub fn distance_to(self, other: Self) -> f32 {
        let dx = self.x - other.x;
        let dy = self.y - other.y;
        let dz = self.z - other.z;
        (dx * dx + dy * dy + dz * dz).sqrt()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Quat {
    pub x: f32,
    pub y: f32,
    pub z: f32,
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            z: 0.0,
            w: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Transform3D {
    pub position: Vec3,
    #[serde(default)]
    pub rotation: Quat,
    #[serde(default = "default_scale")]
    pub scale: Vec3,
}

fn default_scale() -> Vec3 {
    Vec3 {
        x: 1.0,
        y: 1.0,
        z: 1.0,
    }
}

impl Default for Transform3D {
    fn default() -> Self {
        Self {
            position: Vec3::ZERO,
            rotation: Quat::default(),
            scale: default_scale(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CameraState {
    pub name: String,
    pub transform: Transform3D,
    #[serde(default = "default_fov")]
    pub fov_deg: f32,
    #[serde(default)]
    pub orthographic: bool,
    pub viewport: (u32, u32),
}

fn default_fov() -> f32 {
    60.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClockState {
    pub tick: u64,
    pub sim_time_secs: f64,
    pub paused: bool,
    pub time_scale: f32,
}

impl Default for ClockState {
    fn default() -> Self {
        Self {
            tick: 0,
            sim_time_secs: 0.0,
            paused: false,
            time_scale: 1.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiState {
    Visible,
    Enabled,
    Focused,
    Checked,
    Expanded,
    Selected,
    Editable,
    Offscreen,
}

/// Semantic UI/HUD widget (from Accessibility, engine UI tree, or custom SDK).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiNode {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<u64>,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    #[serde(default)]
    pub states: Vec<UiState>,
    #[serde(default)]
    pub actions: Vec<String>,
}

/// Normalized 2D/3D scene entity (Godot Node, Unreal Actor, Unity GameObject, Bevy/SDL3 entity).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldEntity {
    pub id: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<u64>,
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub path: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub active: bool,
    #[serde(default)]
    pub transform: Transform3D,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screen_rect: Option<Rect>,
    #[serde(default)]
    pub in_frustum: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_to_camera: Option<f32>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub properties: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub level: LogLevel,
    pub source: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PerfMetrics {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fps: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_time_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_time_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gpu_time_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_mb: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vram_mb: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draw_calls: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySlice {
    #[serde(default)]
    pub logs: Vec<LogEntry>,
    #[serde(default)]
    pub perf: PerfMetrics,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldHealthIssue {
    pub code: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<EntityRef>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct WorldHealthReport {
    pub healthy: bool,
    #[serde(default)]
    pub issues: Vec<WorldHealthIssue>,
}

/// Unified dual-tree runtime snapshot emitted across all game engine adapters.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorldSnapshot {
    pub scene: String,
    pub scene_epoch: u64,
    pub viewport: (u32, u32),
    pub clock: ClockState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub camera: Option<CameraState>,
    #[serde(default)]
    pub ui: Vec<UiNode>,
    #[serde(default)]
    pub entities: Vec<WorldEntity>,
    #[serde(default)]
    pub telemetry: TelemetrySlice,
}

impl WorldSnapshot {
    pub fn empty(scene: impl Into<String>, scene_epoch: u64, tick: u64) -> Self {
        Self {
            scene: scene.into(),
            scene_epoch,
            viewport: (1280, 720),
            clock: ClockState {
                tick,
                ..ClockState::default()
            },
            camera: None,
            ui: Vec::new(),
            entities: Vec::new(),
            telemetry: TelemetrySlice::default(),
        }
    }

    pub const fn entity_ref(&self, entity_id: u64) -> EntityRef {
        EntityRef::new(self.scene_epoch, self.clock.tick, entity_id)
    }
}
