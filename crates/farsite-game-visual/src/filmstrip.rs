//! Temporal filmstrip analyzer: runs GPU (`wgpu`) or CPU (`rayon`) 64x64 tile diffs,
//! folds frames into compact `[start_ms..end_ms]` event intervals, correlates dirty boxes
//! with `EntityRef`s, and downloads/retains keyframes ONLY on transitions/anomalies.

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

    fn push_strided(
        &mut self,
        rgba: &[u8],
        bytes_per_row: u32,
        roi: Option<Rect>,
        delta_threshold: f32,
        flicker_epsilon: f32,
    ) -> Result<TileGridSummary, String> {
        match self {
            Self::Gpu(g) => {
                g.push_strided_rgba_and_diff(rgba, bytes_per_row, roi, delta_threshold, flicker_epsilon)
            }
            Self::Cpu(c) => {
                c.push_strided_rgba_and_diff(rgba, bytes_per_row, roi, delta_threshold, flicker_epsilon)
            }
        }
    }

    fn readback_current(&self) -> Result<RenderedFrame, String> {
        match self {
            Self::Gpu(g) => g.readback_current_rgba(),
            Self::Cpu(c) => c.readback_current_rgba(),
        }
    }

    fn promote_anchor(&mut self) {
        match self {
            Self::Gpu(g) => g.promote_current_to_anchor(),
            Self::Cpu(c) => c.promote_current_to_anchor(),
        }
    }
}

/// Streaming GPU/CPU filmstrip analyzer that keeps steady-state frames inside the 4-slot GPU
/// texture ring and invokes `readback_current_rgba` (`map_async`) ONLY on triggered keyframes.
pub struct FilmstripSession {
    backend: TileBackend,
    width: u32,
    height: u32,
    config: FilmstripConfig,
    layout_targets: Vec<(EntityRef, Rect)>,
    used_gpu: bool,
    frame_count: usize,
    first_ts_ms: Option<u64>,
    last_ts_ms: u64,
    intervals: Vec<FilmstripInterval>,
    keyframes: Vec<FilmstripKeyframe>,
    retained: Vec<(u32, u64, RenderedFrame)>,
    peak: Option<(usize, u64, f32, RenderedFrame)>,
    idle_run: u32,
}

impl FilmstripSession {
    pub fn new(
        width: u32,
        height: u32,
        config: FilmstripConfig,
        layout_targets: Vec<(EntityRef, Rect)>,
    ) -> Self {
        let backend = TileBackend::new(width, height, config.prefer_gpu);
        let used_gpu = backend.is_gpu();
        Self {
            backend,
            width,
            height,
            config,
            layout_targets,
            used_gpu,
            frame_count: 0,
            first_ts_ms: None,
            last_ts_ms: 0,
            intervals: Vec::new(),
            keyframes: Vec::new(),
            retained: Vec::new(),
            peak: None,
            idle_run: 0,
        }
    }

    pub fn push_rgba(&mut self, ts_ms: u64, width: u32, rgba: &[u8]) -> Result<(), PaintError> {
        let expected_len = (self.width as usize)
            .checked_mul(self.height as usize)
            .and_then(|px| px.checked_mul(4))
            .ok_or_else(|| PaintError::Image("filmstrip dimension overflow".into()))?;
        if width != self.width || rgba.len() != expected_len {
            return Err(PaintError::Image(format!(
                "filmstrip frame dimension mismatch: expected {}x{} ({expected_len}B), got width={width} ({}B)",
                self.width,
                self.height,
                rgba.len()
            )));
        }
        self.push_strided_rgba(ts_ms, rgba, width * 4)
    }

