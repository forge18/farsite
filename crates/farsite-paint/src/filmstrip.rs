//! Change-triggered timestamped filmstrip contact-sheet composer (`farsite shot --filmstrip`).

use crate::annotate::{RasterTransform, draw_text, fill_rect};
use crate::frame::{PaintError, RenderedFrame};
use image::imageops::FilterType;
use image::{DynamicImage, RgbaImage};

/// Return `true` when at least `threshold_pct` (0.0..100.0) of sampled pixels differ meaningfully.
pub fn frames_differ_significantly(
    a: &RenderedFrame,
    b: &RenderedFrame,
    threshold_pct: f32,
) -> bool {
    if a.width != b.width || a.height != b.height {
        return true;
    }
    let total = (a.width as usize) * (a.height as usize);
    if total == 0 {
        return false;
    }
    let step = (total / 4096).max(1);
    let mut sampled = 0usize;
    let mut changed = 0usize;
    for idx in (0..total).step_by(step) {
        let o = idx * 4;
        if o + 4 > a.rgba.len() || o + 4 > b.rgba.len() {
            break;
        }
        sampled += 1;
        let dr = a.rgba[o].abs_diff(b.rgba[o]);
        let dg = a.rgba[o + 1].abs_diff(b.rgba[o + 1]);
        let db = a.rgba[o + 2].abs_diff(b.rgba[o + 2]);
        if dr > 8 || dg > 8 || db > 8 {
            changed += 1;
        }
    }
    if sampled == 0 {
        return false;
    }
    let pct = (changed as f32 / sampled as f32) * 100.0;
    pct >= threshold_pct
}

/// Stitch `(timestamp_ms, RenderedFrame)` keyframes into a single compact contact sheet
/// with crisp `t=<ms>ms` headers on each tile.
pub fn compose_filmstrip(
    keyframes: &[(u64, RenderedFrame)],
    tile_width: u32,
) -> Result<RenderedFrame, PaintError> {
    if keyframes.is_empty() {
        return Err(PaintError::Image(
            "cannot compose filmstrip from zero keyframes".into(),
        ));
    }
    let tw = tile_width.max(64);
    let first = &keyframes[0].1;
    let th = ((first.height as u64 * tw as u64) / first.width.max(1) as u64).max(36) as u32;
    let header_h = 16u32;
    let gap = 6u32;

    let cols = keyframes.len().min(4) as u32;
    let rows = keyframes.len().div_ceil(cols as usize) as u32;

    let canvas_w = cols * tw + (cols + 1) * gap;
    let canvas_h = rows * (th + header_h) + (rows + 1) * gap;

    let mut canvas = RenderedFrame {
        width: canvas_w,
        height: canvas_h,
        rgba: vec![24u8; (canvas_w as usize) * (canvas_h as usize) * 4],
    };
    // Set opaque dark background alpha
    for px in canvas.rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    for (idx, (ts_ms, frame)) in keyframes.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let ox = gap + col * (tw + gap);
        let oy = gap + row * (th + header_h + gap);

        // Header bar + timestamp badge
        fill_rect(
            &mut canvas,
            ox as i32,
            oy as i32,
            tw as i32,
            header_h as i32,
            [37, 99, 235, 255],
        );
        let label = format!("#{} t={ts_ms}ms", idx + 1);
        draw_text(
            &mut canvas,
            ox as i32 + 4,
            oy as i32 + 4,
            &label,
            [255, 255, 255, 255],
        );

        // Resize keyframe into tile
        let src_rgba = RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
            .ok_or_else(|| PaintError::Image("invalid keyframe RGBA buffer".into()))?;
        let resized = DynamicImage::ImageRgba8(src_rgba)
            .resize_exact(tw, th, FilterType::Triangle)
            .to_rgba8();

        for y in 0..th {
            let dst_y = (oy + header_h + y) as usize;
            let dst_row_start = (dst_y * canvas_w as usize + ox as usize) * 4;
            let src_row_start = (y as usize * tw as usize) * 4;
            let row_bytes = (tw as usize) * 4;
            canvas.rgba[dst_row_start..dst_row_start + row_bytes]
                .copy_from_slice(&resized.as_raw()[src_row_start..src_row_start + row_bytes]);
        }
    }

    Ok(canvas)
}

/// Crop padded regions around candidate `@gN:eM` refs from a single rendered frame and
/// stitch them into one compact labeled contact strip (`farsite probe @g1:e2 @g1:e5`).
/// Uses the identity transform for 1x frames.
pub fn compose_probe_strip(
    frame: &RenderedFrame,
    targets: &[(String, farsite_proto::Rect)],
    padding: u32,
) -> Result<RenderedFrame, PaintError> {
    compose_probe_strip_scaled(frame, targets, padding, RasterTransform::IDENTITY)
}

