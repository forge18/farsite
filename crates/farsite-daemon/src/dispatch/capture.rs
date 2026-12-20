//! Unified cross-engine screenshots, query bundles, PDF export, and pixel diffs.

use super::{diag, inspect::eval_in_target_frame};
use crate::capture::{VideoRecorder, encode_query_shot, encode_shot_frame};
use crate::engine_tab::EngineTab;
use crate::session_state::Session;
use farsite_paint::{RasterTransform, decode_image_to_frame, diff_frames_scaled, mask_frame_rects_scaled, optimize_frame};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, IpcCommand, IpcRequest, IpcResponse, MediaOp, Rect, ShotFormat, ShotOptions,
    SnapshotRef, VideoOp,
};
use farsite_scan::synthesize_api_actions_from_exchanges;
use farsite_semantic::SemanticOptions;
use serde_json::{Value, json};

pub(super) async fn dispatch_capture_cmd(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    sem_opts: SemanticOptions,
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Media { op } => Some(dispatch_media(session, engine, op, req.options.frame, sem_opts).await),
        IpcCommand::Pdf(pdf_opts) => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let eng = tab.engine_name();
            Some(match tab.print_pdf(pdf_opts).await {
                Ok(bytes) => {
                    let norm = farsite_proto::normalize_os_path(&pdf_opts.path);
                    if let Some(parent) = norm.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    match std::fs::write(&norm, &bytes) {
                        Ok(()) => IpcResponse::Json {
                            value: json!({
                                "path": farsite_proto::format_display_path(&norm),
                                "bytes": bytes.len(),
                                "engine": eng,
                            }),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::Detached, e.to_string()),
                        },
                    }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        IpcCommand::DiffShot {
            baseline,
            threshold,
            out,
            base64,
            mask,
        } => {
            let norm_base = farsite_proto::normalize_os_path(baseline);
            let base_bytes = match std::fs::read(&norm_base) {
                Ok(b) => b,
                Err(e) => {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(
                            DiagnosticCode::Detached,
                            format!("failed to read baseline '{}': {e}", norm_base.display()),
                        ),
                    });
                }
            };
            let mut base_frame = match decode_image_to_frame(&base_bytes) {
                Ok(f) => f,
                Err(e) => {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::Detached, e.to_string()),
                    });
                }
            };
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                return Some(IpcResponse::Error { diagnostic });
            }
            let mut cur_frame = match tab.capture_frame(false, None).await {
                Ok(f) => f,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            if !mask.is_empty() {
                let mut mask_rects = Vec::with_capacity(mask.len());
                for target in mask {
                    if !target.matches_snapshot(&snap) { return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::StaleRef, format!("stale diff mask ref {target}")) }); }
                    let Some(rect) = snap.nodes.iter().find(|n| n.id == target.node_id).and_then(|n| n.rect) else { return Some(IpcResponse::Error { diagnostic: diag(DiagnosticCode::StaleRef, format!("diff mask ref {target} not found")) }); };
                    mask_rects.push(rect);
                }
                let base_transform = RasterTransform::for_capture(&base_frame, snap.viewport.0 as f32, 0.0, 0.0);
                let curr_transform = RasterTransform::for_capture(&cur_frame, snap.viewport.0 as f32, 0.0, 0.0);
                mask_frame_rects_scaled(&mut base_frame, &mask_rects, base_transform);
                mask_frame_rects_scaled(&mut cur_frame, &mask_rects, curr_transform);
            }
            let layout_nodes: Vec<(SnapshotRef, Rect)> = snap
                .nodes
                .iter()
                .filter_map(|n| n.rect.map(|r| (snap.node_ref(n.id), r)))
                .collect();
            let (report, diff_img) =
                match diff_frames_scaled(&base_frame, &cur_frame, *threshold, &layout_nodes, RasterTransform::for_capture(&cur_frame, snap.viewport.0 as f32, 0.0, 0.0)) {
                    Ok(pair) => pair,
                    Err(e) => {
                        return Some(IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::Detached, e.to_string()),
                        });
                    }
                };
            let encoded = match optimize_frame(&diff_img, ShotFormat::Png, 85, None, None) {
                Ok(o) => o,
                Err(e) => {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::Detached, e.to_string()),
                    });
                }
            };
            let saved_path = if let Some(p) = out {
                let norm = farsite_proto::normalize_os_path(p);
                if let Some(parent) = norm.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::write(&norm, &encoded.bytes) {
                    return Some(IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::Detached, e.to_string()),
                    });
                }
                Some(farsite_proto::format_display_path(&norm))
            } else {
                None
            };
            let data_uri = if *base64 {
                use base64::Engine as _;
                Some(format!(
                    "data:image/png;base64,{}",
                    base64::engine::general_purpose::STANDARD.encode(&encoded.bytes)
                ))
            } else {
                None
            };
            let mut val = serde_json::to_value(&report).unwrap_or_else(|_| json!({}));
            if let Some(obj) = val.as_object_mut() {
                if let Some(p) = saved_path {
                    obj.insert("path".into(), json!(p));
                }
                if let Some(uri) = data_uri {
                    obj.insert("data_uri".into(), json!(uri));
                }
            }
            if let Some(obj) = val.as_object_mut() { obj.insert("masked_count".into(), json!(mask.len())); }
            Some(IpcResponse::Json { value: val })
        }
        IpcCommand::Probe(op) => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.probe(op).await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        _ => None,
    }
}

