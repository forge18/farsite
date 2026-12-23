//! Wait loops, typed assertions, and multi-sample probe handlers.

use super::audio::collect_audio_snapshot;
use super::capture::{capture_rendered_frame, parse_hex_rgba};
use super::{err_resp, lookup_snapshot_props, resolve_path, stale_resp};
use crate::providers::CoreProviders;
use crate::session::GameSession;
use farsite_game_adapter::AdapterDispatch;
use farsite_game_proto::{
    AudioAssertKind, AudioSnapshot, DiagnosticCode, GameAssertOp, GameAssertReport,
    GameDiagnostic, GameIpcResponse, GameProbeOp, LogLevel, WaitCondition, WaitGameSpec,
};
use farsite_game_semantic::{audit_ui, audit_wiring, compare_value, find_targets};
use farsite_game_visual::{
    VisualDiffMode, compose_probe_strip, decode_image_to_frame, diff_baseline_masked,
    optimize_frame, sample_pixel_rgba,
};
use serde_json::{Value, json};

pub(super) async fn evaluate_wait(
    session: &mut GameSession,
    providers: &CoreProviders,
    spec: &WaitGameSpec,
) -> GameIpcResponse {
    let start_tick = session.snapshot.clock.tick;
    let start_log_len = session.snapshot.telemetry.logs.len();
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_millis(spec.timeout_ms.min(120_000));
    loop {
        if let Err(diagnostic) = session.refresh_snapshot(providers).await {
            return GameIpcResponse::Error { diagnostic };
        }
        // Hydrate live properties for any `WaitCondition::Prop` targets on lazy adapters.
        let mut need_audio = false;
        for cond in &spec.conditions {
            if matches!(cond, WaitCondition::AudioPlaying) {
                need_audio = true;
            }
            if let WaitCondition::Prop { target, .. } = cond
                && let Ok(AdapterDispatch::Handled(props)) =
                    session.adapter.get_props(target.entity_id).await
                && let Some(ent) = session
                    .snapshot
                    .entities
                    .iter_mut()
                    .find(|e| e.id == target.entity_id)
            {
                for (k, v) in props {
                    ent.properties.insert(k, v);
                }
            }
        }
        if need_audio {
            let _ = collect_audio_snapshot(session, providers).await;
        }
        let matched: Vec<usize> = spec
            .conditions
            .iter()
            .enumerate()
            .filter(|(_, c)| wait_condition_met(session, start_tick, start_log_len, c))
            .map(|(idx, _)| idx)
            .collect();
        let ok = if spec.any {
            !matched.is_empty()
        } else {
            matched.len() == spec.conditions.len()
        };
        if ok {
            return GameIpcResponse::Json {
                value: json!({
                    "matched": true,
                    "matched_indices": matched,
                    "tick": session.snapshot.clock.tick,
                    "scene": session.snapshot.scene,
                }),
            };
        }
        let now = tokio::time::Instant::now();
        if spec.timeout_ms == 0 || now >= deadline {
            let last_err = session
                .snapshot
                .telemetry
                .logs
                .iter()
                .rev()
                .find(|l| l.level == LogLevel::Error)
                .map(|l| l.message.clone());
            return GameIpcResponse::Error {
                diagnostic: GameDiagnostic {
                    code: DiagnosticCode::Timeout,
                    message: format!(
                        "wait condition not met at scene='{}' tick={} (last_error={:?})",
                        session.snapshot.scene, session.snapshot.clock.tick, last_err
                    ),
                    target: None,
                },
            };
        }
        let step = (deadline - now).min(std::time::Duration::from_millis(25));
        tokio::time::sleep(step).await;
    }
}

