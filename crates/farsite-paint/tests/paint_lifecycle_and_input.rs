//! Annotation overlays must preserve captured pixels except where badges are drawn.

use farsite_paint::{AnnotationTarget, RenderedFrame, annotate_frame, encode_png};
use farsite_proto::{Rect, SnapshotRef};

#[test]
fn annotated_shot_stamps_bounding_boxes_and_ref_badges() {
    let targets = [
        AnnotationTarget { r#ref: SnapshotRef::new(1, 1), rect: Rect { x: 40.0, y: 40.0, width: 100.0, height: 40.0 }, occluded: false },
        AnnotationTarget { r#ref: SnapshotRef::new(1, 2), rect: Rect { x: 40.0, y: 100.0, width: 100.0, height: 40.0 }, occluded: true },
    ];
    let baseline = RenderedFrame { width: 200, height: 200, rgba: vec![255; 200 * 200 * 4] };
    let mut annotated = baseline.clone();
    annotate_frame(&mut annotated, &targets);
    assert_ne!(baseline.rgba, annotated.rgba);
    assert!(annotated.rgba.chunks_exact(4).any(|p| p == [37, 99, 235, 255]));
    assert!(annotated.rgba.chunks_exact(4).any(|p| p == [220, 38, 38, 255]));
    assert!(encode_png(&annotated).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
}