fn can_passthrough_chrome_png(tab: &EngineTab<'_>, opts: &ShotOptions) -> bool {
    matches!(tab, EngineTab::Chrome(_))
        && opts.format == ShotFormat::Png
        && !opts.filmstrip
        && !opts.annotate
        && opts.mask.is_empty()
        && opts.target_ref.is_none()
        && opts.clip.is_none()
        && !opts.full_page
        && !opts.disable_animations
        && !opts.omit_background
        && opts.max_width.is_none()
        && !opts.base64
}

pub(super) async fn dispatch_shot(
    session: &mut Session,
    engine: EngineKind,
    opts: &ShotOptions,
) -> IpcResponse {
    let session_name = session.id.clone();
    let mut tab = match EngineTab::from_session(session, engine) {
        Ok(t) => t,
        Err(d) => return IpcResponse::Error { diagnostic: d },
    };
    let eng = tab.engine_name();
    let (optimized, annotated_count, frame_count, tab_id, generation) =
        if can_passthrough_chrome_png(&tab, opts)
            && let EngineTab::Chrome(chrome) = &tab
        {
            match chrome.capture_encoded_png().await {
                Ok((bytes, width, height)) => {
                    let len = bytes.len();
                    (
                        farsite_paint::OptimizedImage {
                            bytes,
                            mime: "image/png".to_string(),
                            format: ShotFormat::Png,
                            width,
                            height,
                            original_bytes: len,
                            encoded_bytes: len,
                        },
                        0,
                        1,
                        chrome.id,
                        chrome.generation(),
                    )
                }
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::Detached, e.to_string()),
                    };
                }
            }
        } else {
            let shot = match tab.capture_shot(opts).await {
                Ok(s) => s,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let optimized = match encode_shot_frame(&shot, opts) {
                Ok(o) => o,
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag(
                            DiagnosticCode::Detached,
                            format!("image encode failed: {e}"),
                        ),
                    };
                }
            };
            (
                optimized,
                shot.annotated_count,
                shot.frame_count,
                shot.tab_id,
                shot.generation,
            )
        };
    let ext = match optimized.format {
        ShotFormat::Png => "png",
        ShotFormat::Jpeg => "jpg",
        ShotFormat::Webp => "webp",
    };
    let saved_path = if opts.out.is_some() || (!opts.base64 && !opts.stdout) {
        let out_path = opts
            .out
            .as_deref()
            .map(farsite_proto::normalize_os_path)
            .unwrap_or_else(|| {
                std::env::temp_dir().join(format!(
                    "farsite-{eng}-{session_name}-t{tab_id}-g{generation}.{ext}"
                ))
            });
        if let Some(parent) = out_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(&out_path, &optimized.bytes) {
            return IpcResponse::Error {
                diagnostic: diag(
                    DiagnosticCode::Detached,
                    format!("write screenshot failed: {e}"),
                ),
            };
        }
        Some(farsite_proto::format_display_path(&out_path))
    } else {
        None
    };
    let mut payload = json!({
        "engine": eng,
        "width": optimized.width,
        "height": optimized.height,
        "format": optimized.format,
        "mime": optimized.mime,
        "bytes": optimized.encoded_bytes,
        "annotated_targets": annotated_count,
        "filmstrip": opts.filmstrip,
        "frame_count": frame_count,
    });
    if let Some(p) = saved_path {
        payload["path"] = Value::String(p);
    }
    if opts.base64 || opts.stdout {
        payload["base64"] = Value::String(optimized.to_base64());
        payload["data_uri"] = Value::String(optimized.to_data_uri());
    }
    IpcResponse::Json { value: payload }
}

