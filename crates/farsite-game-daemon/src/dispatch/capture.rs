//! Visual capture (`shot`, `filmstrip`, `diff-shot`) and frame encoding helpers.

use super::{err_resp, resolve_path, stale_resp};
use crate::providers::CoreProviders;
use crate::session::GameSession;
use farsite_core::normalize_os_path;
use farsite_game_adapter::{AdapterDispatch, FrameCapture};
use farsite_game_proto::{DiagnosticCode, EntityRef, GameDiagnostic, GameIpcResponse, Rect};
use farsite_game_visual::{
    FilmstripConfig, FilmstripSession, LabelTarget, RenderedFrame, VisualDiffMode,
    annotate_frame_labels, crop_frame, decode_image_to_frame, diff_baseline_masked,
    optimize_frame, render_keyframe_strip,
};
use serde_json::json;

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_shot(
    session: &mut GameSession,
    providers: &CoreProviders,
    annotate: bool,
    target: Option<EntityRef>,
    format: farsite_game_proto::ShotFormat,
    out: Option<&str>,
    base64: bool,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    let crop_rect = if let Some(t) = target {
        if !t.matches_snapshot(&session.snapshot) {
            return stale_resp(t);
        }
        let rect = session
            .snapshot
            .ui
            .iter()
            .find(|u| u.id == t.entity_id)
            .and_then(|u| u.rect)
            .or_else(|| {
                session
                    .snapshot
                    .entities
                    .iter()
                    .find(|e| e.id == t.entity_id)
                    .and_then(|e| e.screen_rect)
            });
        let Some(r) = rect else {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("target {t} has no screen rect for shot --ref"),
            );
        };
        Some(r)
    } else {
        None
    };

    let mut frame = match capture_rendered_frame(session, providers).await {
        Ok(f) => f,
        Err(diag) => return GameIpcResponse::Error { diagnostic: diag },
    };
    if annotate {
        let mut labels: Vec<LabelTarget> = session
            .snapshot
            .ui
            .iter()
            .filter_map(|u| {
                u.rect.map(|rect| LabelTarget {
                    label: session.snapshot.entity_ref(u.id).to_string(),
                    rect,
                    occluded: false,
                })
            })
            .collect();
        for e in &session.snapshot.entities {
            if let Some(rect) = e.screen_rect {
                labels.push(LabelTarget {
                    label: session.snapshot.entity_ref(e.id).to_string(),
                    rect,
                    occluded: !e.in_frustum,
                });
            }
        }
        annotate_frame_labels(&mut frame, &labels);
    }
    if let Some(rect) = crop_rect {
        frame = match crop_frame(&frame, rect) {
            Ok(cropped) => cropped,
            Err(e) => return err_resp(DiagnosticCode::InvalidQuery, e.to_string()),
        };
    }
    let opt = match optimize_frame(&frame, format, 82, None, None) {
        Ok(o) => o,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    let out_path = if let Some(raw) = out {
        let p = resolve_path(caller_cwd, raw);
        if let Err(e) = farsite_core::write_owner_only_file(&p, &opt.bytes, false) {
            return err_resp(DiagnosticCode::EngineError, format!("write shot: {e}"));
        }
        Some(farsite_core::format_display_path(&p))
    } else {
        None
    };
    GameIpcResponse::Json {
        value: json!({
            "width": opt.width,
            "height": opt.height,
            "bytes": opt.encoded_bytes,
            "mime": opt.mime,
            "out": out_path,
            "base64": base64.then(|| opt.to_base64()),
        }),
    }
}

