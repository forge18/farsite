//! Annotated screenshot overlay stamping bounding boxes and compact ref badges.

use crate::geom::Rect;
use crate::image_ops::frame::RenderedFrame;

#[derive(Debug, Clone, PartialEq)]
pub struct LabelTarget {
    pub label: String,
    pub rect: Rect,
    pub occluded: bool,
}

/// Transform logical viewport coordinates into a captured image's pixel space.
#[derive(Debug, Clone, Copy)]
pub struct RasterTransform {
    pub dpr: f32,
    pub clip_x: f32,
    pub clip_y: f32,
}

impl RasterTransform {
    pub const IDENTITY: Self = Self {
        dpr: 1.0,
        clip_x: 0.0,
        clip_y: 0.0,
    };

    /// Use the actual raster scale, including engines that return logical-sized screenshots.
    pub fn for_capture(frame: &RenderedFrame, logical_width: f32, clip_x: f32, clip_y: f32) -> Self {
        let dpr = if logical_width > 0.0 && frame.width > 0 {
            frame.width as f32 / logical_width
        } else {
            1.0
        };
        Self {
            dpr,
            clip_x,
            clip_y,
        }
    }

    pub fn pixel_rect(self, rect: Rect, frame: &RenderedFrame) -> Option<Rect> {
        let x0 = ((rect.x - self.clip_x) * self.dpr).clamp(0.0, frame.width as f32);
        let y0 = ((rect.y - self.clip_y) * self.dpr).clamp(0.0, frame.height as f32);
        let x1 = ((rect.x + rect.width - self.clip_x) * self.dpr).clamp(0.0, frame.width as f32);
        let y1 = ((rect.y + rect.height - self.clip_y) * self.dpr).clamp(0.0, frame.height as f32);
        (x1 > x0 && y1 > y0).then_some(Rect {
            x: x0,
            y: y0,
            width: x1 - x0,
            height: y1 - y0,
        })
    }

    /// Convert logical coordinates to enclosing, clipped integer raster bounds.
    pub fn pixel_bounds(self, rect: Rect, frame: &RenderedFrame) -> Option<(u32, u32, u32, u32)> {
        let rect = self.pixel_rect(rect, frame)?;
        let x = rect.x.floor() as u32;
        let y = rect.y.floor() as u32;
        Some((
            x,
            y,
            (rect.x + rect.width).ceil() as u32 - x,
            (rect.y + rect.height).ceil() as u32 - y,
        ))
    }
}

/// Mask rectangles in 1x pixel coordinates (identity-transform convenience wrapper).
pub fn mask_frame_rects(frame: &mut RenderedFrame, rects: &[Rect]) {
    mask_frame_rects_scaled(frame, rects, RasterTransform::IDENTITY);
}

/// Paint solid opaque mask rectangles over sensitive/dynamic regions.
pub fn mask_frame_rects_scaled(
    frame: &mut RenderedFrame,
    rects: &[Rect],
    transform: RasterTransform,
) {
    let color = [255, 0, 255, 255];
    for rect in rects {
        if let Some((x, y, width, height)) = transform.pixel_bounds(*rect, frame) {
            fill_rect(
                frame,
                x as i32,
                y as i32,
                width as i32,
                height as i32,
                color,
            );
        }
    }
}

/// Annotate a 1x frame with string labels (identity-transform convenience wrapper).
pub fn annotate_frame_labels(frame: &mut RenderedFrame, targets: &[LabelTarget]) {
    annotate_frame_labels_scaled(frame, targets, RasterTransform::IDENTITY);
}

/// Stamp crisp bounding boxes and ref badges using the capture transform.
pub fn annotate_frame_labels_scaled(
    frame: &mut RenderedFrame,
    targets: &[LabelTarget],
    transform: RasterTransform,
) {
    for target in targets {
        let Some(rect) = transform.pixel_rect(target.rect, frame) else {
            continue;
        };
        let color = if target.occluded {
            [220, 38, 38, 255] // red for occluded targets
        } else {
            [37, 99, 235, 255] // blue for clear interactive targets
        };
        draw_rect_outline(frame, rect, 2, color);

        let pad = 2i32;
        let char_w = 6i32;
        let badge_w = (target.label.len() as i32) * char_w + pad * 2;
        let badge_h = 7 + pad * 2;

        let bx = (rect.x.round() as i32).clamp(0, (frame.width as i32 - badge_w).max(0));
        let by = ((rect.y.round() as i32) - badge_h)
            .max(0)
            .min((frame.height as i32 - badge_h).max(0));

        fill_rect(frame, bx, by, badge_w, badge_h, color);
        draw_text(frame, bx + pad, by + pad, &target.label, [255, 255, 255, 255]);
    }
}