/// Compose a labeled contact strip from transformed CSS rectangles.
pub fn compose_probe_strip_scaled(
    frame: &RenderedFrame,
    targets: &[(String, farsite_proto::Rect)],
    padding: u32,
    transform: RasterTransform,
) -> Result<RenderedFrame, PaintError> {
    if targets.is_empty() {
        return Err(PaintError::Image(
            "cannot compose probe strip from zero targets".into(),
        ));
    }
    if frame.width == 0 || frame.height == 0 {
        return Err(PaintError::Image("cannot crop from empty frame".into()));
    }
    let src_rgba = RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone())
        .ok_or_else(|| PaintError::Image("invalid frame RGBA buffer".into()))?;
    let src_img = DynamicImage::ImageRgba8(src_rgba);

    let max_tile_w = 360u32;
    let max_tile_h = 240u32;
    let pad = padding.min(64) as f32;
    let mut tiles: Vec<(String, RgbaImage)> = Vec::with_capacity(targets.len());

    for (label, rect) in targets {
        let padded = farsite_proto::Rect {
            x: rect.x - pad,
            y: rect.y - pad,
            width: rect.width + 2.0 * pad,
            height: rect.height + 2.0 * pad,
        };
        let Some((x0, y0, cw, ch)) = transform.pixel_bounds(padded, frame) else {
            continue;
        };
        let cropped = src_img.crop_imm(x0, y0, cw, ch);
        let tile = if cw > max_tile_w || ch > max_tile_h {
            cropped
                .resize(max_tile_w, max_tile_h, FilterType::Triangle)
                .to_rgba8()
        } else {
            cropped.to_rgba8()
        };
        tiles.push((label.clone(), tile));
    }

    if tiles.is_empty() {
        return Err(PaintError::Image(
            "probe targets are outside the captured image".into(),
        ));
    }
    let header_h = 16u32;
    let gap = 6u32;
    let min_tile_w = 96u32;
    let tile_w = tiles
        .iter()
        .map(|(_, t)| t.width())
        .max()
        .unwrap_or(min_tile_w)
        .max(min_tile_w);
    let tile_h = tiles
        .iter()
        .map(|(_, t)| t.height())
        .max()
        .unwrap_or(32)
        .max(24);
    let cols = tiles.len().min(4) as u32;
    let rows = tiles.len().div_ceil(cols as usize) as u32;
    let canvas_w = cols * tile_w + (cols + 1) * gap;
    let canvas_h = rows * (tile_h + header_h) + (rows + 1) * gap;

    let mut canvas = RenderedFrame {
        width: canvas_w,
        height: canvas_h,
        rgba: vec![24u8; (canvas_w as usize) * (canvas_h as usize) * 4],
    };
    for px in canvas.rgba.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }

    for (idx, (label, tile)) in tiles.iter().enumerate() {
        let col = (idx as u32) % cols;
        let row = (idx as u32) / cols;
        let ox = gap + col * (tile_w + gap);
        let oy = gap + row * (tile_h + header_h + gap);
        fill_rect(
            &mut canvas,
            ox as i32,
            oy as i32,
            tile_w as i32,
            header_h as i32,
            [30, 64, 175, 255],
        );
        draw_text(
            &mut canvas,
            ox as i32 + 4,
            oy as i32 + 4,
            label,
            [255, 255, 255, 255],
        );
        let tw = tile.width().min(tile_w);
        let th = tile.height().min(tile_h);
        for y in 0..th {
            let dst_y = (oy + header_h + y) as usize;
            let dst_off = (dst_y * canvas_w as usize + ox as usize) * 4;
            let src_off = (y as usize * tile.width() as usize) * 4;
            let row_bytes = (tw as usize) * 4;
            canvas.rgba[dst_off..dst_off + row_bytes]
                .copy_from_slice(&tile.as_raw()[src_off..src_off + row_bytes]);
        }
    }

    Ok(canvas)
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::Rect;

    #[test]
    fn compose_probe_strip_stitches_cropped_targets_and_rejects_empty() {
        let frame = RenderedFrame {
            width: 100,
            height: 80,
            rgba: vec![200u8; 100 * 80 * 4],
        };
        assert!(compose_probe_strip(&frame, &[], 8).is_err());
        let strip = compose_probe_strip(
            &frame,
            &[
                (
                    "@g1:e2".into(),
                    Rect {
                        x: 5.0,
                        y: 5.0,
                        width: 30.0,
                        height: 20.0,
                    },
                ),
                (
                    "@g1:e5".into(),
                    Rect {
                        x: 50.0,
                        y: 10.0,
                        width: 40.0,
                        height: 25.0,
                    },
                ),
            ],
            4,
        )
        .unwrap();
        assert!(strip.width >= 200 && strip.height >= 40);
        assert_eq!(strip.rgba.len(), (strip.width * strip.height * 4) as usize);
    }
}
