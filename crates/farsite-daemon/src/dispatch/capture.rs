//! Unified cross-engine screenshots, query bundles, PDF export, and pixel diffs.

use super::diag;
use crate::capture::encode_query_shot;
use crate::engine_tab::EngineTab;
use crate::session_state::Session;
use farsite_paint::{PaintBackend, decode_image_to_frame, diff_frames, optimize_frame};
use farsite_proto::{
    DiagnosticCode, EngineKind, IpcCommand, IpcRequest, IpcResponse, Rect, ShotFormat,
    ShotOptions, SnapshotRef,
};
use farsite_scan::{synthesize_api_actions, synthesize_api_actions_from_exchanges};
use farsite_semantic::SemanticOptions;
use serde_json::{Value, json};

pub(super) async fn dispatch_capture_cmd(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    paint_backend: PaintBackend,
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Pdf(pdf_opts) => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let eng = tab.engine_name();
            Some(match tab.print_pdf(pdf_opts, paint_backend).await {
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
            let base_frame = match decode_image_to_frame(&base_bytes) {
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
            let cur_frame = match tab.capture_frame(paint_backend, false, None).await {
                Ok(f) => f,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            let snap = tab.snapshot();
            let layout_nodes: Vec<(SnapshotRef, Rect)> = snap
                .nodes
                .iter()
                .filter_map(|n| n.rect.map(|r| (SnapshotRef::new(snap.generation, n.id), r)))
                .collect();
            let (report, diff_img) =
                match diff_frames(&base_frame, &cur_frame, *threshold, &layout_nodes) {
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
            Some(IpcResponse::Json { value: val })
        }
        IpcCommand::Probe(op) => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return Some(IpcResponse::Error { diagnostic: d }),
            };
            Some(match tab.probe(op, paint_backend).await {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            })
        }
        _ => None,
    }
}

pub(super) async fn dispatch_shot(
    session: &mut Session,
    engine: EngineKind,
    opts: &ShotOptions,
    paint_backend: PaintBackend,
) -> IpcResponse {
    let session_name = session.id.clone();
    let mut tab = match EngineTab::from_session(session, engine) {
        Ok(t) => t,
        Err(d) => return IpcResponse::Error { diagnostic: d },
    };
    let eng = tab.engine_name();
    let shot = match tab.capture_shot(opts, paint_backend).await {
        Ok(s) => s,
        Err(d) => return IpcResponse::Error { diagnostic: d },
    };
    let max_width = if opts.max_width.is_some() {
        opts.max_width
    } else if opts.base64 {
        Some(1024)
    } else {
        None
    };
    let format = if opts.base64 && opts.format == ShotFormat::Png {
        ShotFormat::Jpeg
    } else {
        opts.format
    };
    let optimized = match optimize_frame(
        &shot.frame,
        format,
        opts.quality,
        max_width,
        shot.crop_rect,
    ) {
        Ok(o) => o,
        Err(e) => {
            return IpcResponse::Error {
                diagnostic: diag(DiagnosticCode::Detached, format!("image encode failed: {e}")),
            };
        }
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
                    "farsite-{eng}-{session_name}-t{}-g{}.{ext}",
                    shot.tab_id, shot.generation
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
        "annotated_targets": shot.annotated_count,
        "filmstrip": opts.filmstrip,
        "frame_count": shot.frame_count,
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
    paint_backend: PaintBackend,
) -> IpcResponse {
    let mut result = serde_json::Map::new();
    let slices: Vec<String> = if include.is_empty() {
        vec!["map".to_string()]
    } else {
        include.to_vec()
    };
    let net = session.net.clone();
    let sid = session.id.clone();
    let est_mem = session.estimated_mem_bytes();
    if let Ok(mut tab) = EngineTab::from_session(session, engine) {
        let eng = tab.engine_name();
        for slice in slices {
            let s = slice.trim().to_ascii_lowercase();
            match s.as_str() {
                "map" => {
                    if sem_opts.mask_untrusted || tab.engine_kind() != EngineKind::Native {
                        tab.refresh_snapshot(sem_opts).await;
                    }
                    result.insert(
                        "map".into(),
                        serde_json::to_value(tab.graph().region_map()).unwrap_or_default(),
                    );
                }
                "health" => {
                    if tab.engine_kind() != EngineKind::Native {
                        tab.refresh_snapshot(sem_opts).await;
                    }
                    result.insert(
                        "health".into(),
                        serde_json::to_value(tab.graph().page_health()).unwrap_or_default(),
                    );
                }
                "net" | "net:failed" => {
                    let entries = tab.network_history_json(&net, s == "net:failed").await;
                    result.insert(s, Value::Array(entries));
                }
                "console" | "console:error" => {
                    let diag_val = tab.diagnostics(&net).await;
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
                    result.insert("perf".into(), tab.perf_metrics(&sid, est_mem, &net));
                }
                "vitals" => {
                    if let Ok(v) = tab.vitals(&net).await {
                        result.insert("vitals".into(), v);
                    }
                }
                "api" => {
                    let base_url = tab.url();
                    let inline = tab.inline_scripts().await;
                    let apis = if tab.engine_kind() == EngineKind::Native {
                        synthesize_api_actions(&base_url, &inline, &net)
                    } else {
                        let exs = tab.captured_api_exchanges(&net).await;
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
                    if let Ok(frame) = tab.capture_frame(paint_backend, false, None).await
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
