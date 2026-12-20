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
            let exp_px: Vec<[u8; 4]> = expected.rgba.as_chunks::<4>().0.to_vec();
            let act_px: Vec<[u8; 4]> = actual.rgba.as_chunks::<4>().0.to_vec();
            let exp_ref = rendiff::imgref::Img::new(exp_px.as_slice(), w, h);
            let act_ref = rendiff::imgref::Img::new(act_px.as_slice(), w, h);
            let diff = rendiff::diff(exp_ref, act_ref);
            let thresh = ((max_dissimilarity * 255.0).round() as u8).clamp(1, 255);
            let exceeded: usize = diff
                .histogram()
                .0
                .iter()
                .enumerate()
                .filter(|(delta, _)| *delta >= usize::from(thresh))
                .map(|(_, count)| *count)
                .sum();
            let total = (w * h).max(1);
            let dissimilarity = exceeded as f64 / total as f64;
            let matched = exceeded == 0;
            let highlight = if matched {
                None
            } else {
                Some(build_highlight_frame(expected, actual, 0.04))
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
                            .chunks_exact(4)
                            .zip(p1_row.chunks_exact(4))
                            .zip(p2_row.chunks_exact(4))
                            .zip(a_row.chunks_exact(4))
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

fn build_highlight_frame(expected: &RenderedFrame, actual: &RenderedFrame, thresh: f32) -> RenderedFrame {
    let mut out = actual.rgba.clone();
    for ((dst, exp), act) in out
        .chunks_exact_mut(4)
        .zip(expected.rgba.chunks_exact(4))
        .zip(actual.rgba.chunks_exact(4))
    {
        if perceptual_delta_u8(exp, act) > thresh {
            dst.copy_from_slice(&[255, 48, 80, 255]);
        } else {
            dst[0] /= 3;
            dst[1] /= 3;
            dst[2] /= 3;
            dst[3] = 255;
        }
    }
    RenderedFrame {
        width: actual.width,
        height: actual.height,
        rgba: out,
    }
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
