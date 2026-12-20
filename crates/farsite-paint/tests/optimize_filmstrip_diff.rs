//! Rendering, image comparison, and annotation pixel contracts.

use farsite_paint::{
    AnnotationTarget, RenderedFrame, annotate_frame, compose_filmstrip, decode_image_to_frame,
    diff_frames, encode_png, frames_differ_significantly, optimize_frame,
};
use farsite_proto::{Rect, ShotFormat, SnapshotRef};

fn make_frame(width: u32, height: u32, fill: [u8; 4]) -> RenderedFrame {
    let mut rgba = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        rgba.extend_from_slice(&fill);
    }
    RenderedFrame {
        width,
        height,
        rgba,
    }
}

fn paint_box(frame: &mut RenderedFrame, x0: u32, y0: u32, w: u32, h: u32, color: [u8; 4]) {
    for y in y0..(y0 + h).min(frame.height) {
        for x in x0..(x0 + w).min(frame.width) {
            let idx = ((y * frame.width + x) * 4) as usize;
            frame.rgba[idx..idx + 4].copy_from_slice(&color);
        }
    }
}

#[test]
fn optimizes_downscales_crops_and_roundtrips_webp_jpeg_png() {
    let mut frame = make_frame(1280, 720, [245, 248, 252, 255]);
    paint_box(&mut frame, 100, 100, 300, 160, [37, 99, 235, 255]);
    paint_box(&mut frame, 500, 260, 400, 200, [220, 38, 38, 255]);

    let png_full = optimize_frame(&frame, ShotFormat::Png, 80, None, None).unwrap();
    let jpeg_opt = optimize_frame(&frame, ShotFormat::Jpeg, 72, Some(640), None).unwrap();
    let webp_opt = optimize_frame(&frame, ShotFormat::Webp, 78, Some(640), None).unwrap();

    assert_eq!(png_full.width, 1280);
    assert_eq!(jpeg_opt.width, 640);
    assert_eq!(jpeg_opt.height, 360);
    assert_eq!(webp_opt.width, 640);
    assert_eq!(webp_opt.height, 360);
    assert!(jpeg_opt.to_data_uri().starts_with("data:image/jpeg;base64,"));
    assert!(webp_opt.to_data_uri().starts_with("data:image/webp;base64,"));

    // Element crop
    let crop = optimize_frame(
        &frame,
        ShotFormat::Png,
        80,
        None,
        Some(Rect {
            x: 100.0,
            y: 100.0,
            width: 300.0,
            height: 160.0,
        }),
    )
    .unwrap();
    assert_eq!(crop.width, 300);
    assert_eq!(crop.height, 160);

    // Roundtrip decode
    let decoded = decode_image_to_frame(&png_full.bytes).unwrap();
    assert_eq!(decoded.width, 1280);
    assert_eq!(decoded.height, 720);
}

#[test]
fn composes_filmstrip_contact_sheet_and_detects_keyframe_changes() {
    let f1 = make_frame(640, 360, [255, 255, 255, 255]);
    let f1_same = f1.clone();
    assert!(!frames_differ_significantly(&f1, &f1_same, 0.5));

    let mut f2 = f1.clone();
    paint_box(&mut f2, 40, 40, 200, 120, [16, 185, 129, 255]);
    assert!(frames_differ_significantly(&f1, &f2, 0.5));

    let mut f3 = f2.clone();
    paint_box(&mut f3, 280, 120, 220, 140, [239, 68, 68, 255]);

    let strip = compose_filmstrip(&[(0, f1), (180, f2), (420, f3)], 240).unwrap();
    assert!(strip.width > 700);
    assert!(strip.height > 140);
    assert!(strip.has_visual_variance());
}

#[test]
fn diff_shot_computes_perceptual_diff_boxes_and_affected_refs() {
    let baseline = make_frame(320, 240, [255, 255, 255, 255]);
    let mut current = baseline.clone();

    // Subtle 1-unit noise stays below threshold 0.1
    let mut noisy = baseline.clone();
    noisy.rgba[0] = 254;
    let (match_report, _) = diff_frames(&baseline, &noisy, 0.1, &[]).unwrap();
    assert!(match_report.r#match);
    assert_eq!(match_report.changed_pixels, 0);

    // Real UI change in button box (x=40..120, y=50..90)
    paint_box(&mut current, 40, 50, 80, 40, [220, 38, 38, 255]);
    let btn_ref = SnapshotRef::new(3, 17);
    let unaffected_ref = SnapshotRef::new(3, 99);
    let nodes = vec![
        (
            btn_ref,
            Rect {
                x: 40.0,
                y: 50.0,
                width: 80.0,
                height: 40.0,
            },
        ),
        (
            unaffected_ref,
            Rect {
                x: 220.0,
                y: 180.0,
                width: 60.0,
                height: 30.0,
            },
        ),
    ];

    let (report, diff_img) = diff_frames(&baseline, &current, 0.1, &nodes).unwrap();
    assert!(!report.r#match);
    assert_eq!(report.changed_pixels, 80 * 40);
    assert!(report.changed_pct > 4.0);
    assert_eq!(report.diff_boxes.len(), 1);
    assert_eq!(report.affected_refs, vec![btn_ref]);
    assert!(diff_img.has_visual_variance());
}


#[test]
fn encodes_pure_rgba_frames_as_pdf() {
    let frame = make_frame(120, 80, [255, 0, 0, 255]);
    let pdf = farsite_paint::encode_frame_as_pdf(&frame).unwrap();
    let landscape = farsite_paint::encode_frame_as_pdf_with_options(&frame, Some("A4"), true, 12.0).unwrap();
    for bytes in [pdf, landscape] {
        assert!(bytes.starts_with(b"%PDF-1.4"));
        assert!(bytes.ends_with(b"%%EOF\n"));
        assert!(bytes.windows(5).any(|w| w == b"/Page"));
    }
}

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
    assert!(annotated.rgba.as_chunks::<4>().0.iter().any(|p| p == &[37, 99, 235, 255]));
    assert!(annotated.rgba.as_chunks::<4>().0.iter().any(|p| p == &[220, 38, 38, 255]));
    assert!(encode_png(&annotated).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
}
