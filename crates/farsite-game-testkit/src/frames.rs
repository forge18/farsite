//! Synthetic RGBA frame generators for testing temporal filmstrips (motion, flicker, stall).

use farsite_core::image_ops::{RenderedFrame, fill_rect};
use farsite_core::Rect;

pub fn solid_frame(width: u32, height: u32, rgba: [u8; 4]) -> RenderedFrame {
    let mut buf = Vec::with_capacity((width as usize) * (height as usize) * 4);
    for _ in 0..((width as usize) * (height as usize)) {
        buf.extend_from_slice(&rgba);
    }
    RenderedFrame {
        width,
        height,
        rgba: buf,
    }
}

pub fn rect_frame(
    width: u32,
    height: u32,
    bg: [u8; 4],
    rect: Rect,
    fg: [u8; 4],
) -> RenderedFrame {
    let mut frame = solid_frame(width, height, bg);
    fill_rect(
        &mut frame,
        rect.x.round() as i32,
        rect.y.round() as i32,
        rect.width.round() as i32,
        rect.height.round() as i32,
        fg,
    );
    frame
}

/// Produce `count` identical frames representing a frozen/stalled render loop.
pub fn stall_sequence(width: u32, height: u32, count: usize) -> Vec<RenderedFrame> {
    (0..count)
        .map(|_| solid_frame(width, height, [30, 30, 40, 255]))
        .collect()
}

/// Produce `count` frames with a rectangle alternating colors every frame (z-fighting / flicker).
pub fn flicker_sequence(width: u32, height: u32, rect: Rect, count: usize) -> Vec<RenderedFrame> {
    (0..count)
        .map(|i| {
            let fg = if i % 2 == 0 {
                [240, 40, 40, 255]
            } else {
                [40, 240, 40, 255]
            };
            rect_frame(width, height, [20, 20, 25, 255], rect, fg)
        })
        .collect()
}

/// Produce `count` frames with a rectangle translating smoothly across X.
pub fn motion_sequence(width: u32, height: u32, count: usize) -> Vec<RenderedFrame> {
    (0..count)
        .map(|i| {
            let r = Rect {
                x: (i as f32) * 8.0,
                y: 20.0,
                width: 24.0,
                height: 24.0,
            };
            rect_frame(width, height, [15, 15, 20, 255], r, [60, 140, 255, 255])
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_sequences_generate_expected_frame_differences() {
        let stall = stall_sequence(64, 64, 3);
        assert_eq!(stall[0].rgba, stall[2].rgba);

        let r = Rect { x: 8.0, y: 8.0, width: 16.0, height: 16.0 };
        let flicker = flicker_sequence(64, 64, r, 4);
        assert_ne!(flicker[0].rgba, flicker[1].rgba);
        assert_eq!(flicker[0].rgba, flicker[2].rgba);

        let motion = motion_sequence(128, 64, 3);
        assert_ne!(motion[0].rgba, motion[1].rgba);
        assert_ne!(motion[1].rgba, motion[2].rgba);
    }
}
