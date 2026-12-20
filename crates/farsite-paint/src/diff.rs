//! Perceptual visual diff (`farsite diff-shot`) using YIQ color distance,
//! dirty-region bounding box clustering, and `@g:e` semantic ref correlation.

use crate::annotate::{RasterTransform, draw_rect_outline};
use crate::offscreen::{PaintError, RenderedFrame};
use farsite_proto::{DiffShotReport, Rect, SnapshotRef};

/// Compare `baseline` and `current` using perceptual YIQ distance (ignoring subpixel noise
/// below `threshold`, default `0.1`), cluster changed pixels into `diff_boxes`, map those
/// boxes back to intersecting `layout_nodes` (`affected_refs`), and render a highlighted diff frame.
pub fn diff_frames(
    baseline: &RenderedFrame,
    current: &RenderedFrame,
    threshold: f32,
    layout_nodes: &[(SnapshotRef, Rect)],
) -> Result<(DiffShotReport, RenderedFrame), PaintError> {
    diff_frames_scaled(
        baseline,
        current,
        threshold,
        layout_nodes,
        RasterTransform::IDENTITY,
    )
}

pub fn diff_frames_scaled(
    baseline: &RenderedFrame,
    current: &RenderedFrame,
    threshold: f32,
    layout_nodes: &[(SnapshotRef, Rect)],
    transform: RasterTransform,
) -> Result<(DiffShotReport, RenderedFrame), PaintError> {
    let w = baseline.width.max(current.width);
    let h = baseline.height.max(current.height);
    if w == 0 || h == 0 {
        return Err(PaintError::InvalidDimensions {
            width: w,
            height: h,
        });
    }

    let max_delta = 35_215.0_f32 * threshold.clamp(0.0, 1.0).powi(2);
    let total_pixels = (w as u64) * (h as u64);

    let tile_size = 16u32;
    let tiles_x = w.div_ceil(tile_size) as usize;
    let tiles_y = h.div_ceil(tile_size) as usize;
    let mut dirty_tiles = vec![false; tiles_x * tiles_y];

    let mut diff_rgba = vec![0u8; (w as usize) * (h as usize) * 4];
    let mut changed_pixels: u64 = 0;

    for y in 0..h {
        for x in 0..w {
            let p1 = sample_rgba(baseline, x, y);
            let p2 = sample_rgba(current, x, y);
            let delta = yiq_delta(p1, p2);
            let out_idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
            if delta > max_delta {
                changed_pixels += 1;
                dirty_tiles[(y / tile_size) as usize * tiles_x + (x / tile_size) as usize] = true;
                // Vivid magenta highlight for changed pixels
                diff_rgba[out_idx..out_idx + 4].copy_from_slice(&[255, 0, 110, 255]);
            } else {
                // Dimmed grayscale context pixel
                let gray =
                    (((p2[0] as u32 * 30) + (p2[1] as u32 * 59) + (p2[2] as u32 * 11)) / 100) as u8;
                let dim = gray / 2 + 120;
                diff_rgba[out_idx..out_idx + 4].copy_from_slice(&[dim, dim, dim, 255]);
            }
        }
    }

    let diff_boxes = cluster_dirty_tiles(&dirty_tiles, tiles_x, tiles_y, tile_size, w, h);

    let mut diff_frame = RenderedFrame {
        width: w,
        height: h,
        rgba: diff_rgba,
    };
    for box_rect in &diff_boxes {
        draw_rect_outline(&mut diff_frame, *box_rect, 2, [234, 179, 8, 255]);
    }

    let mut affected_refs = Vec::new();
    for (sref, nrect) in layout_nodes {
        if let Some(pixel_rect) = transform.pixel_rect(*nrect, current)
            && diff_boxes.iter().any(|b| rects_intersect(*b, pixel_rect))
            && !affected_refs.contains(sref)
        {
            affected_refs.push(*sref);
        }
    }

    let changed_pct = if total_pixels == 0 {
        0.0
    } else {
        ((changed_pixels as f64 / total_pixels as f64) * 100.0 * 1000.0).round() as f32 / 1000.0
    };

    let report = DiffShotReport {
        r#match: changed_pixels == 0,
        changed_pixels,
        total_pixels,
        changed_pct,
        diff_boxes,
        affected_refs,
        out_path: None,
        base64: None,
    };

    Ok((report, diff_frame))
}