    /// Submit one strided RGBA8 frame (e.g., locked `IOSurface` or `dma-buf` pointer) into the
    /// GPU/CPU ring. Steady-state frames incur only ~2-3 KB tile-table readback.
    pub fn push_strided_rgba(
        &mut self,
        ts_ms: u64,
        rgba: &[u8],
        bytes_per_row: u32,
    ) -> Result<(), PaintError> {
        let idx = self.frame_count;
        let summary = self
            .backend
            .push_strided(
                rgba,
                bytes_per_row,
                self.config.roi,
                self.config.delta_threshold,
                self.config.flicker_epsilon,
            )
            .map_err(PaintError::Image)?;
        self.frame_count += 1;
        if self.first_ts_ms.is_none() {
            self.first_ts_ms = Some(ts_ms);
        }
        self.last_ts_ms = ts_ms;

        if idx == 0 {
            if self.config.max_keyframes > 0 {
                let kf = self.backend.readback_current().map_err(PaintError::Image)?;
                self.keyframes.push(FilmstripKeyframe {
                    frame_index: 0,
                    timestamp_ms: ts_ms,
                    reason: "before".into(),
                    changed_pct: 0.0,
                    path: None,
                });
                self.retained.push((0, ts_ms, kf));
            }
            return Ok(());
        }

        let adj_pct = summary.adjacent_changed_pct();
        let anc_pct = summary.anchor_changed_pct();
        let flk_pct = summary.flicker_pct();

        let kind = if flk_pct >= self.config.flicker_pct_threshold {
            self.idle_run = 0;
            FilmstripEventKind::Flicker
        } else if adj_pct >= self.config.motion_pct_threshold {
            self.idle_run = 0;
            FilmstripEventKind::Motion
        } else if anc_pct >= self.config.motion_pct_threshold * 2.0 {
            self.idle_run += 1;
            if self.idle_run >= 2 {
                self.backend.promote_anchor();
            }
            FilmstripEventKind::AnchorDrift
        } else {
            self.idle_run += 1;
            if self.idle_run >= 2 {
                if let Some(last) = self.intervals.last_mut()
                    && last.kind == FilmstripEventKind::Idle
                {
                    last.kind = FilmstripEventKind::Freeze;
                }
                FilmstripEventKind::Freeze
            } else {
                FilmstripEventKind::Idle
            }
        };

        let diff_boxes = match kind {
            FilmstripEventKind::Idle | FilmstripEventKind::Freeze => Vec::new(),
            FilmstripEventKind::Flicker => {
                summary.dirty_boxes_for(4, crate::gpu::DirtyMetric::FlickerOnly)
            }
            FilmstripEventKind::AnchorDrift => {
                summary.dirty_boxes_for(4, crate::gpu::DirtyMetric::Anchor)
            }
            FilmstripEventKind::Motion => {
                summary.dirty_boxes_for(4, crate::gpu::DirtyMetric::AdjacentOrFlicker)
            }
        };
        let affected_refs = intersect_refs(&diff_boxes, &self.layout_targets);

        let mut new_event_started = false;
        if let Some(last) = self.intervals.last_mut()
            && last.kind == kind
        {
            last.end_ms = ts_ms;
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
            self.intervals.push(FilmstripInterval {
                kind,
                start_ms: ts_ms,
                end_ms: ts_ms,
                start_frame: idx as u32,
                end_frame: idx as u32,
                peak_changed_pct: adj_pct.max(flk_pct),
                diff_boxes,
                affected_refs,
            });
        }

        // Reserve up to 2 trailing slots for "peak" and "after" when max_keyframes >= 3.
        let reserved_tail = self.config.max_keyframes.saturating_sub(1).min(2);
        let is_new_peak = self.config.max_keyframes >= 3
            && self
                .peak
                .as_ref()
                .is_none_or(|(_, _, best, _)| adj_pct > *best)
            && adj_pct >= self.config.motion_pct_threshold;
        let retain_transition = new_event_started
            && matches!(kind, FilmstripEventKind::Flicker | FilmstripEventKind::Motion)
            && self.retained.len() + reserved_tail < self.config.max_keyframes;

        if retain_transition || is_new_peak {
            let kf = self.backend.readback_current().map_err(PaintError::Image)?;
            if retain_transition {
                let reason = if kind == FilmstripEventKind::Flicker {
                    "flicker"
                } else {
                    "onset"
                };
                self.keyframes.push(FilmstripKeyframe {
                    frame_index: idx as u32,
                    timestamp_ms: ts_ms,
                    reason: reason.into(),
                    changed_pct: adj_pct.max(flk_pct),
                    path: None,
                });
                self.retained.push((idx as u32, ts_ms, kf.clone()));
            }
            if is_new_peak {
                self.peak = Some((idx, ts_ms, adj_pct, kf));
            }
        }
        Ok(())
    }

    /// Finalize the stream, downloading the final `"after"` keyframe if not already retained.
    pub fn finish(mut self) -> Result<FilmstripOutput, PaintError> {
        if self.frame_count == 0 {
            return Err(PaintError::Image(
                "cannot finish filmstrip with zero frames".into(),
            ));
        }
        let need_after = self.frame_count > 1
            && !self
                .keyframes
                .iter()
                .any(|k| k.frame_index == (self.frame_count - 1) as u32);
        let after_reserve = usize::from(need_after);

        if let Some((p_idx, p_ts, p_pct, p_frame)) = self.peak.take()
            && self.retained.len() + after_reserve < self.config.max_keyframes
            && !self.keyframes.iter().any(|k| k.frame_index == p_idx as u32)
        {
            self.keyframes.push(FilmstripKeyframe {
                frame_index: p_idx as u32,
                timestamp_ms: p_ts,
                reason: "peak".into(),
                changed_pct: p_pct,
                path: None,
            });
            self.retained.push((p_idx as u32, p_ts, p_frame));
        }

        if need_after && self.retained.len() < self.config.max_keyframes {
            let last_idx = (self.frame_count - 1) as u32;
            let kf = self.backend.readback_current().map_err(PaintError::Image)?;
            self.keyframes.push(FilmstripKeyframe {
                frame_index: last_idx,
                timestamp_ms: self.last_ts_ms,
                reason: "after".into(),
                changed_pct: 0.0,
                path: None,
            });
            self.retained.push((last_idx, self.last_ts_ms, kf));
        }

        self.keyframes.sort_by_key(|k| k.frame_index);
        self.retained.sort_by_key(|(idx, _, _)| *idx);
        let retained_frames: Vec<(u64, RenderedFrame)> = self
            .retained
            .into_iter()
            .map(|(_, ts, frame)| (ts, frame))
            .collect();

        let duration_ms = self
            .first_ts_ms
            .map(|start| self.last_ts_ms.saturating_sub(start))
            .unwrap_or(0);

        Ok(FilmstripOutput {
            report: FilmstripReport {
                frames_analyzed: self.frame_count as u32,
                duration_ms,
                used_gpu_compute: self.used_gpu,
                intervals: self.intervals,
                keyframes: self.keyframes,
                strip_path: None,
            },
            retained_frames,
        })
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
    let mut session = FilmstripSession::new(w, h, config.clone(), layout_targets.to_vec());
    for (ts_ms, frame) in samples {
        session.push_rgba(*ts_ms, frame.width, &frame.rgba)?;
    }
    session.finish()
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
