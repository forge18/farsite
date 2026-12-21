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
    /// Completed frame count reported by the engine, distinct from reference ticks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub engine_frame: Option<u32>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_time_p50_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_time_p95_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_time_p99_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hitch_count: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AudioSourceState {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<String>,
    #[serde(default)]
    pub playing: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bus: Option<String>,
}

/// Real-time audio state & signal metering captured from the engine or OS per-process loopback.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioSnapshot {
    #[serde(default)]
    pub active_sources: Vec<AudioSourceState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rms_db: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peak_db: Option<f32>,
    #[serde(default)]
    pub silent: bool,
    #[serde(default)]
    pub clipping: bool,
    #[serde(default)]
    pub muted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

impl AudioSnapshot {
    /// Compute RMS dBFS, peak dBFS, silence (`< -60 dBFS`), and clipping (`>= 0.999`) from PCM f32 samples.
    pub fn from_pcm_f32(samples: &[f32], source: impl Into<String>) -> Self {
        if samples.is_empty() {
            return Self {
                silent: true,
                source: Some(source.into()),
                ..Self::default()
            };
        }
        let mut sum_sq = 0.0f64;
        let mut peak = 0.0f32;
        for &s in samples {
            let a = s.abs();
            if a > peak {
                peak = a;
            }
            sum_sq += f64::from(s) * f64::from(s);
        }
        let rms = (sum_sq / samples.len() as f64).sqrt() as f32;
        let to_db = |v: f32| -> f32 { if v <= 1e-6 { -120.0 } else { 20.0 * v.log10() } };
        let rms_db = to_db(rms);
        let peak_db = to_db(peak);
        Self {
            active_sources: Vec::new(),
            rms_db: Some(rms_db),
            peak_db: Some(peak_db),
            silent: rms_db < -60.0,
            clipping: peak >= 0.999,
            muted: false,
            latency_ms: None,
            source: Some(source.into()),
        }
    }

    /// Returns `true` when either an active playing source is reported or signal RMS is non-silent.
    pub fn is_audible(&self) -> bool {
        if self.rms_db.is_some() {
            !self.silent
        } else {
            self.active_sources.iter().any(|s| s.playing)
        }
    }
}

/// Encode interleaved f32 PCM samples (`-1.0..=1.0`) as a standard 16-bit PCM WAV file.
pub fn encode_wav_pcm16(samples: &[f32], sample_rate: u32, channels: u16) -> Vec<u8> {
    let ch = channels.max(1);
    let sr = sample_rate.max(8_000);
    let data_bytes = (samples.len() * 2) as u32;
    let riff_size = 36u32.saturating_add(data_bytes);
    let byte_rate = sr.saturating_mul(u32::from(ch)).saturating_mul(2);
    let block_align = ch.saturating_mul(2);

    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format = 1
    out.extend_from_slice(&ch.to_le_bytes());
    out.extend_from_slice(&sr.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in samples {
        let clamped = s.clamp(-1.0, 1.0);
        let q = (clamped * 32767.0).round() as i16;
        out.extend_from_slice(&q.to_le_bytes());
    }
    out
}

/// Decode a standard PCM WAV (16-bit signed or 32-bit float) into interleaved f32 samples.
pub fn decode_wav_to_f32(wav: &[u8]) -> Option<(u32, u16, Vec<f32>)> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut fmt_code = 0u16;
    let mut channels = 1u16;
    let mut sample_rate = 48_000u32;
    let mut bits_per_sample = 16u16;
    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let size = u32::from_le_bytes(wav[pos + 4..pos + 8].try_into().ok()?) as usize;
        pos += 8;
        let end = pos.saturating_add(size).min(wav.len());
        if id == b"fmt " && end - pos >= 16 {
            fmt_code = u16::from_le_bytes(wav[pos..pos + 2].try_into().ok()?);
            channels = u16::from_le_bytes(wav[pos + 2..pos + 4].try_into().ok()?);
            sample_rate = u32::from_le_bytes(wav[pos + 4..pos + 8].try_into().ok()?);
            bits_per_sample = u16::from_le_bytes(wav[pos + 14..pos + 16].try_into().ok()?);
        } else if id == b"data" {
            let slice = &wav[pos..end];
            let samples = match (fmt_code, bits_per_sample) {
                (1, 16) => slice
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| f32::from(i16::from_le_bytes(*c)) / 32768.0)
                    .collect(),
                (3, 32) => slice
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .map(|c| f32::from_le_bytes(*c))
                    .collect(),
                _ => return None,
            };
            return Some((sample_rate, channels.max(1), samples));
        }
        pos = end + (size & 1);
    }
    None
}