pub(super) async fn handle_filmstrip(
    session: &mut GameSession,
    providers: &CoreProviders,
    opts: &farsite_game_proto::FilmstripOptions,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    if let Some(target) = opts.target
        && !target.matches_snapshot(&session.snapshot)
    {
        return stale_resp(target);
    }
    let prev_epoch = session.snapshot.scene_epoch;
    if let Err(diagnostic) = session.refresh_snapshot(providers).await {
        return GameIpcResponse::Error { diagnostic };
    }
    let roi = if let Some(target) = opts.target {
        if session.snapshot.scene_epoch != prev_epoch {
            return stale_resp(target);
        }
        session
            .snapshot
            .ui
            .iter()
            .find(|u| u.id == target.entity_id)
            .and_then(|u| u.rect)
            .or_else(|| {
                session
                    .snapshot
                    .entities
                    .iter()
                    .find(|e| e.id == target.entity_id)
                    .and_then(|e| e.screen_rect)
            })
    } else {
        opts.roi
    };
    let mut layout = Vec::new();
    for u in &session.snapshot.ui {
        if let Some(r) = u.rect {
            layout.push((session.snapshot.entity_ref(u.id), r));
        }
    }
    for e in &session.snapshot.entities {
        if let Some(r) = e.screen_rect {
            layout.push((session.snapshot.entity_ref(e.id), r));
        }
    }
    let cfg = FilmstripConfig {
        roi,
        ..FilmstripConfig::default()
    };

    let count = opts.frames.unwrap_or(5).clamp(2, 60) as usize;
    let intervals = (count.saturating_sub(1)).max(1) as u64;
    let step_ms = if opts.duration_ms == 0 {
        0
    } else {
        (opts.duration_ms / intervals).max(16)
    };
    let start = tokio::time::Instant::now();
    let mut fs_session: Option<FilmstripSession> = None;

    for i in 0..count {
        if i > 0 && step_ms > 0 {
            let target_time = start + std::time::Duration::from_millis(i as u64 * step_ms);
            tokio::time::sleep_until(target_time).await;
        }
        let ts_ms = if step_ms == 0 {
            (i as u64) * 16
        } else {
            start.elapsed().as_millis() as u64
        };
        match push_live_frame_to_filmstrip(
            session,
            providers,
            &mut fs_session,
            &cfg,
            &layout,
            ts_ms,
        )
        .await
        {
            Ok(()) => {}
            Err(diag) => return GameIpcResponse::Error { diagnostic: diag },
        }
    }

    let Some(fs) = fs_session else {
        return err_resp(
            DiagnosticCode::EngineError,
            "no frames captured for filmstrip",
        );
    };
    let mut out = match fs.finish() {
        Ok(o) => o,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    if let Some(ref strip_path) = opts.strip_out {
        let strip = match render_keyframe_strip(&out.retained_frames, 320) {
            Ok(s) => s,
            Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
        };
        let encoded =
            match optimize_frame(&strip, farsite_game_proto::ShotFormat::Png, 85, None, None) {
                Ok(enc) => enc,
                Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
            };
        let p = resolve_path(caller_cwd, strip_path);
        if let Err(e) = farsite_core::write_owner_only_file(&p, &encoded.bytes, false) {
            return err_resp(DiagnosticCode::EngineError, format!("write strip: {e}"));
        }
        out.report.strip_path = Some(farsite_core::format_display_path(&p));
    }
    GameIpcResponse::Json {
        value: serde_json::to_value(&out.report).unwrap_or_default(),
    }
}

pub(super) async fn push_live_frame_to_filmstrip(
    session: &mut GameSession,
    providers: &CoreProviders,
    fs_session: &mut Option<FilmstripSession>,
    cfg: &FilmstripConfig,
    layout: &[(EntityRef, farsite_core::Rect)],
    ts_ms: u64,
) -> Result<(), GameDiagnostic> {
    // Fast path: when using OS compositor capture and a native GPU handle is available
    // (macOS IOSurface / Linux dma-buf / Windows WGC), stream its strided buffer directly
    // into `FilmstripSession` so steady-state frames never allocate a CPU RGBA copy.
    if session.adapter.capabilities().renderer == farsite_game_proto::CapabilitySource::CoreDefault
        && let (Some(compositor), Some(pid)) = (&providers.compositor, session.target_pid())
        && let Ok(Some(gpu_handle)) = compositor.capture_window_gpu_handle(pid)
    {
        let pushed = gpu_handle.with_locked_strided_rgba(|slice, w, h, bpr| {
            let s = fs_session
                .get_or_insert_with(|| FilmstripSession::new(w, h, cfg.clone(), layout.to_vec()));
            s.push_strided_rgba(ts_ms, slice, bpr)
                .map_err(|e| e.to_string())
        });
        gpu_handle.release();
        if pushed.is_ok() {
            return Ok(());
        }
    }

    let frame = capture_rendered_frame(session, providers).await?;
    let s = fs_session.get_or_insert_with(|| {
        FilmstripSession::new(frame.width, frame.height, cfg.clone(), layout.to_vec())
    });
    s.push_rgba(ts_ms, frame.width, &frame.rgba)
        .map_err(|e| GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: e.to_string(),
            target: None,
        })
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn handle_diff_shot(
    session: &mut GameSession,
    providers: &CoreProviders,
    baseline_path: &str,
    crisp_ui: bool,
    threshold: f64,
    masks: &[Rect],
    out: Option<&str>,
    base64: bool,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    let base_bytes = match std::fs::read(resolve_path(caller_cwd, baseline_path)) {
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
    let mode = if crisp_ui {
        VisualDiffMode::Crisp2dUi
    } else {
        VisualDiffMode::Perceptual3d
    };
    let (report, highlight) = match diff_baseline_masked(&expected, &actual, mode, threshold, masks)
    {
        Ok(r) => r,
        Err(e) => return err_resp(DiagnosticCode::EngineError, e.to_string()),
    };
    let mut out_path = None;
    let mut b64 = None;
    if let Some(hl) = highlight
        && (out.is_some() || base64)
        && let Ok(enc) = optimize_frame(&hl, farsite_game_proto::ShotFormat::Png, 85, None, None)
    {
        if let Some(raw) = out {
            let p = resolve_path(caller_cwd, raw);
            if let Err(e) = farsite_core::write_owner_only_file(&p, &enc.bytes, false) {
                return err_resp(DiagnosticCode::EngineError, format!("write diff: {e}"));
            }
            out_path = Some(farsite_core::format_display_path(&p));
        }
        if base64 {
            b64 = Some(enc.to_base64());
        }
    }
    GameIpcResponse::Json {
        value: json!({
            "passed": report.matched,
            "matched": report.matched,
            "mode": report.mode,
            "dissimilarity": report.dissimilarity,
            "changed_pct": report.changed_pct,
            "diff_boxes": report.diff_boxes,
            "out": out_path,
            "base64": b64,
        }),
    }
}

pub(super) async fn capture_rendered_frame(
    session: &mut GameSession,
    providers: &CoreProviders,
) -> Result<RenderedFrame, GameDiagnostic> {
    match session.adapter.capture_frame().await? {
        AdapterDispatch::Handled(FrameCapture::Rgba {
            width,
            height,
            bytes,
        }) => Ok(RenderedFrame {
            width,
            height,
            rgba: bytes,
        }),
        AdapterDispatch::Handled(FrameCapture::External(
            farsite_game_proto::PluginFramePayload::FilePath { path, .. },
        )) => {
            let bytes = std::fs::read(normalize_os_path(&path)).map_err(|e| GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: format!("read frame file {path}: {e}"),
                target: None,
            })?;
            decode_image_to_frame(&bytes).map_err(|e| GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: e.to_string(),
                target: None,
            })
        }
        AdapterDispatch::Handled(FrameCapture::External(
            farsite_game_proto::PluginFramePayload::SharedMemory {
                name,
                width,
                height,
                byte_len,
            },
        )) => {
            let expected = (width as usize)
                .checked_mul(height as usize)
                .and_then(|px| px.checked_mul(4))
                .ok_or_else(|| GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!("invalid shm frame dimensions {width}x{height}"),
                    target: None,
                })?;
            if expected == 0 || byte_len < expected {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!(
                        "invalid shm byte_len {byte_len} for {width}x{height} RGBA (need {expected})"
                    ),
                    target: None,
                });
            }
            let bytes = std::fs::read(normalize_os_path(&name)).map_err(|e| GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: format!("read shared-memory frame {name}: {e}"),
                target: None,
            })?;
            if bytes.len() < expected {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: format!("truncated shm frame {name}: {} < {expected}", bytes.len()),
                    target: None,
                });
            }
            Ok(RenderedFrame {
                width,
                height,
                rgba: bytes[..expected].to_vec(),
            })
        }
        AdapterDispatch::Handled(FrameCapture::External(
            farsite_game_proto::PluginFramePayload::GpuHandle { kind, .. },
        )) => Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: format!(
                "raw cross-process GPU handle '{kind}' cannot be dereferenced over JSON-RPC; use SharedMemory or FilePath"
            ),
            target: None,
        }),
        AdapterDispatch::UseCoreDefault => {
            let Some(compositor) = &providers.compositor else {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::Unsupported,
                    message: "no compositor capture provider configured".into(),
                    target: None,
                });
            };
            let Some(pid) = session.target_pid() else {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: "no target PID available for compositor capture".into(),
                    target: None,
                });
            };
            if let Ok(Some(gpu_handle)) = compositor.capture_window_gpu_handle(pid) {
                let res = gpu_handle.read_rgba();
                gpu_handle.release();
                if let Ok(frame) = res {
                    return Ok(frame);
                }
            }
            compositor.capture_window_rgba(pid)
        }
        AdapterDispatch::Unsupported(message) => Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message,
            target: None,
        }),
    }
}


pub(super) fn parse_hex_rgba(raw: &str) -> Option<[u8; 4]> {
    let s = raw.trim().trim_start_matches('#');
    match s.len() {
        6 => Some([
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
            255,
        ]),
        8 => Some([
            u8::from_str_radix(&s[0..2], 16).ok()?,
            u8::from_str_radix(&s[2..4], 16).ok()?,
            u8::from_str_radix(&s[4..6], 16).ok()?,
            u8::from_str_radix(&s[6..8], 16).ok()?,
        ]),
        _ => None,
    }
}

pub(super) fn encode_base64_std(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0];
        let b1 = if chunk.len() > 1 { chunk[1] } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] } else { 0 };
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}
