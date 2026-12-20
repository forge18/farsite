//! Temporal filmstrip analyzer: runs GPU (`wgpu`) or CPU (`rayon`) 64x64 tile diffs,
//! folds frames into compact `[start_ms..end_ms]` event intervals, correlates dirty boxes
//! with `EntityRef`s, and retains keyframes only on transitions/anomalies.

use crate::cpu::CpuTileDiffEngine;
use crate::gpu::{GpuTileDiffEngine, TileGridSummary};
use farsite_core::Rect;
use farsite_core::image_ops::{PaintError, RenderedFrame, compose_filmstrip};
use farsite_game_proto::{
    EntityRef, FilmstripEventKind, FilmstripInterval, FilmstripKeyframe, FilmstripReport,
};

#[derive(Debug, Clone)]
pub struct FilmstripConfig {
    pub roi: Option<Rect>,
    pub delta_threshold: f32,
    pub flicker_epsilon: f32,
    pub motion_pct_threshold: f32,
    pub flicker_pct_threshold: f32,
    pub prefer_gpu: bool,
    pub max_keyframes: usize,
}

impl Default for FilmstripConfig {
    fn default() -> Self {
        Self {
            roi: None,
            delta_threshold: 0.04,
            flicker_epsilon: 0.015,
            motion_pct_threshold: 0.25,
            flicker_pct_threshold: 0.2,
            prefer_gpu: true,
            max_keyframes: 6,
        }
    }
}

pub struct FilmstripOutput {
    pub report: FilmstripReport,
    pub retained_frames: Vec<(u64, RenderedFrame)>,
}

enum TileBackend {
    Gpu(GpuTileDiffEngine),
    Cpu(CpuTileDiffEngine),
}

impl TileBackend {
    fn new(width: u32, height: u32, prefer_gpu: bool) -> Self {
        if prefer_gpu && let Some(gpu) = GpuTileDiffEngine::try_new(width, height) {
            return Self::Gpu(gpu);
        }
        Self::Cpu(CpuTileDiffEngine::new(width, height))
    }

    fn is_gpu(&self) -> bool {
        matches!(self, Self::Gpu(_))
    }

    fn push(
        &mut self,
        rgba: &[u8],
        roi: Option<Rect>,
        delta_threshold: f32,
        flicker_epsilon: f32,
    ) -> Result<TileGridSummary, String> {
        match self {
            Self::Gpu(g) => g.push_rgba_and_diff(rgba, roi, delta_threshold, flicker_epsilon),
            Self::Cpu(c) => c.push_rgba_and_diff(rgba, roi, delta_threshold, flicker_epsilon),
        }
    }

    fn promote_anchor(&mut self) {
        match self {
            Self::Gpu(g) => g.promote_current_to_anchor(),
            Self::Cpu(c) => c.promote_current_to_anchor(),
        }
    }
}

