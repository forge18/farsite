//! Annotated screenshot overlay stamping bounding boxes and `@g<gen>:e<id>` ref badges.

use crate::frame::RenderedFrame;
pub use farsite_core::image_ops::annotate::{
    LabelTarget, RasterTransform, draw_rect_outline, draw_text, fill_rect, mask_frame_rects,
    mask_frame_rects_scaled,
};
use farsite_proto::{Rect, SnapshotRef};

#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationTarget {
    pub r#ref: SnapshotRef,
    pub rect: Rect,
    pub occluded: bool,
}

/// Annotate a 1x frame (identity-transform convenience wrapper).
pub fn annotate_frame(frame: &mut RenderedFrame, targets: &[AnnotationTarget]) {
    annotate_frame_scaled(frame, targets, RasterTransform::IDENTITY);
}

/// Stamp crisp bounding boxes and ref badges using the capture transform.
pub fn annotate_frame_scaled(
    frame: &mut RenderedFrame,
    targets: &[AnnotationTarget],
    transform: RasterTransform,
) {
    let labels: Vec<LabelTarget> = targets
        .iter()
        .map(|target| LabelTarget {
            label: target.r#ref.to_string(),
            rect: target.rect,
            occluded: target.occluded,
        })
        .collect();
    farsite_core::image_ops::annotate_frame_labels_scaled(frame, &labels, transform);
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
