//! CPU fast-path 64x64 `rayon` tile diffing, SIMD downscaling (`fast_image_resize`),
//! and baseline visual regression (`image-compare` for AA 3D, `rendiff` for crisp 2D/UI).

use crate::gpu::{TILE_SIZE, TileGridSummary, TileStat, clamp_roi};
use farsite_core::Rect;
use farsite_core::image_ops::{PaintError, RenderedFrame};
use fast_image_resize as fr;
use image::{ImageBuffer, Rgba, RgbaImage};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisualDiffMode {
    /// Multi-scale SSIM / RMS hybrid (`image-compare`) tolerating AA, soft shadows, and 3D jitter.
    #[default]
    Perceptual3d,
    /// Spatial 1px + color rounding tolerance (`rendiff`) tuned for crisp 2D/UI renders.
    Crisp2dUi,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BaselineDiffReport {
    pub matched: bool,
    pub mode: VisualDiffMode,
    /// Normalized dissimilarity in `0.0..=1.0` (0.0 = identical).
    pub dissimilarity: f64,
    pub changed_pct: f32,
    pub diff_boxes: Vec<Rect>,
}

/// Fast SIMD downscale using `fast_image_resize` (AVX2/NEON).
pub fn downscale_rgba(
    frame: &RenderedFrame,
    dst_width: u32,
    dst_height: u32,
) -> Result<RenderedFrame, PaintError> {
    if frame.width == 0 || frame.height == 0 || dst_width == 0 || dst_height == 0 {
        return Err(PaintError::InvalidDimensions {
            width: dst_width,
            height: dst_height,
        });
    }
    let src = fr::images::ImageRef::new(
        frame.width,
        frame.height,
        &frame.rgba,
        fr::PixelType::U8x4,
    )
    .map_err(|e| PaintError::Image(e.to_string()))?;
    let mut dst = fr::images::Image::new(dst_width, dst_height, fr::PixelType::U8x4);
    let mut resizer = fr::Resizer::new();
    let opts = fr::ResizeOptions::new()
        .resize_alg(fr::ResizeAlg::Convolution(fr::FilterType::Bilinear));
    resizer
        .resize(&src, &mut dst, Some(&opts))
        .map_err(|e| PaintError::Image(e.to_string()))?;
    Ok(RenderedFrame {
        width: dst_width,
        height: dst_height,
        rgba: dst.into_vec(),
    })
}

/// Sample a single RGBA pixel at `(x, y)` from a rendered frame.
pub fn sample_pixel_rgba(frame: &RenderedFrame, x: u32, y: u32) -> Option<[u8; 4]> {
    if x >= frame.width || y >= frame.height {
        return None;
    }
    let idx = ((y as usize) * (frame.width as usize) + (x as usize)) * 4;
    if idx + 4 > frame.rgba.len() {
        return None;
    }
    Some([
        frame.rgba[idx],
        frame.rgba[idx + 1],
        frame.rgba[idx + 2],
        frame.rgba[idx + 3],
    ])
}

/// Compare two RGBA frames while zeroing out any excluded ignore `masks` (e.g. dynamic HUD clocks).
pub fn diff_baseline_masked(
    expected: &RenderedFrame,
    actual: &RenderedFrame,
    mode: VisualDiffMode,
    max_dissimilarity: f64,
    masks: &[Rect],
) -> Result<(BaselineDiffReport, Option<RenderedFrame>), PaintError> {
    if masks.is_empty() {
        return diff_baseline(expected, actual, mode, max_dissimilarity);
    }
    let mut exp = expected.clone();
    let mut act = actual.clone();
    apply_ignore_masks(&mut exp, masks);
    apply_ignore_masks(&mut act, masks);
    diff_baseline(&exp, &act, mode, max_dissimilarity)
}

fn apply_ignore_masks(frame: &mut RenderedFrame, masks: &[Rect]) {
    let w = frame.width as usize;
    let h = frame.height as usize;
    for r in masks {
        let x0 = (r.x.max(0.0).floor() as usize).min(w);
        let y0 = (r.y.max(0.0).floor() as usize).min(h);
        let x1 = ((r.x + r.width).max(0.0).ceil() as usize).min(w);
        let y1 = ((r.y + r.height).max(0.0).ceil() as usize).min(h);
        for y in y0..y1 {
            let start = (y * w + x0) * 4;
            let end = (y * w + x1) * 4;
            if end <= frame.rgba.len() {
                frame.rgba[start..end].fill(0);
            }
        }
    }
}

/// Compare two RGBA frames using vectorized `memcmp` early exit followed by either
/// `image-compare` (AA 3D) or `rendiff` (crisp 2D/UI). Allocates a highlight image only on failure.
pub fn diff_baseline(
    expected: &RenderedFrame,
    actual: &RenderedFrame,
    mode: VisualDiffMode,
    max_dissimilarity: f64,
) -> Result<(BaselineDiffReport, Option<RenderedFrame>), PaintError> {
    if expected.width != actual.width || expected.height != actual.height {
        return Err(PaintError::Image(format!(
            "dimension mismatch: expected {}x{}, got {}x{}",
            expected.width, expected.height, actual.width, actual.height
        )));
    }
    if expected.rgba == actual.rgba {
        return Ok((
            BaselineDiffReport {
                matched: true,
                mode,
                dissimilarity: 0.0,
                changed_pct: 0.0,
                diff_boxes: Vec::new(),
            },
            None,
        ));
    }

    let tile_summary = diff_two_frames_tiles(expected, actual, None, 0.04);
    let changed_pct = tile_summary.adjacent_changed_pct();
    let diff_boxes = tile_summary.dirty_boxes(4, false);

    match mode {
        VisualDiffMode::Perceptual3d => {
            let exp_img: ImageBuffer<Rgba<u8>, &[u8]> =
                ImageBuffer::from_raw(expected.width, expected.height, expected.rgba.as_slice())
                    .ok_or_else(|| PaintError::Image("invalid expected RGBA buffer".into()))?;
            let act_img: ImageBuffer<Rgba<u8>, &[u8]> =
                ImageBuffer::from_raw(actual.width, actual.height, actual.rgba.as_slice())
                    .ok_or_else(|| PaintError::Image("invalid actual RGBA buffer".into()))?;
            let exp_owned: RgbaImage = ImageBuffer::from_raw(
                expected.width,
                expected.height,
                exp_img.as_raw().to_vec(),
            )
            .ok_or_else(|| PaintError::Image("clone expected image".into()))?;
            let act_owned: RgbaImage = ImageBuffer::from_raw(
                actual.width,
                actual.height,
                act_img.as_raw().to_vec(),
            )
            .ok_or_else(|| PaintError::Image("clone actual image".into()))?;

            let sim = image_compare::rgba_hybrid_compare(&exp_owned, &act_owned)
                .map_err(|e| PaintError::Image(format!("image-compare error: {e}")))?;
            let dissimilarity = (1.0 - sim.score).clamp(0.0, 1.0);
            let matched = dissimilarity <= max_dissimilarity;
            let highlight = if matched {
                None
            } else {
                let rgb = sim.image.to_color_map().to_rgba8();
                Some(RenderedFrame {
                    width: rgb.width(),
                    height: rgb.height(),
                    rgba: rgb.into_raw(),
                })
            };
            Ok((
                BaselineDiffReport {
                    matched,
                    mode,
                    dissimilarity,
                    changed_pct,
                    diff_boxes,
                },
                highlight,
            ))
        }
        VisualDiffMode::Crisp2dUi => {
            let w = expected.width as usize;
            let h = expected.height as usize;
            let needed = w
                .checked_mul(h)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| PaintError::Image("image dimension overflow".into()))?;
            if expected.rgba.len() != needed || actual.rgba.len() != needed {
                return Err(PaintError::Image(format!(
                    "RGBA byte length mismatch for {w}x{h} (expected {needed} bytes)"
                )));
            }
            // Allow minor 4/255 per-channel rounding tolerance across GPUs; derive all Crisp2dUi
            // metrics, dirty boxes, and highlights directly from `rendiff` so pure-blue/alpha
            // deltas never disagree with YIQ perceptual delta.
            const CHANNEL_TOLERANCE: u8 = 4;
            let total = (w * h).max(1);
            let mut diff_mask = vec![false; w * h];
            let exceeded: usize = if w >= 3 && h >= 3 {
                let exp_px: Vec<[u8; 4]> = expected.rgba.as_chunks::<4>().0.to_vec();
                let act_px: Vec<[u8; 4]> = actual.rgba.as_chunks::<4>().0.to_vec();
                let exp_ref = rendiff::imgref::Img::new(exp_px.as_slice(), w, h);
                let act_ref = rendiff::imgref::Img::new(act_px.as_slice(), w, h);
                let diff = rendiff::diff(act_ref, exp_ref);
                let hist = diff.histogram();
                let max_diff = hist.max_difference();
                let hist_exceeded: usize = hist.0[usize::from(CHANNEL_TOLERANCE)..].iter().sum();
                if max_diff >= CHANNEL_TOLERANCE
                    && let Some(diff_img) = diff.diff_image()
                {
                    let min_amp = ((f64::from(CHANNEL_TOLERANCE) / f64::from(max_diff)) * 255.0)
                        .floor()
                        .clamp(1.0, 255.0) as u8;
                    let x_off = usize::from(diff_img.width() + 2 == w);
                    let y_off = usize::from(diff_img.height() + 2 == h);
                    for (dy, row) in diff_img.rows().enumerate() {
                        let fy = dy + y_off;
                        if fy >= h {
                            break;
                        }
                        for (dx, px) in row.iter().enumerate() {
                            let fx = dx + x_off;
                            if fx < w && px[1] >= min_amp {
                                diff_mask[fy * w + fx] = true;
                            }
                        }
                    }
                }
                hist_exceeded
            } else {
                let mut count = 0usize;
                for (i, (ep, ap)) in expected
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(actual.rgba.as_chunks::<4>().0.iter())
                    .enumerate()
                {
                    let delta = ep
                        .iter()
                        .zip(ap.iter())
                        .map(|(&a, &b)| a.abs_diff(b))
                        .max()
                        .unwrap_or(0);
                    if delta >= CHANNEL_TOLERANCE {
                        diff_mask[i] = true;
                        count += 1;
                    }
                }
                count
            };
            let dissimilarity = (exceeded as f64 / total as f64).clamp(0.0, 1.0);
            let matched = dissimilarity <= max_dissimilarity;
            let ui_changed_pct = (dissimilarity * 100.0) as f32;

            // Aggregate exceeded pixels into 64x64 tiles for consistent `diff_boxes`.
            let tiles_x = expected.width.div_ceil(TILE_SIZE);
            let tiles_y = expected.height.div_ceil(TILE_SIZE);
            let mut tiles = vec![TileStat::default(); (tiles_x * tiles_y) as usize];
            for y in 0..h {
                let ty = (y as u32) / TILE_SIZE;
                for x in 0..w {
                    if diff_mask[y * w + x] {
                        let tx = (x as u32) / TILE_SIZE;
                        tiles[(ty * tiles_x + tx) as usize].adjacent_changed += 1;
                    }
                }
            }
            let ui_summary = TileGridSummary {
                width: expected.width,
                height: expected.height,
                tiles_x,
                tiles_y,
                roi_pixels: (w * h) as u64,
                tiles,
                used_gpu: false,
            };
            let ui_diff_boxes = ui_summary.dirty_boxes(4, false);

            let highlight = if matched {
                None
            } else {
                let mut rgba = vec![0u8; needed];
                for (i, (&changed, act)) in diff_mask
                    .iter()
                    .zip(actual.rgba.as_chunks::<4>().0.iter())
                    .enumerate()
                {
                    let o = i * 4;
                    if changed {
                        rgba[o] = 255;
                        rgba[o + 1] = 48;
                        rgba[o + 2] = 48;
                        rgba[o + 3] = 255;
                    } else {
                        rgba[o] = act[0] / 3;
                        rgba[o + 1] = act[1] / 3;
                        rgba[o + 2] = act[2] / 3;
                        rgba[o + 3] = 255;
                    }
                }
                Some(RenderedFrame {
                    width: expected.width,
                    height: expected.height,
                    rgba,
                })
            };
            Ok((
                BaselineDiffReport {
                    matched,
                    mode,
                    dissimilarity,
                    changed_pct: ui_changed_pct,
                    diff_boxes: ui_diff_boxes,
                },
                highlight,
            ))
        }
    }
}