/// Analyze a timestamped sequence of RGBA frames into folded event intervals and retained keyframes.
pub fn analyze_filmstrip(
    samples: &[(u64, RenderedFrame)],
    config: &FilmstripConfig,
    layout_targets: &[(EntityRef, Rect)],
) -> Result<FilmstripOutput, PaintError> {
    if samples.is_empty() {
        return Err(PaintError::Image(
            "cannot analyze filmstrip with zero frames".into(),
        ));
    }
    let (w, h) = (samples[0].1.width, samples[0].1.height);
    let mut backend = TileBackend::new(w, h, config.prefer_gpu);
    let used_gpu = backend.is_gpu();

    let mut intervals: Vec<FilmstripInterval> = Vec::new();
    let mut keyframes: Vec<FilmstripKeyframe> = Vec::new();
    let mut retained: Vec<(u64, RenderedFrame)> = Vec::new();
    let mut peak_idx: Option<(usize, f32)> = None;
    let mut idle_run = 0u32;

    for (idx, (ts_ms, frame)) in samples.iter().enumerate() {
        let summary = backend
            .push(
                &frame.rgba,
                config.roi,
                config.delta_threshold,
                config.flicker_epsilon,
            )
            .map_err(PaintError::Image)?;

        if idx == 0 {
            keyframes.push(FilmstripKeyframe {
                frame_index: 0,
                timestamp_ms: *ts_ms,
                reason: "before".into(),
                changed_pct: 0.0,
                path: None,
            });
            retained.push((*ts_ms, frame.clone()));
            continue;
        }

        let adj_pct = summary.adjacent_changed_pct();
        let anc_pct = summary.anchor_changed_pct();
        let flk_pct = summary.flicker_pct();

        let kind = if flk_pct >= config.flicker_pct_threshold {
            idle_run = 0;
            FilmstripEventKind::Flicker
        } else if adj_pct >= config.motion_pct_threshold {
            idle_run = 0;
            FilmstripEventKind::Motion
        } else if anc_pct >= config.motion_pct_threshold * 2.0 {
            idle_run += 1;
            if idle_run >= 2 {
                backend.promote_anchor();
            }
            FilmstripEventKind::AnchorDrift
        } else {
            idle_run += 1;
            if idle_run >= 2 {
                if let Some(last) = intervals.last_mut()
                    && last.kind == FilmstripEventKind::Idle
                {
                    last.kind = FilmstripEventKind::Freeze;
                }
                FilmstripEventKind::Freeze
            } else {
                FilmstripEventKind::Idle
            }
        };

        let flicker_only = kind == FilmstripEventKind::Flicker;
        let diff_boxes = if matches!(kind, FilmstripEventKind::Idle | FilmstripEventKind::Freeze) {
            Vec::new()
        } else {
            summary.dirty_boxes(4, flicker_only)
        };
        let affected_refs = intersect_refs(&diff_boxes, layout_targets);

        if peak_idx.is_none_or(|(_, best)| adj_pct > best) && adj_pct >= config.motion_pct_threshold
        {
            peak_idx = Some((idx, adj_pct));
        }

        let mut new_event_started = false;
        if let Some(last) = intervals.last_mut()
            && last.kind == kind
        {
            last.end_ms = *ts_ms;
            last.end_frame = idx as u32;
            last.peak_changed_pct = last.peak_changed_pct.max(adj_pct.max(flk_pct));
            for b in diff_boxes {
                if !last.diff_boxes.contains(&b) {
                    last.diff_boxes.push(b);
                }
            }
            for r in affected_refs {
                if !last.affected_refs.contains(&r) {
                    last.affected_refs.push(r);
                }
            }
        } else {
            new_event_started = true;
            intervals.push(FilmstripInterval {
                kind,
                start_ms: *ts_ms,
                end_ms: *ts_ms,
                start_frame: idx as u32,
                end_frame: idx as u32,
                peak_changed_pct: adj_pct.max(flk_pct),
                diff_boxes,
                affected_refs,
            });
        }

        if new_event_started
            && matches!(kind, FilmstripEventKind::Flicker | FilmstripEventKind::Motion)
            && retained.len() + 1 < config.max_keyframes
        {
            let reason = if kind == FilmstripEventKind::Flicker {
                "flicker"
            } else {
                "onset"
            };
            keyframes.push(FilmstripKeyframe {
                frame_index: idx as u32,
                timestamp_ms: *ts_ms,
                reason: reason.into(),
                changed_pct: adj_pct.max(flk_pct),
                path: None,
            });
            retained.push((*ts_ms, frame.clone()));
        }
    }

    if let Some((p_idx, p_pct)) = peak_idx
        && retained.len() + 1 < config.max_keyframes
        && !keyframes.iter().any(|k| k.frame_index == p_idx as u32)
    {
        let (ts, frame) = &samples[p_idx];
        keyframes.push(FilmstripKeyframe {
            frame_index: p_idx as u32,
            timestamp_ms: *ts,
            reason: "peak".into(),
            changed_pct: p_pct,
            path: None,
        });
        retained.push((*ts, frame.clone()));
    }

    if samples.len() > 1 {
        let last_idx = samples.len() - 1;
        if !keyframes.iter().any(|k| k.frame_index == last_idx as u32) {
            let (ts, frame) = &samples[last_idx];
            keyframes.push(FilmstripKeyframe {
                frame_index: last_idx as u32,
                timestamp_ms: *ts,
                reason: "after".into(),
                changed_pct: 0.0,
                path: None,
            });
            retained.push((*ts, frame.clone()));
        }
    }

    keyframes.sort_by_key(|k| k.frame_index);
    retained.sort_by_key(|(ts, _)| *ts);

    let duration_ms = samples
        .last()
        .map(|(end, _)| end.saturating_sub(samples[0].0))
        .unwrap_or(0);

    Ok(FilmstripOutput {
        report: FilmstripReport {
            frames_analyzed: samples.len() as u32,
            duration_ms,
            used_gpu_compute: used_gpu,
            intervals,
            keyframes,
            strip_path: None,
        },
        retained_frames: retained,
    })
}

/// Stitch retained keyframes into a compact filmstrip contact sheet.
pub fn render_keyframe_strip(
    retained: &[(u64, RenderedFrame)],
    tile_width: u32,
) -> Result<RenderedFrame, PaintError> {
    compose_filmstrip(retained, tile_width)
}

fn intersect_refs(boxes: &[Rect], targets: &[(EntityRef, Rect)]) -> Vec<EntityRef> {
    let mut out = Vec::new();
    for (r, tr) in targets {
        if boxes.iter().any(|b| rects_overlap(*b, *tr)) && !out.contains(r) {
            out.push(*r);
        }
    }
    out
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}
