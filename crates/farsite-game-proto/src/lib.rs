//! Shared wire schemas, fail-closed `@s<scene>:t<tick>:e<id>` entity refs,
//! `WorldSnapshot` IR, filmstrip/state diffs, and IPC/plugin envelopes for `farsite-game`.

pub mod diff;
pub mod ops;
pub mod query;
pub mod snapshot;

pub use diff::{
    DiagnosticCode, EntityMoveDelta, FilmstripEventKind, FilmstripInterval, FilmstripKeyframe,
    FilmstripReport, GameDiagnostic, PropertyDelta, TraceBundle, TraceDigest, TraceStep, UiChange,
    WorldDiff,
};
pub use farsite_core::{Rect, ShotFormat};
pub use ops::{
    AudioOp, BufferKind, CapabilitySet, CapabilitySource, ClockOp, DebugDrawMode, FilmstripOptions,
    FindGameQuery, FrameworkSpec, GameEngineKind, GameFrameworkKind, GameIpcCommand,
    GameIpcRequest, GameIpcResponse, GameLanguageKind, GameRequestOptions, GameTargetKind,
    GameUiKind, InputEvent, LaunchConfig, PluginFramePayload, PluginRpcError, PluginRpcRequest,
    PluginRpcResponse, TargetInfo, UiActionOp, ZoomScope,
};
pub use query::{
    AudioAssertKind, CompareOp, EntityCluster, FindGameHit, GameAssertOp, GameAssertReport,
    GameProbeOp, UiAuditIssue, UiAuditReport, UiSummaryItem, WaitCondition, WaitGameSpec,
    WorldMap, WorldZoomView,
};
pub use snapshot::{
    AudioSnapshot, AudioSourceState, CameraState, ClockState, LogEntry, LogLevel, PerfMetrics,
    Quat, TelemetrySlice, Transform3D, UiNode, UiState, Vec3, WorldEntity, WorldHealthIssue,
    WorldHealthReport, WorldSnapshot, band_energy_db_from_wav, decode_wav_to_f32, encode_wav_pcm16,
};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

pub const GAME_IPC_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum GameProtoError {
    #[error("invalid entity ref '{0}': expected '@s<scene>:t<tick>:e<id>'")]
    InvalidEntityRef(String),
}

/// Fail-closed temporal entity or UI reference (`@s<scene>:t<tick>:e<id>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct EntityRef {
    pub scene_epoch: u64,
    pub tick: u64,
    pub entity_id: u64,
}

impl EntityRef {
    pub const fn new(scene_epoch: u64, tick: u64, entity_id: u64) -> Self {
        Self {
            scene_epoch,
            tick,
            entity_id,
        }
    }

    /// Returns `true` only when the scene epoch and tick match the live snapshot.
    pub const fn matches_snapshot(&self, snapshot: &WorldSnapshot) -> bool {
        self.scene_epoch == snapshot.scene_epoch && self.tick == snapshot.clock.tick
    }
}

impl fmt::Display for EntityRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "@s{}:t{}:e{}",
            self.scene_epoch, self.tick, self.entity_id
        )
    }
}

impl FromStr for EntityRef {
    type Err = GameProtoError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || GameProtoError::InvalidEntityRef(s.to_string());
        let rest = s.strip_prefix("@s").ok_or_else(invalid)?;
        let (scene_str, rest) = rest.split_once(":t").ok_or_else(invalid)?;
        let (tick_str, id_str) = rest.split_once(":e").ok_or_else(invalid)?;
        Ok(Self {
            scene_epoch: scene_str.parse().map_err(|_| invalid())?,
            tick: tick_str.parse().map_err(|_| invalid())?,
            entity_id: id_str.parse().map_err(|_| invalid())?,
        })
    }
}

impl Serialize for EntityRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for EntityRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entity_ref_roundtrips_and_fails_closed_on_stale_tick_or_scene() {
        let r: EntityRef = "@s3:t120:e42".parse().unwrap();
        assert_eq!(r, EntityRef::new(3, 120, 42));
        assert_eq!(r.to_string(), "@s3:t120:e42");
        assert!("@g1:e2".parse::<EntityRef>().is_err());

        let mut snap = WorldSnapshot::empty("Level1", 3, 120);
        assert!(r.matches_snapshot(&snap));
        snap.clock.tick = 121;
        assert!(!r.matches_snapshot(&snap));
        snap.clock.tick = 120;
        snap.scene_epoch = 4;
        assert!(!r.matches_snapshot(&snap));
    }
}