fn wait_condition_met(
    session: &GameSession,
    start_tick: u64,
    start_log_len: usize,
    cond: &WaitCondition,
) -> bool {
    let snap = &session.snapshot;
    match cond {
        WaitCondition::Scene { name } => snap.scene.eq_ignore_ascii_case(name),
        WaitCondition::UiText { text } => {
            let needle = text.to_ascii_lowercase();
            snap.ui.iter().any(|u| {
                u.name
                    .as_deref()
                    .is_some_and(|n| n.to_ascii_lowercase().contains(&needle))
                    || u.value
                        .as_deref()
                        .is_some_and(|v| v.to_ascii_lowercase().contains(&needle))
            })
        }
        WaitCondition::EntityExists { name } => snap
            .entities
            .iter()
            .any(|e| e.name.eq_ignore_ascii_case(name)),
        WaitCondition::Prop {
            target,
            key,
            op,
            value,
        } => lookup_snapshot_props(snap, target.entity_id)
            .and_then(|props| props.get(key).cloned())
            .is_some_and(|actual| compare_value(&actual, *op, value)),
        WaitCondition::ErrorLog => snap
            .telemetry
            .logs
            .get(start_log_len..)
            .unwrap_or(&[])
            .iter()
            .any(|l| l.level == LogLevel::Error),
        WaitCondition::Ticks { count } => snap.clock.tick.saturating_sub(start_tick) >= *count,
        WaitCondition::AudioPlaying => snap
            .telemetry
            .audio
            .as_ref()
            .is_some_and(AudioSnapshot::is_audible),
    }
}

