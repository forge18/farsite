//! Annotated screenshot overlay stamping bounding boxes and `@g<gen>:e<id>` ref badges.

use crate::offscreen::RenderedFrame;
use farsite_dom::SimDocument;
use farsite_layout::{OcclusionStatus, bounding_rect, check_occlusion};
use farsite_proto::{Rect, SnapshotRef};

#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationTarget {
    pub r#ref: SnapshotRef,
    pub rect: Rect,
    pub occluded: bool,
}

const INTERACTIVE_ROLES: &[&str] = &[
    "button",
    "link",
    "textbox",
    "searchbox",
    "checkbox",
    "radio",
    "combobox",
    "tab",
    "option",
    "menuitem",
];

/// Collect visible interactive targets from a `SimDocument` using the same `@g:e` ref namespace.
pub fn collect_annotation_targets(doc: &SimDocument) -> Vec<AnnotationTarget> {
    let mut out = Vec::new();
    for id in doc.all_element_ids() {
        let Some((role, _)) = doc.semantic_role_and_name(id) else {
            continue;
        };
        if !INTERACTIVE_ROLES.contains(&role.as_str()) && doc.listeners(id).is_empty() {
            continue;
        }
        let Some(rect) = bounding_rect(doc, id) else {
            continue;
        };
        if rect.width <= 0.0 || rect.height <= 0.0 {
            continue;
        }
        let occluded = matches!(check_occlusion(doc, id), OcclusionStatus::Occluded { .. });
        out.push(AnnotationTarget {
            r#ref: doc.snapshot_ref(id),
            rect,
            occluded,
        });
    }
    out
}

/// Paint solid opaque mask rectangles over sensitive/dynamic regions (Playwright `screenshot({ mask })`).
pub fn mask_frame_rects(frame: &mut RenderedFrame, rects: &[Rect]) {
    let color = [255, 0, 255, 255];
    for r in rects {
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
    for target in targets {
        let color = if target.occluded {
            [220, 38, 38, 255] // red for occluded targets
        } else {
            [37, 99, 235, 255] // blue for clear interactive targets
        };
        draw_rect_outline(frame, target.rect, 2, color);

        let label = target.r#ref.to_string();
        let pad = 2i32;
        let char_w = 6i32;
        let badge_w = (label.len() as i32) * char_w + pad * 2;
        let badge_h = 7 + pad * 2;

        let bx = (target.rect.x.round() as i32).clamp(0, (frame.width as i32 - badge_w).max(0));
        let by = ((target.rect.y.round() as i32) - badge_h)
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

pub(crate) fn draw_rect_outline(frame: &mut RenderedFrame, rect: Rect, thickness: i32, rgba: [u8; 4]) {
    let x0 = rect.x.round() as i32;
    let y0 = rect.y.round() as i32;
    let w = rect.width.round() as i32;
    let h = rect.height.round() as i32;
    if w <= 0 || h <= 0 {
        return;
    }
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