/// CPU 4-slot 64x64 `rayon` tile diff engine mirroring [`crate::gpu::GpuTileDiffEngine`].
pub struct CpuTileDiffEngine {
    width: u32,
    height: u32,
    tiles_x: u32,
    tiles_y: u32,
    ring: [Vec<u8>; 3],
    anchor: Vec<u8>,
    ring_cursor: usize,
    frames_pushed: usize,
}

impl CpuTileDiffEngine {
    pub fn new(width: u32, height: u32) -> Self {
        let len = (width as usize) * (height as usize) * 4;
        Self {
            width,
            height,
            tiles_x: width.div_ceil(TILE_SIZE),
            tiles_y: height.div_ceil(TILE_SIZE),
            ring: [vec![0; len], vec![0; len], vec![0; len]],
            anchor: vec![0; len],
            ring_cursor: 0,
            frames_pushed: 0,
        }
    }

    pub fn promote_current_to_anchor(&mut self) {
        if self.frames_pushed == 0 {
            return;
        }
        let curr_idx = (self.ring_cursor + 2) % 3;
        self.anchor.copy_from_slice(&self.ring[curr_idx]);
    }

    pub fn readback_current_rgba(&self) -> Result<RenderedFrame, String> {
        if self.frames_pushed == 0 {
            return Err("no CPU frame pushed yet".into());
        }
        let curr_idx = (self.ring_cursor + 2) % 3;
        Ok(RenderedFrame {
            width: self.width,
            height: self.height,
            rgba: self.ring[curr_idx].clone(),
        })
    }

