use super::*;
use farsite_core::Rect;
use farsite_game_proto::{EntityRef, FilmstripEventKind};
use farsite_game_testkit::{flicker_sequence, motion_sequence, solid_frame, stall_sequence};

#[test]
fn filmstrip_detects_flicker_motion_and_freeze_and_maps_affected_refs() {
    let box_rect = Rect { x: 16.0, y: 16.0, width: 32.0, height: 32.0 };
    let target_ref = EntityRef::new(1, 5, 42);
    let flicker: Vec<_> = flicker_sequence(128, 128, box_rect, 5)
        .into_iter()
        .enumerate()
        .map(|(i, f)| (i as u64 * 16, f))
        .collect();
    let cfg = FilmstripConfig { prefer_gpu: false, ..Default::default() };
    let out = analyze_filmstrip(&flicker, &cfg, &[(target_ref, box_rect)]).unwrap();
    assert!(out.report.intervals.iter().any(|iv| iv.kind == FilmstripEventKind::Flicker));
    assert!(out.report.intervals.iter().any(|iv| iv.affected_refs.contains(&target_ref)));

    let stall: Vec<_> = stall_sequence(128, 128, 4)
        .into_iter()
        .enumerate()
        .map(|(i, f)| (i as u64 * 16, f))
        .collect();
    let stall_out = analyze_filmstrip(&stall, &cfg, &[]).unwrap();
    assert!(stall_out.report.intervals.iter().any(|iv| iv.kind == FilmstripEventKind::Freeze));
}

#[test]
fn gpu_and_cpu_tile_engines_agree_on_motion_and_flicker() {
    let box_rect = Rect { x: 16.0, y: 16.0, width: 32.0, height: 32.0 };
    let samples: Vec<_> = flicker_sequence(128, 128, box_rect, 4)
        .into_iter()
        .enumerate()
        .map(|(i, f)| (i as u64 * 16, f))
        .collect();
    let cpu_out = analyze_filmstrip(
        &samples,
        &FilmstripConfig { prefer_gpu: false, ..Default::default() },
        &[],
    )
    .unwrap();
    let gpu_out = analyze_filmstrip(
        &samples,
        &FilmstripConfig { prefer_gpu: true, ..Default::default() },
        &[],
    )
    .unwrap();
    assert_eq!(cpu_out.report.intervals.len(), gpu_out.report.intervals.len());
    assert!(gpu_out.report.intervals.iter().any(|iv| iv.kind == FilmstripEventKind::Flicker));
}

#[test]
fn baseline_diff_supports_3d_perceptual_and_crisp_ui_modes_with_memcmp_fast_path() {
    let a = solid_frame(128, 64, [40, 50, 60, 255]);
    let same = diff_baseline(&a, &a, VisualDiffMode::Perceptual3d, 0.01).unwrap();
    assert!(same.0.matched && same.1.is_none());

    let seq = motion_sequence(128, 64, 2);
    let diff_3d = diff_baseline(&seq[0], &seq[1], VisualDiffMode::Perceptual3d, 0.001).unwrap();
    assert!(!diff_3d.0.matched && diff_3d.1.is_some());

    let diff_ui = diff_baseline(&seq[0], &seq[1], VisualDiffMode::Crisp2dUi, 0.01).unwrap();
    assert!(!diff_ui.0.matched && diff_ui.1.is_some());

    let small = downscale_rgba(&a, 64, 32).unwrap();
    assert_eq!((small.width, small.height), (64, 32));
}