fn sample_rgba(frame: &RenderedFrame, x: u32, y: u32) -> [u8; 4] {
    if x >= frame.width || y >= frame.height {
        return [0, 0, 0, 0];
    }
    let idx = ((y as usize) * (frame.width as usize) + (x as usize)) * 4;
    if idx + 4 <= frame.rgba.len() {
        [
            frame.rgba[idx],
            frame.rgba[idx + 1],
            frame.rgba[idx + 2],
            frame.rgba[idx + 3],
        ]
    } else {
        [0, 0, 0, 0]
    }
}

/// Perceptual YIQ color difference (NTSC luminance + chrominance weighting).
fn yiq_delta(a: [u8; 4], b: [u8; 4]) -> f32 {
    if a == b {
        return 0.0;
    }
    let dr = (a[0] as f32) - (b[0] as f32);
    let dg = (a[1] as f32) - (b[1] as f32);
    let db = (a[2] as f32) - (b[2] as f32);
    let da = (a[3] as f32) - (b[3] as f32);

    let y = 0.298_895_3 * dr + 0.586_622_5 * dg + 0.114_482_2 * db;
    let i = 0.595_977_9 * dr - 0.274_176_1 * dg - 0.321_801_9 * db;
    let q = 0.211_470_2 * dr - 0.522_617_1 * dg + 0.311_146_9 * db;
    0.5053 * y * y + 0.299 * i * i + 0.1957 * q * q + 0.25 * da * da
}

/// Connected-component flood fill over dirty 16x16 tiles to emit clean bounding boxes.
fn cluster_dirty_tiles(
    dirty: &[bool],
    tiles_x: usize,
    tiles_y: usize,
    tile_size: u32,
    max_w: u32,
    max_h: u32,
) -> Vec<Rect> {
    let mut visited = vec![false; dirty.len()];
    let mut boxes = Vec::new();

    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            let start = ty * tiles_x + tx;
            if !dirty[start] || visited[start] {
                continue;
            }
            let mut stack = vec![(tx, ty)];
            visited[start] = true;
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (tx, tx, ty, ty);

            while let Some((cx, cy)) = stack.pop() {
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                for dy in -1i32..=1 {
                    for dx in -1i32..=1 {
                        if dx == 0 && dy == 0 {
                            continue;
                        }
                        let nx = cx as i32 + dx;
                        let ny = cy as i32 + dy;
                        if nx >= 0 && ny >= 0 && (nx as usize) < tiles_x && (ny as usize) < tiles_y
                        {
                            let ni = (ny as usize) * tiles_x + (nx as usize);
                            if dirty[ni] && !visited[ni] {
                                visited[ni] = true;
                                stack.push((nx as usize, ny as usize));
                            }
                        }
                    }
                }
            }

            let x0 = (min_x as u32) * tile_size;
            let y0 = (min_y as u32) * tile_size;
            let x1 = (((max_x + 1) as u32) * tile_size).min(max_w);
            let y1 = (((max_y + 1) as u32) * tile_size).min(max_h);
            boxes.push(Rect {
                x: x0 as f32,
                y: y0 as f32,
                width: x1.saturating_sub(x0) as f32,
                height: y1.saturating_sub(y0) as f32,
            });
        }
    }
    boxes
}

fn rects_intersect(a: Rect, b: Rect) -> bool {
    a.x < (b.x + b.width)
        && (a.x + a.width) > b.x
        && a.y < (b.y + b.height)
        && (a.y + a.height) > b.y
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_refs_intersect_physical_pixels_at_dpr_two() {
        let baseline = RenderedFrame {
            width: 128,
            height: 128,
            rgba: vec![0; 128 * 128 * 4],
        };
        let mut current = baseline.clone();
        let offset = (100 * 128 + 100) * 4;
        current.rgba[offset..offset + 4].copy_from_slice(&[255; 4]);
        let changed = SnapshotRef::new(1, 1);
        let other = SnapshotRef::new(1, 2);
        let nodes = [
            (
                changed,
                Rect {
                    x: 60.0,
                    y: 60.0,
                    width: 2.0,
                    height: 2.0,
                },
            ),
            (
                other,
                Rect {
                    x: 100.0,
                    y: 100.0,
                    width: 2.0,
                    height: 2.0,
                },
            ),
        ];
        let transform = RasterTransform {
            dpr: 2.0,
            clip_x: 10.0,
            clip_y: 10.0,
        };
        let (report, _) = diff_frames_scaled(&baseline, &current, 0.1, &nodes, transform).unwrap();
        assert_eq!(report.affected_refs, vec![changed]);
    }
}