    pub fn push_strided_rgba_and_diff(
        &mut self,
        rgba: &[u8],
        bytes_per_row: u32,
        roi: Option<Rect>,
        delta_threshold: f32,
        flicker_epsilon: f32,
    ) -> Result<TileGridSummary, String> {
        let min_bpr = self.width * 4;
        if bytes_per_row == min_bpr && rgba.len() == (min_bpr as usize) * (self.height as usize) {
            return self.push_rgba_and_diff(rgba, roi, delta_threshold, flicker_epsilon);
        }
        if bytes_per_row < min_bpr {
            return Err(format!(
                "bytes_per_row {bytes_per_row} < minimum row size {min_bpr}"
            ));
        }
        let needed = (bytes_per_row as usize) * (self.height as usize);
        if rgba.len() < needed {
            return Err(format!("strided frame too short: {} < {needed}", rgba.len()));
        }
        let mut packed = vec![0u8; (min_bpr as usize) * (self.height as usize)];
        for y in 0..(self.height as usize) {
            let src = y * (bytes_per_row as usize);
            let dst = y * (min_bpr as usize);
            packed[dst..dst + (min_bpr as usize)]
                .copy_from_slice(&rgba[src..src + (min_bpr as usize)]);
        }
        self.push_rgba_and_diff(&packed, roi, delta_threshold, flicker_epsilon)
    }