pub(super) async fn evaluate_assert(
    session: &mut GameSession,
    providers: &CoreProviders,
    op: &GameAssertOp,
    negate: bool,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    if let GameAssertOp::DiffShot {
        baseline,
        crisp_ui,
        threshold,
        masks,
    } = op
    {
        let base_bytes = match std::fs::read(resolve_path(caller_cwd, baseline)) {
            Ok(b) => b,
            Err(e) => return err_resp(DiagnosticCode::InvalidQuery, format!("read baseline: {e}")),
        };
        let expected = match decode_image_to_frame(&base_bytes) {
            Ok(f) => f,
            Err(e) => return err_resp(DiagnosticCode::InvalidQuery, e.to_string()),
        };
        let actual = match capture_rendered_frame(session, providers).await {
            Ok(f) => f,
            Err(diag) => return GameIpcResponse::Error { diagnostic: diag },
        };
        let mode = if *crisp_ui {
            VisualDiffMode::Crisp2dUi
        } else {
            VisualDiffMode::Perceptual3d
        };
        let (diff_report, _) =
            match diff_baseline_masked(&expected, &actual, mode, *threshold, masks) {
                Ok(r) => r,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
        let passed = if negate {
            !diff_report.matched
        } else {
            diff_report.matched
        };
        let report = GameAssertReport {
            passed,
            detail: format!(
                "diff-shot '{baseline}' dissimilarity={:.4} <= {:.4}",
                diff_report.dissimilarity, threshold
            ),
            actual: Some(json!({
                "dissimilarity": diff_report.dissimilarity,
                "changed_pct": diff_report.changed_pct,
                "diff_boxes": diff_report.diff_boxes,
            })),
        };
        return GameIpcResponse::Json {
            value: serde_json::to_value(&report).unwrap_or_default(),
        };
    }

    if let GameAssertOp::Pixel {
        x,
        y,
        hex,
        tolerance,
    } = op
    {
        let Some(expected) = parse_hex_rgba(hex) else {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("invalid expected pixel hex '{hex}'; use #rrggbb or #rrggbbaa"),
            );
        };
        let frame = match capture_rendered_frame(session, providers).await {
            Ok(f) => f,
            Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
        };
        let Some(got) = sample_pixel_rgba(&frame, *x, *y) else {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!(
                    "pixel ({x}, {y}) is out of bounds for {}x{} frame",
                    frame.width, frame.height
                ),
            );
        };
        let check_alpha = hex.trim_start_matches('#').len() == 8;
        let channels = if check_alpha { 4 } else { 3 };
        let max_delta = (0..channels)
            .map(|i| got[i].abs_diff(expected[i]))
            .max()
            .unwrap_or(0);
        let raw_passed = max_delta <= *tolerance;
        let passed = if negate { !raw_passed } else { raw_passed };
        let got_hex = format!("#{:02x}{:02x}{:02x}{:02x}", got[0], got[1], got[2], got[3]);
        let report = GameAssertReport {
            passed,
            detail: format!(
                "pixel ({x},{y}) {got_hex} ~= {hex} (max_channel_delta={max_delta} <= {tolerance})"
            ),
            actual: Some(json!({
                "x": x,
                "y": y,
                "rgba": got,
                "hex": got_hex,
                "max_delta": max_delta,
                "tolerance": tolerance,
            })),
        };
        return GameIpcResponse::Json {
            value: serde_json::to_value(&report).unwrap_or_default(),
        };
    }

    if let GameAssertOp::Audio { check } = op {
        if let AudioAssertKind::Band {
            min_hz,
            max_hz,
            min_db,
            duration_ms,
        } = check
        {
            let cap = match session.adapter.audio_capture(*duration_ms).await {
                Ok(AdapterDispatch::Handled(c)) => c,
                Ok(AdapterDispatch::UseCoreDefault) => {
                    let Some(audio_prov) = &providers.audio else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "audio band assertion requires engine or OS per-process PCM capture",
                        );
                    };
                    let Some(pid) = session.target_pid() else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "cannot capture OS audio for band assertion: target PID is unknown",
                        );
                    };
                    match audio_prov.capture_process_audio(pid, *duration_ms) {
                        Ok(c) => c,
                        Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    return err_resp(DiagnosticCode::Unsupported, msg);
                }
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            };
            let wav_bytes = cap.wav_bytes.unwrap_or_else(|| {
                farsite_game_proto::encode_wav_pcm16(&cap.samples, cap.sample_rate, cap.channels)
            });
            let Some(band_db) =
                farsite_game_proto::band_energy_db_from_wav(&wav_bytes, *min_hz, *max_hz)
            else {
                return err_resp(
                    DiagnosticCode::EngineError,
                    "failed to decode captured audio WAV for frequency band check",
                );
            };
            let raw_passed = band_db >= *min_db;
            let passed = if negate { !raw_passed } else { raw_passed };
            let report = GameAssertReport {
                passed,
                detail: format!(
                    "audio band [{min_hz:.0}..{max_hz:.0} Hz] = {band_db:.1} dBFS >= {min_db:.1} dBFS"
                ),
                actual: Some(json!({
                    "min_hz": min_hz,
                    "max_hz": max_hz,
                    "band_db": band_db,
                    "min_db": min_db,
                    "sample_rate": cap.sample_rate,
                    "channels": cap.channels,
                })),
            };
            return GameIpcResponse::Json {
                value: serde_json::to_value(&report).unwrap_or_default(),
            };
        }
        let audio = match collect_audio_snapshot(session, providers).await {
            Ok(a) => a,
            Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
        };
        let (raw_passed, detail) = match check {
            AudioAssertKind::Playing => (
                audio.is_audible(),
                format!(
                    "audio playing (silent={}, rms_db={:?}, active_sources={})",
                    audio.silent,
                    audio.rms_db,
                    audio.active_sources.iter().filter(|s| s.playing).count()
                ),
            ),
            AudioAssertKind::Silent => (
                !audio.is_audible(),
                format!(
                    "audio silent (silent={}, rms_db={:?}, active_sources={})",
                    audio.silent,
                    audio.rms_db,
                    audio.active_sources.iter().filter(|s| s.playing).count()
                ),
            ),
            AudioAssertKind::NoClipping => (
                !audio.clipping,
                format!(
                    "audio no-clipping (clipping={}, peak_db={:?})",
                    audio.clipping, audio.peak_db
                ),
            ),
            AudioAssertKind::Source { name } => {
                let needle = name.to_ascii_lowercase();
                let found = audio.active_sources.iter().any(|s| {
                    s.playing
                        && (s.name.to_ascii_lowercase().contains(&needle)
                            || s.clip
                                .as_deref()
                                .is_some_and(|c| c.to_ascii_lowercase().contains(&needle)))
                });
                (found, format!("audio source '{name}' playing"))
            }
            AudioAssertKind::Band { .. } => unreachable!(),
        };
        let passed = if negate { !raw_passed } else { raw_passed };
        let report = GameAssertReport {
            passed,
            detail,
            actual: Some(serde_json::to_value(&audio).unwrap_or_default()),
        };
        return GameIpcResponse::Json {
            value: serde_json::to_value(&report).unwrap_or_default(),
        };
    }

    let snap = &session.snapshot;
    let (raw_passed, detail, actual) = match op {
        GameAssertOp::Prop {
            target,
            key,
            op: cmp,
            value,
        } => {
            if !target.matches_snapshot(snap) {
                return stale_resp(*target);
            }
            let got =
                lookup_snapshot_props(snap, target.entity_id).and_then(|p| p.get(key).cloned());
            let ok = got.as_ref().is_some_and(|v| compare_value(v, *cmp, value));
            (ok, format!("{target}.{key} {cmp:?} {value}"), got)
        }
        GameAssertOp::Exists { query, ui_only } => {
            let q = farsite_game_proto::FindGameQuery {
                query: query.clone(),
                ui_only: *ui_only,
                ..Default::default()
            };
            let count = find_targets(snap, &q).map(|h| h.len()).unwrap_or(0);
            (
                count > 0,
                format!("exists('{query}') -> {count}"),
                Some(json!(count)),
            )
        }
        GameAssertOp::UiAuditClean => {
            let report = audit_ui(snap);
            (
                report.passed,
                format!("ui audit issues={}", report.issues.len()),
                Some(json!(report.issues.len())),
            )
        }
        GameAssertOp::WiringHealthy => {
            let report = audit_wiring(snap, session.last_input_diff.as_ref(), session.had_input);
            (
                report.healthy,
                format!("wiring issues={}", report.issues.len()),
                Some(json!(report.issues.len())),
            )
        }
        GameAssertOp::FpsMin { min_fps } => {
            let fps = snap.telemetry.perf.fps;
            let ok = fps.is_some_and(|v| v >= *min_fps);
            (ok, format!("fps >= {min_fps}"), json!(fps).into())
        }
        GameAssertOp::VramMax { max_mb } => {
            let vram = snap.telemetry.perf.vram_mb;
            let ok = vram.is_some_and(|v| v <= *max_mb);
            (ok, format!("vram_mb <= {max_mb}"), json!(vram).into())
        }
        GameAssertOp::FrameTimeP95 { max_ms } => {
            let p95 = snap.telemetry.perf.frame_time_p95_ms;
            let ok = p95.is_some_and(|v| v <= *max_ms);
            (
                ok,
                format!("frame_time_p95_ms <= {max_ms}"),
                json!(p95).into(),
            )
        }
        GameAssertOp::HitchRate {
            max_pct,
            threshold_ms,
        } => {
            let total = session.frame_times_ms.len();
            if total == 0 {
                (
                    false,
                    format!("hitch_rate <= {max_pct}% (threshold {threshold_ms}ms, 0 samples)"),
                    Some(json!(null)),
                )
            } else {
                let hitches = session
                    .frame_times_ms
                    .iter()
                    .filter(|&&ms| ms > *threshold_ms)
                    .count();
                let pct = (hitches as f32 / total as f32) * 100.0;
                (
                    pct <= *max_pct,
                    format!(
                        "hitch_rate={pct:.2}% <= {max_pct}% ({hitches}/{total} > {threshold_ms}ms)"
                    ),
                    Some(json!({
                        "hitch_pct": pct,
                        "hitches": hitches,
                        "samples": total,
                        "threshold_ms": threshold_ms,
                    })),
                )
            }
        }
        GameAssertOp::MemGrowth {
            max_mb,
            max_mb_per_min,
        } => {
            if session.memory_samples_mb.len() < 2 {
                let single = session.memory_samples_mb.front().map(|(_, m)| *m);
                (
                    single.is_some(),
                    format!(
                        "mem_growth <= {max_mb}MB ({} sample(s); need >=2 for slope)",
                        session.memory_samples_mb.len()
                    ),
                    Some(json!({
                        "samples": session.memory_samples_mb.len(),
                        "delta_mb": 0.0,
                        "slope_mb_per_min": null,
                    })),
                )
            } else {
                let (t0, m0) = session.memory_samples_mb.front().copied().unwrap();
                let (t1, m1) = session.memory_samples_mb.back().copied().unwrap();
                let delta_mb = (m1 - m0).max(0.0);
                let dt_min = ((t1 - t0) / 60.0).max(1e-6);
                let slope = delta_mb / dt_min as f32;
                let ok_delta = delta_mb <= *max_mb;
                let ok_slope = max_mb_per_min.is_none_or(|lim| slope <= lim);
                (
                    ok_delta && ok_slope,
                    format!(
                        "mem_growth delta={delta_mb:.2}MB <= {max_mb:.2}MB, slope={slope:.2}MB/min"
                    ),
                    Some(json!({
                        "samples": session.memory_samples_mb.len(),
                        "start_mb": m0,
                        "end_mb": m1,
                        "delta_mb": delta_mb,
                        "slope_mb_per_min": slope,
                    })),
                )
            }
        }
        GameAssertOp::DiffShot { .. } | GameAssertOp::Audio { .. } | GameAssertOp::Pixel { .. } => {
            unreachable!()
        }
    };
    let passed = if negate { !raw_passed } else { raw_passed };
    let report = GameAssertReport {
        passed,
        detail,
        actual,
    };
    GameIpcResponse::Json {
        value: serde_json::to_value(&report).unwrap_or_default(),
    }
}