pub(super) async fn dispatch_query(
    session: &mut Session,
    engine: EngineKind,
    include: &[String],
    sem_opts: SemanticOptions,
) -> IpcResponse {
    let mut result = serde_json::Map::new();
    let slices: Vec<String> = if include.is_empty() {
        vec!["map".to_string()]
    } else {
        include.to_vec()
    };

    let sid = session.id.clone();
    let est_mem = session.estimated_mem_bytes();
    if let Ok(mut tab) = EngineTab::from_session(session, engine) {
        let eng = tab.engine_name();
        if slices.iter().any(|slice| matches!(slice.trim().to_ascii_lowercase().as_str(), "map" | "health" | "tree"))
            && let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await
        {
            return IpcResponse::Error { diagnostic };
        }
        for slice in slices {
            let s = slice.trim().to_ascii_lowercase();
            match s.as_str() {
                "map" => {
                    result.insert(
                        "map".into(),
                        serde_json::to_value(tab.graph().region_map()).unwrap_or_default(),
                    );
                }
                "health" => {
                    result.insert(
                        "health".into(),
                        serde_json::to_value(tab.graph().page_health()).unwrap_or_default(),
                    );
                }
                "tree" => {
                    let snap = tab.snapshot();
                    let snap = if sem_opts.mask_untrusted {
                        super::inspect::masked_snapshot(snap, sem_opts)
                    } else {
                        snap
                    };
                    result.insert("tree".into(), serde_json::to_value(snap).unwrap_or_default());
                }
                "net" | "net:failed" => {
                    let entries = tab.network_history_json(s == "net:failed").await;
                    result.insert(s, Value::Array(entries));
                }
                "console" | "console:error" => {
                    let diag_val = tab.diagnostics().await;
                    let logs: Vec<Value> = diag_val["console"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|c| s == "console" || c["level"] == "error")
                        .collect();
                    result.insert(s, Value::Array(logs));
                }
                "storage" => {
                    if let Ok(st) = tab.export_storage_state_json().await {
                        let cookies_len = st["cookies"].as_array().map(Vec::len);
                        let mut obj = json!({
                            "local": st["local_storage"],
                            "session": st["session_storage"],
                        });
                        if let Some(n) = cookies_len {
                            obj["cookies"] = json!(n);
                        }
                        result.insert("storage".into(), obj);
                    }
                }
                "perf" => {
                    result.insert("perf".into(), tab.perf_metrics(&sid, est_mem));
                }
                "vitals" => {
                    if let Ok(v) = tab.vitals().await {
                        result.insert("vitals".into(), v);
                    }
                }
                "api" => {
                    let base_url = tab.url();
                    let inline = tab.inline_scripts().await;
                    let apis = {
                        let exs = tab.captured_api_exchanges().await;
                        synthesize_api_actions_from_exchanges(&base_url, &inline, &exs)
                    };
                    result.insert("api".into(), serde_json::to_value(apis).unwrap_or_default());
                }
                "frames" => {
                    let snap = tab.snapshot();
                    result.insert(
                        "frames".into(),
                        serde_json::to_value(snap.frames).unwrap_or_default(),
                    );
                }
                "shot" => {
                    if let Ok(frame) = tab.capture_frame(false, None).await
                        && let Ok(shot_val) = encode_query_shot(eng, &frame)
                    {
                        result.insert("shot".into(), shot_val);
                    }
                }
                other => {
                    result.insert(
                        other.to_string(),
                        json!({ "error": format!("unknown slice '{other}'") }),
                    );
                }
            }
        }
    }
    IpcResponse::Json {
        value: Value::Object(result),
    }
}

async fn dispatch_media(
    session: &mut Session,
    engine: EngineKind,
    op: &MediaOp,
    frame: Option<u64>,
    sem_opts: SemanticOptions,
) -> IpcResponse {
    let mut tab = match EngineTab::from_session(session, engine) {
        Ok(tab) => tab,
        Err(diagnostic) => return IpcResponse::Error { diagnostic },
    };
    match media_value(&mut tab, op, frame, sem_opts).await {
        Ok(value) => IpcResponse::Json { value },
        Err(diagnostic) => IpcResponse::Error { diagnostic },
    }
}