    pub fn push_rgba_and_diff(
        &mut self,
        rgba: &[u8],
        roi: Option<Rect>,
        delta_threshold: f32,
        flicker_epsilon: f32,
    ) -> Result<TileGridSummary, String> {
        let expected_len = (self.width as usize) * (self.height as usize) * 4;
        if rgba.len() != expected_len {
            return Err(format!(
                "frame byte length {} != expected {} ({}x{})",
                rgba.len(),
                expected_len,
                self.width,
                self.height
            ));
        }
        let curr_idx = self.ring_cursor;
        let prev1_idx = (self.ring_cursor + 2) % 3;
        let prev2_idx = (self.ring_cursor + 1) % 3;

        self.ring[curr_idx].copy_from_slice(rgba);
        let (rx0, ry0, rx1, ry1) = clamp_roi(roi, self.width, self.height);
        let tile_count = (self.tiles_x as usize) * (self.tiles_y as usize);

        if self.frames_pushed == 0 {
            self.anchor.copy_from_slice(rgba);
            self.ring_cursor = (self.ring_cursor + 1) % 3;
            self.frames_pushed = 1;
            return Ok(TileGridSummary {
                width: self.width,
                height: self.height,
                tiles_x: self.tiles_x,
                tiles_y: self.tiles_y,
                roi_pixels: u64::from(rx1 - rx0) * u64::from(ry1 - ry0),
                tiles: vec![TileStat::default(); tile_count],
                used_gpu: false,
            });
        }

        let curr = &self.ring[curr_idx];
        let prev1 = &self.ring[prev1_idx];
        let prev2 = &self.ring[prev2_idx];
        let anchor = &self.anchor;
        let has_prev2 = self.frames_pushed >= 2;
        let same_as_prev1 = curr == prev1;
        let same_as_anchor = curr == anchor;

        let tiles = if same_as_prev1 && same_as_anchor {
            vec![TileStat::default(); tile_count]
        } else {
            let (w, h, tx) = (self.width, self.height, self.tiles_x);
            (0..tile_count)
                .into_par_iter()
                .map(|tile_idx| {
                    let tile_x = (tile_idx as u32) % tx;
                    let tile_y = (tile_idx as u32) / tx;
                    let x0 = (tile_x * TILE_SIZE).max(rx0);
                    let y0 = (tile_y * TILE_SIZE).max(ry0);
                    let x1 = ((tile_x + 1) * TILE_SIZE).min(w).min(rx1);
                    let y1 = ((tile_y + 1) * TILE_SIZE).min(h).min(ry1);
                    if x0 >= x1 || y0 >= y1 {
                        return TileStat::default();
                    }
                    let mut stat = TileStat::default();
                    for y in y0..y1 {
                        let row_start = ((y as usize) * (w as usize) + (x0 as usize)) * 4;
                        let row_end = ((y as usize) * (w as usize) + (x1 as usize)) * 4;
                        let c_row = &curr[row_start..row_end];
                        let p1_row = &prev1[row_start..row_end];
                        let p2_row = &prev2[row_start..row_end];
                        let a_row = &anchor[row_start..row_end];

                        let row_same_p1 = same_as_prev1 || c_row == p1_row;
                        let row_same_anc = same_as_anchor || c_row == a_row;
                        if row_same_p1 && row_same_anc {
                            continue;
                        }
                        for (((c, p1), p2), a) in c_row
                            .as_chunks::<4>()
                            .0
                            .iter()
                            .zip(p1_row.as_chunks::<4>().0.iter())
                            .zip(p2_row.as_chunks::<4>().0.iter())
                            .zip(a_row.as_chunks::<4>().0.iter())
                        {
                            if !row_same_p1 && perceptual_delta_u8(c, p1) > delta_threshold {
                                stat.adjacent_changed += 1;
                                if has_prev2 && perceptual_delta_u8(c, p2) < flicker_epsilon {
                                    stat.flicker_changed += 1;
                                }
                            }
                            if !row_same_anc && perceptual_delta_u8(c, a) > delta_threshold {
                                stat.anchor_changed += 1;
                            }
                        }
                    }
                    stat
                })
                .collect()
        };

        self.ring_cursor = (self.ring_cursor + 1) % 3;
        self.frames_pushed += 1;
        Ok(TileGridSummary {
            width: self.width,
            height: self.height,
            tiles_x: self.tiles_x,
            tiles_y: self.tiles_y,
            roi_pixels: u64::from(rx1 - rx0) * u64::from(ry1 - ry0),
            tiles,
            used_gpu: false,
        })
    }
}