/// Measure peak spectral energy (dBFS) within `[min_hz, max_hz]` from a PCM16/F32 WAV clip
/// using Goertzel probes across the requested band on a Hann-windowed mono downmix.
pub fn band_energy_db_from_wav(wav: &[u8], min_hz: f32, max_hz: f32) -> Option<f32> {
    let (sample_rate, channels, samples) = decode_wav_to_f32(wav)?;
    if sample_rate == 0 || channels == 0 || samples.is_empty() {
        return None;
    }
    let ch = channels as usize;
    let nyquist = sample_rate as f32 * 0.5;
    let lo = min_hz.clamp(1.0, nyquist);
    let hi = max_hz.clamp(lo, nyquist);
    let mut mono: Vec<f32> = samples
        .chunks(ch)
        .take(16_384)
        .map(|frame| frame.iter().copied().sum::<f32>() / frame.len() as f32)
        .collect();
    let n = mono.len();
    if n < 16 {
        return Some(-120.0);
    }
    let denom = (n - 1) as f32;
    for (i, s) in mono.iter_mut().enumerate() {
        let w = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / denom).cos());
        *s *= w;
    }
    let bin_hz = sample_rate as f32 / n as f32;
    let steps = (((hi - lo) / bin_hz.max(1.0)).ceil() as usize).clamp(1, 32);
    let mut best_amp = 0.0f64;
    for i in 0..=steps {
        let frac = if steps == 0 {
            0.0
        } else {
            i as f32 / steps as f32
        };
        let freq = lo + (hi - lo) * frac;
        let omega = 2.0 * std::f64::consts::PI * f64::from(freq) / f64::from(sample_rate);
        let coeff = 2.0 * omega.cos();
        let (mut q1, mut q2) = (0.0f64, 0.0f64);
        for &x in &mono {
            let q0 = coeff * q1 - q2 + f64::from(x);
            q2 = q1;
            q1 = q0;
        }
        let mag = (q1 * q1 + q2 * q2 - coeff * q1 * q2).max(0.0).sqrt();
        let amp = (4.0 * mag) / n as f64;
        if amp > best_amp {
            best_amp = amp;
        }
    }
    let db = if best_amp > 1e-6 {
        (20.0 * best_amp.log10()).clamp(-120.0, 0.0) as f32
    } else {
        -120.0
    };
    Some(db)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TelemetrySlice {
    #[serde(default)]
    pub logs: Vec<LogEntry>,
    #[serde(default)]
    pub perf: PerfMetrics,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioSnapshot>,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_snapshot_meters_silence_tone_and_clipping() {
        let silent = AudioSnapshot::from_pcm_f32(&[0.0; 256], "test");
        assert!(silent.silent);
        assert!(!silent.clipping);
        assert!(!silent.is_audible());
        assert_eq!(silent.rms_db, Some(-120.0));

        let sine: Vec<f32> = (0..480)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let tone = AudioSnapshot::from_pcm_f32(&sine, "sine");
        assert!(!tone.silent);
        assert!(!tone.clipping);
        assert!(tone.is_audible());
        assert!(tone.rms_db.unwrap() > -12.0 && tone.rms_db.unwrap() < -7.0);
        assert!(tone.peak_db.unwrap() > -7.0 && tone.peak_db.unwrap() < -5.5);

        let clipped = AudioSnapshot::from_pcm_f32(&[0.2, 1.0, -0.5, 0.0], "clip");
        assert!(clipped.clipping);
        assert!(clipped.is_audible());
    }

    #[test]
    fn wav_pcm16_roundtrip_preserves_rate_channels_and_signal() {
        let src: Vec<f32> = (0..200).map(|i| 0.4 * (i as f32 * 0.1).sin()).collect();
        let wav = encode_wav_pcm16(&src, 44_100, 2);
        let (sr, ch, decoded) = decode_wav_to_f32(&wav).expect("decode wav");
        assert_eq!(sr, 44_100);
        assert_eq!(ch, 2);
        assert_eq!(decoded.len(), src.len());
        for (a, b) in src.iter().zip(decoded.iter()) {
            assert!((a - b).abs() < 1e-3, "sample drift {a} vs {b}");
        }
    }

    #[test]
    fn band_energy_db_distinguishes_in_band_and_out_of_band_tones() {
        let sr = 16_000u32;
        let sine: Vec<f32> = (0..4096)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let wav = encode_wav_pcm16(&sine, sr, 1);
        let in_band = band_energy_db_from_wav(&wav, 400.0, 500.0).expect("in-band energy");
        let out_band = band_energy_db_from_wav(&wav, 2000.0, 2600.0).expect("out-of-band energy");
        assert!(in_band > -12.0, "expected strong 440Hz energy, got {in_band}");
        assert!(out_band < -35.0, "expected quiet 2kHz band, got {out_band}");
    }
}