pub(super) async fn handle_probe(
    session: &mut GameSession,
    providers: &CoreProviders,
    op: &GameProbeOp,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    if let GameProbeOp::Refs { refs, .. } = op {
        for r in refs {
            if !r.matches_snapshot(&session.snapshot) {
                return stale_resp(*r);
            }
        }
    }
    let prev_epoch = session.snapshot.scene_epoch;
    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
        return GameIpcResponse::Error { diagnostic };
    }
    match op {
        GameProbeOp::Pixel { x, y } => {
            let frame = match capture_rendered_frame(session, providers).await {
                Ok(f) => f,
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            };
            match sample_pixel_rgba(&frame, *x, *y) {
                Some([r, g, b, a]) => GameIpcResponse::Json {
                    value: json!({
                        "x": x,
                        "y": y,
                        "width": frame.width,
                        "height": frame.height,
                        "rgba": [r, g, b, a],
                        "hex": format!("#{r:02x}{g:02x}{b:02x}{a:02x}"),
                    }),
                },
                None => err_resp(
                    DiagnosticCode::InvalidQuery,
                    format!(
                        "pixel ({x}, {y}) is out of bounds for {}x{} frame",
                        frame.width, frame.height
                    ),
                ),
            }
        }
        GameProbeOp::Point { x, y } => {
            let ui_hits: Vec<Value> = session
                .snapshot
                .ui
                .iter()
                .filter(|u| {
                    u.rect.is_some_and(|r| {
                        *x >= r.x && *x <= r.x + r.width && *y >= r.y && *y <= r.y + r.height
                    })
                })
                .map(|u| {
                    json!({
                        "ref": session.snapshot.entity_ref(u.id),
                        "domain": "ui",
                        "role": u.role,
                        "name": u.name,
                    })
                })
                .collect();
            let world_hits: Vec<Value> = match session.adapter.raycast(*x, *y).await {
                Ok(AdapterDispatch::Handled(hits)) => hits
                    .into_iter()
                    .map(|h| {
                        json!({
                            "ref": session.snapshot.entity_ref(h.entity_id),
                            "domain": "world",
                            "name": h.name,
                            "distance": h.distance,
                        })
                    })
                    .collect(),
                _ => Vec::new(),
            };
            GameIpcResponse::Json {
                value: json!({ "point": [x, y], "ui": ui_hits, "world": world_hits }),
            }
        }
        GameProbeOp::Refs {
            refs,
            padding,
            out,
            base64,
        } => {
            let Ok(frame) = capture_rendered_frame(session, providers).await else {
                return err_resp(
                    DiagnosticCode::Unsupported,
                    "no frame source available for probe micro-crops",
                );
            };
            let mut targets = Vec::new();
            for r in refs {
                if session.snapshot.scene_epoch != prev_epoch {
                    return stale_resp(*r);
                }
                let rect = session
                    .snapshot
                    .ui
                    .iter()
                    .find(|u| u.id == r.entity_id)
                    .and_then(|u| u.rect)
                    .or_else(|| {
                        session
                            .snapshot
                            .entities
                            .iter()
                            .find(|e| e.id == r.entity_id)
                            .and_then(|e| e.screen_rect)
                    });
                if let Some(rect) = rect {
                    targets.push((r.to_string(), rect));
                }
            }
            let strip = match compose_probe_strip(&frame, &targets, *padding) {
                Ok(s) => s,
                Err(e) => return err_resp(DiagnosticCode::InvalidQuery, e.to_string()),
            };
            let encoded =
                match optimize_frame(&strip, farsite_game_proto::ShotFormat::Png, 85, None, None) {
                    Ok(opt) => opt,
                    Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
                };
            let out_path = if let Some(path) = out {
                let p = resolve_path(caller_cwd, path);
                if let Err(e) = farsite_core::write_owner_only_file(&p, &encoded.bytes, false) {
                    return err_resp(
                        DiagnosticCode::EngineError,
                        format!("write probe strip: {e}"),
                    );
                }
                Some(farsite_core::format_display_path(&p))
            } else {
                None
            };
            GameIpcResponse::Json {
                value: json!({
                    "count": targets.len(),
                    "width": encoded.width,
                    "height": encoded.height,
                    "out": out_path,
                    "base64": base64.then(|| encoded.to_base64()),
                }),
            }
        }
    }
}