fn diff_two_frames_tiles(
    a: &RenderedFrame,
    b: &RenderedFrame,
    roi: Option<Rect>,
    threshold: f32,
) -> TileGridSummary {
    let mut engine = CpuTileDiffEngine::new(a.width, a.height);
    let _ = engine.push_rgba_and_diff(&a.rgba, roi, threshold, 0.015);
    engine
        .push_rgba_and_diff(&b.rgba, roi, threshold, 0.015)
        .unwrap_or(TileGridSummary {
            width: a.width,
            height: a.height,
            tiles_x: a.width.div_ceil(TILE_SIZE),
            tiles_y: a.height.div_ceil(TILE_SIZE),
            roi_pixels: u64::from(a.width) * u64::from(a.height),
            tiles: Vec::new(),
            used_gpu: false,
        })
}

#[inline]
fn perceptual_delta_u8(a: &[u8], b: &[u8]) -> f32 {
    let dr = (a[0] as f32 - b[0] as f32) / 255.0;
    let dg = (a[1] as f32 - b[1] as f32) / 255.0;
    let db = (a[2] as f32 - b[2] as f32) / 255.0;
    let y = 0.299 * dr + 0.587 * dg + 0.114 * db;
    let i = 0.596 * dr - 0.274 * dg - 0.322 * db;
    let q = 0.211 * dr - 0.523 * dg + 0.312 * db;
    (y * y * 0.5053 + i * i * 0.299 + q * q * 0.1957).sqrt()
}
