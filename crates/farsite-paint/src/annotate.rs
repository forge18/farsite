//! Annotated screenshot overlay stamping bounding boxes and `@g<gen>:e<id>` ref badges.

use crate::offscreen::RenderedFrame;
use farsite_proto::{Rect, SnapshotRef};

#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationTarget {
    pub r#ref: SnapshotRef,
    pub rect: Rect,
    pub occluded: bool,
}

/// Transform viewport-relative CSS coordinates into a captured image's pixel space.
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

    /// Use the actual raster scale, including engines that return CSS-sized screenshots.
    pub fn for_capture(frame: &RenderedFrame, css_width: f32, clip_x: f32, clip_y: f32) -> Self {
        let dpr = if css_width > 0.0 && frame.width > 0 {
            frame.width as f32 / css_width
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
}

/// Paint solid opaque mask rectangles over sensitive/dynamic regions (Playwright `screenshot({ mask })`).
pub fn mask_frame_rects(frame: &mut RenderedFrame, rects: &[Rect]) {
    mask_frame_rects_scaled(frame, rects, RasterTransform::IDENTITY);
}

pub fn mask_frame_rects_scaled(
    frame: &mut RenderedFrame,
    rects: &[Rect],
    transform: RasterTransform,
) {
    let color = [255, 0, 255, 255];
    for rect in rects {
        let Some(r) = transform.pixel_rect(*rect, frame) else {
            continue;
        };
        let x0 = (r.x.floor() as i32).clamp(0, frame.width as i32);
        let y0 = (r.y.floor() as i32).clamp(0, frame.height as i32);
        let x1 = ((r.x + r.width).ceil() as i32).clamp(0, frame.width as i32);
        let y1 = ((r.y + r.height).ceil() as i32).clamp(0, frame.height as i32);
        for y in y0..y1 {
            for x in x0..x1 {
                let idx = ((y as u32 * frame.width + x as u32) * 4) as usize;
                if idx + 4 <= frame.rgba.len() {
                    frame.rgba[idx..idx + 4].copy_from_slice(&color);
                }
            }
        }
    }
}

/// Stamp crisp bounding boxes and `@g<gen>:e<id>` ref badges directly onto a rendered frame.
pub fn annotate_frame(frame: &mut RenderedFrame, targets: &[AnnotationTarget]) {
    annotate_frame_scaled(frame, targets, RasterTransform::IDENTITY);
}

pub fn annotate_frame_scaled(
    frame: &mut RenderedFrame,
    targets: &[AnnotationTarget],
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

        let label = target.r#ref.to_string();
        let pad = 2i32;
        let char_w = 6i32;
        let badge_w = (label.len() as i32) * char_w + pad * 2;
        let badge_h = 7 + pad * 2;

        let bx = (rect.x.round() as i32).clamp(0, (frame.width as i32 - badge_w).max(0));
        let by = ((rect.y.round() as i32) - badge_h)
            .max(0)
            .min((frame.height as i32 - badge_h).max(0));

        fill_rect(frame, bx, by, badge_w, badge_h, color);
        draw_text(frame, bx + pad, by + pad, &label, [255, 255, 255, 255]);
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

pub(crate) fn fill_rect(frame: &mut RenderedFrame, x: i32, y: i32, w: i32, h: i32, rgba: [u8; 4]) {
    for py in y..(y + h) {
        for px in x..(x + w) {
            put_pixel(frame, px, py, rgba);
        }
    }
}

pub(crate) fn draw_rect_outline(
    frame: &mut RenderedFrame,
    rect: Rect,
    thickness: i32,
    rgba: [u8; 4],
) {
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

pub(crate) fn draw_text(frame: &mut RenderedFrame, x: i32, y: i32, text: &str, rgba: [u8; 4]) {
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

/// Minimal 5x7 bitmap font covering `@`, `g`, `e`, `:`, and `0`–`9` for `@g<gen>:e<id>` badges.
fn glyph_5x7(ch: char) -> [u8; 7] {
    match ch {
        '@' => [0b01110, 0b10001, 0b10111, 0b10101, 0b10111, 0b10000, 0b01110],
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_mask_and_annotation_align_with_clipped_retina_pixels() {
        let mut frame = RenderedFrame {
            width: 100,
            height: 100,
            rgba: vec![0; 40_000],
        };
        let rect = Rect {
            x: 20.0,
            y: 30.0,
            width: 8.0,
            height: 6.0,
        };
        let transform = RasterTransform {
            dpr: 2.0,
            clip_x: 10.0,
            clip_y: 10.0,
        };
        mask_frame_rects_scaled(&mut frame, &[rect], transform);
        let pixel = |frame: &RenderedFrame, x: usize, y: usize| {
            let offset = (y * 100 + x) * 4;
            <[u8; 4]>::try_from(&frame.rgba[offset..offset + 4]).unwrap()
        };
        assert_eq!(pixel(&frame, 20, 40), [255, 0, 255, 255]);
        assert_eq!(pixel(&frame, 36, 40), [0; 4]);
        annotate_frame_scaled(
            &mut frame,
            &[AnnotationTarget {
                r#ref: SnapshotRef::new(1, 2),
                rect,
                occluded: false,
            }],
            transform,
        );
        assert_eq!(pixel(&frame, 20, 40), [37, 99, 235, 255]);
        assert_eq!(pixel(&frame, 25, 45), [255, 0, 255, 255]);
    }
}