async fn media_value(
    tab: &mut EngineTab<'_>,
    op: &MediaOp,
    frame: Option<u64>,
    sem_opts: SemanticOptions,
) -> Result<Value, ActionDiagnostic> {
    let target = match op {
        MediaOp::List => {
            tab.refresh_snapshot_checked(sem_opts).await?;
            let snapshot = tab.snapshot();
            let frames = if let Some(frame) = frame {
                vec![frame]
            } else {
                std::iter::once(0).chain(snapshot.frames.iter()
                    .map(|frame| frame.frame_id).filter(|id| *id != 0)).collect()
            };
            let mut media = Vec::new();
            for frame in frames {
                let raw = eval_in_target_frame(tab, frame, "globalThis.__farsiteMediaInspect()").await?;
                let items: Vec<Value> = serde_json::from_str(&raw)
                    .map_err(|error| diag(DiagnosticCode::Detached, error.to_string()))?;
                for mut item in items {
                    let local = item["ref_id"].as_u64().ok_or_else(|| {
                        diag(DiagnosticCode::Detached, "media element has no local ID")
                    })?;
                    item["ref"] = json!(snapshot.node_ref(frame * farsite_runtime::FRAME_ID_STRIDE + local));
                    item["frame_id"] = json!(frame);
                    media.push(item);
                }
            }
            return Ok(json!({ "media": media }));
        }
        MediaOp::Play { target } | MediaOp::Pause { target }
        | MediaOp::Seek { target, .. } | MediaOp::Mute { target, .. }
        | MediaOp::Volume { target, .. } | MediaOp::Rate { target, .. } => *target,
    };
    let snapshot = tab.snapshot();
    if !target.matches_snapshot(&snapshot) {
        return Err(diag(DiagnosticCode::StaleRef, format!("stale media target {target}")));
    }
    let (frame, local) = farsite_runtime::split_frame_node_id(target.node_id);
    let expression = format!("(async () => await globalThis.__farsiteMediaControl({local}, {}))()", json!(op));
    let raw = eval_in_target_frame(tab, frame, &expression).await?;
    let mut value: Value = serde_json::from_str(&raw)
        .map_err(|error| diag(DiagnosticCode::Detached, error.to_string()))?;
    if value["ok"] != true {
        return Err(diag(DiagnosticCode::Detached, value["error"].as_str().unwrap_or("media control failed")));
    }
    value["ref"] = json!(target);
    value["frame_id"] = json!(frame);
    Ok(value)
}

/// Drive a recorder owned by the session lifecycle. Keep a failed stop retryable.
pub async fn dispatch_video(
    session: &mut Session,
    engine: EngineKind,
    op: &VideoOp,
    recorder: &mut Option<VideoRecorder>,
) -> IpcResponse {
    let result = match op {
        VideoOp::Start { path, mask } => {
            if recorder.is_some() {
                return IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::BlockedByGuardrail, "video recording already exists; stop it first"),
                };
            }
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            match tab.video_start(path, mask).await {
                Ok(started) => {
                    let status = started.status();
                    *recorder = Some(started);
                    Ok(status)
                }
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            }
        }
        VideoOp::Status => Ok(recorder.as_ref().map_or_else(
            || json!({"recording": false}),
            VideoRecorder::status,
        )),
        VideoOp::Stop => {
            let Some(active) = recorder.as_mut() else {
                return IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::Detached, "no video recording to stop"),
                };
            };
            let _ = sample_video(session, active).await;
            match active.stop().await {
                Ok(mut value) => {
                    *recorder = None;
                    value["recording"] = json!(false);
                    Ok(value)
                }
                Err(error) => Err(error),
            }
        }
    };
    match result {
        Ok(value) => IpcResponse::Json { value },
        Err(error) => IpcResponse::Error { diagnostic: diag(DiagnosticCode::Detached, error) },
    }
}

/// Sample a recording's original tab even if the user has switched tabs.
pub async fn sample_video(
    session: &mut Session,
    recorder: &mut VideoRecorder,
) -> Result<(), ActionDiagnostic> {
    if !recorder.sample_due() {
        return Ok(());
    }
    let tab = match recorder.engine {
        EngineKind::Chrome => session.chrome_tabs.get_mut(&recorder.tab_id).map(EngineTab::Chrome),
        EngineKind::Firefox => session.firefox_tabs.get_mut(&recorder.tab_id).map(EngineTab::Firefox),
        EngineKind::Webkit => session.webkit_tabs.get_mut(&recorder.tab_id).map(EngineTab::WebKit),
    };
    if let Some(mut tab) = tab {
        tab.video_sample(recorder).await?;
    }
    Ok(())
}