fn put_pixel(frame: &mut RenderedFrame, x: i32, y: i32, rgba: [u8; 4]) {
    if x < 0 || y < 0 || x >= frame.width as i32 || y >= frame.height as i32 {
        return;
    }
    let idx = ((y as usize) * (frame.width as usize) + (x as usize)) * 4;
    if idx + 4 <= frame.rgba.len() {
        frame.rgba[idx..idx + 4].copy_from_slice(&rgba);
    }
}

pub fn fill_rect(frame: &mut RenderedFrame, x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4]) {
    for py in y..(y + h) {
        for px in x..(x + w) {
            put_pixel(frame, px, py, rgba);
        }
    }
}

pub fn draw_rect_outline(frame: &mut RenderedFrame, rect: Rect, thickness: i32, rgba: [u8; 4]) {
    let x0 = rect.x.round() as i32;
    let y0 = rect.y.round() as i32;
    let w = rect.width.round() as i32;
    let h = rect.height.round() as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    let thickness = thickness.min(w).min(h);
    fill_rect(frame, x0, y0, w, thickness, rgba);
    fill_rect(frame, x0, y0 + h - thickness, w, thickness, rgba);
    fill_rect(frame, x0, y0, thickness, h, rgba);
    fill_rect(frame, x0 + w - thickness, y0, thickness, h, rgba);
}

pub fn draw_text(frame: &mut RenderedFrame, x: i32, y: i32, text: &str, rgba: [u8; 4]) {
    let mut cursor_x = x;
    for ch in text.chars() {
        let glyph = glyph_5x7(ch);
        for (row, bits) in glyph.iter().enumerate() {
            for col in 0..5 {
                if (bits >> (4 - col)) & 1 == 1 {
                    put_pixel(frame, cursor_x + col, y + row as i32, rgba);
                }
            }
        }
        cursor_x += 6;
    }
}

/// Minimal 5x7 bitmap font covering ref/timestamp badge glyphs (`@g:e`, `@s:t:e`, `t=12ms`, `#1`).
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110],
        'd' => [0b00001, 0b00001, 0b01111, 0b10001, 0b10001, 0b10001, 0b01111],
        'g' => [0b00000, 0b01111, 0b10001, 0b10001, 0b01111, 0b00001, 0b01110],
        'e' => [0b00000, 0b01110, 0b10001, 0b11111, 0b10000, 0b10001, 0b01110],
        't' => [0b00100, 0b01110, 0b00100, 0b00100, 0b00100, 0b00101, 0b00010],
        'm' => [0b00000, 0b11010, 0b10101, 0b10101, 0b10101, 0b10001, 0b10001],
        's' => [0b00000, 0b01111, 0b10000, 0b01110, 0b00001, 0b11110, 0b00000],
        '=' => [0b00000, 0b00000, 0b11111, 0b00000, 0b11111, 0b00000, 0b00000],
        ':' => [0b00000, 0b00100, 0b00100, 0b00000, 0b00100, 0b00100, 0b00000],
        '#' => [0b01010, 0b11111, 0b01010, 0b01010, 0b11111, 0b01010, 0b00000],
        '0' => [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
        '1' => [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
        '2' => [0b01110, 0b10001, 0b00001, 0b00110, 0b01000, 0b10000, 0b11111],
        '3' => [0b01110, 0b10001, 0b00001, 0b00110, 0b00001, 0b10001, 0b01110],
        '4' => [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
        '5' => [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
        '6' => [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
        '7' => [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
        '8' => [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
        '9' => [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
        _ => [0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000, 0b00000],
    }
}
