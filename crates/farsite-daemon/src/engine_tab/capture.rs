//! Unified cross-engine screenshots, filmstrips, PDF export, vitals, memory, coverage, and WebAuthn.

use super::{EngineTab, ShotCapture, diag};
use crate::assertions::parse_margin_pt;
use crate::capture::{FilmstripSchedule, sample_timed_filmstrip};
use crate::js_shims::webauthn_js_expression;
use crate::page_audit::{MemorySnapshot, grade_vitals};
use crate::resources::current_process_rss_bytes;
use farsite_js::JsEngine;
use farsite_layout::{bounding_rect, elements_at};
use farsite_net::NetClient;
use farsite_paint::{
    AnnotationTarget, PaintBackend, RenderedFrame, annotate_frame, collect_annotation_targets,
    compose_filmstrip, compose_probe_strip, encode_frame_as_pdf_with_options, mask_frame_rects,
    optimize_frame,
};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, FilmstripStart, PdfOptions, ProbeOp, Rect, ShotFormat,
    ShotOptions, SnapshotRef, WebAuthnOp,
};
use serde_json::{Value, json};
use std::time::Duration;

impl<'a> EngineTab<'a> {
    pub async fn capture_frame(
        &mut self,
        paint_backend: PaintBackend,
        full_page: bool,
        clip: Option<Rect>,
    ) -> Result<RenderedFrame, ActionDiagnostic> {
        match self {
            Self::Native(t) => t
                .render_full_frame(paint_backend)
                .map_err(|e| diag(DiagnosticCode::Detached, e)),
            Self::Chrome(t) => t
                .capture_frame(full_page, clip)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .capture_frame(full_page, clip)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .capture_frame()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn capture_inline_frame(
        &mut self,
        paint_backend: PaintBackend,
    ) -> Result<RenderedFrame, String> {
        match self {
            Self::Native(t) => {
                t.js.drain(32);
                t.render_full_frame(paint_backend)
            }
            Self::Chrome(t) => t.capture_frame(false, None).await.map_err(|e| e.to_string()),
            Self::Firefox(t) => t.capture_frame(false, None).await.map_err(|e| e.to_string()),
            Self::WebKit(t) => t.capture_frame().await.map_err(|e| e.to_string()),
        }
    }

    pub async fn capture_shot(
        &mut self,
        opts: &ShotOptions,
        paint_backend: PaintBackend,
    ) -> Result<ShotCapture, ActionDiagnostic> {
        let tab_id = self.tab_id();
        let generation = self.generation();

        if let Self::Native(t) = self {
            if opts.filmstrip {
                let explicit_timing = opts.duration_ms.is_some()
                    || opts.interval_ms.is_some()
                    || !matches!(opts.start, FilmstripStart::DelayMs(0));
                let (strip, count) = if explicit_timing {
                    let schedule = FilmstripSchedule::from_params(
                        opts.start,
                        opts.duration_ms,
                        opts.interval_ms,
                    );
                    let captured = sample_timed_filmstrip(None, schedule, |_| {
                        t.js.drain(32);
                        let res = t.render_full_frame(paint_backend);
                        async move { res }
                    })
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, format!("filmstrip failed: {e}")))?;
                    let n = captured.len();
                    let s = compose_filmstrip(&captured, 320).map_err(|e| {
                        diag(DiagnosticCode::Detached, format!("filmstrip failed: {e}"))
                    })?;
                    (s, n)
                } else {
                    t.record_keyframe_if_changed(paint_backend);
                    let n = t.keyframes.len();
                    let s = compose_filmstrip(&t.keyframes, 320).map_err(|e| {
                        diag(DiagnosticCode::Detached, format!("filmstrip failed: {e}"))
                    })?;
                    (s, n)
                };
                return Ok(ShotCapture {
                    frame: strip,
                    crop_rect: None,
                    annotated_count: 0,
                    generation,
                    frame_count: count,
                    tab_id,
                });
            }
            let mut frame = t
                .render_full_frame_with_height(paint_backend, opts.full_page)
                .map_err(|e| diag(DiagnosticCode::Detached, format!("render failed: {e}")))?;
            let doc_mut = t.doc.borrow();
            let crop_rect = if let Some(tref) = opts.target_ref {
                let nid = doc_mut
                    .resolve_ref(tref)
                    .map_err(|e| diag(DiagnosticCode::StaleRef, e.to_string()))?;
                bounding_rect(&doc_mut, nid)
            } else {
                None
            };
            if !opts.mask.is_empty() {
                let rects: Vec<Rect> = opts
                    .mask
                    .iter()
                    .filter_map(|mref| doc_mut.resolve_ref(*mref).ok())
                    .filter_map(|nid| bounding_rect(&doc_mut, nid))
                    .collect();
                mask_frame_rects(&mut frame, &rects);
            }
            let annotated_count = if opts.annotate {
                let targets = collect_annotation_targets(&doc_mut);
                let count = targets.len();
                annotate_frame(&mut frame, &targets);
                count
            } else {
                0
            };
            return Ok(ShotCapture {
                frame,
                crop_rect,
                annotated_count,
                generation,
                frame_count: 1,
                tab_id,
            });
        }

        let snap = self.snapshot();
        let clip = opts.target_ref.and_then(|tref| {
            snap.nodes
                .iter()
                .find(|n| n.id == tref.node_id)
                .and_then(|n| n.rect)
        });
        if opts.disable_animations {
            let _ = self
                .eval_js(
                    "globalThis.__farsiteSetAnimationsDisabled && globalThis.__farsiteSetAnimationsDisabled(true)",
                    None,
                    Duration::from_millis(500),
                )
                .await;
        }
        let capture_res = if opts.filmstrip {
            let schedule =
                FilmstripSchedule::from_params(opts.start, opts.duration_ms, opts.interval_ms);
            let captured = match self {
                Self::Chrome(t) => sample_timed_filmstrip(None, schedule, |_| async {
                    t.capture_frame(opts.full_page, clip)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await,
                Self::Firefox(t) => sample_timed_filmstrip(None, schedule, |_| async {
                    t.capture_frame(opts.full_page, clip)
                        .await
                        .map_err(|e| e.to_string())
                })
                .await,
                Self::WebKit(t) => sample_timed_filmstrip(None, schedule, |_| async {
                    t.capture_frame().await.map_err(|e| e.to_string())
                })
                .await,
                Self::Native(_) => unreachable!(),
            }
            .map_err(|e| diag(DiagnosticCode::Detached, e));
            captured.and_then(|frames| {
                let count = frames.len();
                compose_filmstrip(&frames, 320)
                    .map(|s| (s, count))
                    .map_err(|e| diag(DiagnosticCode::Detached, format!("filmstrip failed: {e}")))
            })
        } else {
            self.capture_frame(paint_backend, opts.full_page, clip)
                .await
                .map(|f| (f, 1usize))
        };
        if opts.disable_animations {
            let _ = self
                .eval_js(
                    "globalThis.__farsiteSetAnimationsDisabled && globalThis.__farsiteSetAnimationsDisabled(false)",
                    None,
                    Duration::from_millis(500),
                )
                .await;
        }
        let (mut frame, frame_count) = capture_res?;
        if !opts.mask.is_empty() {
            let rects: Vec<Rect> = opts
                .mask
                .iter()
                .filter_map(|mref| {
                    snap.nodes
                        .iter()
                        .find(|n| n.id == mref.node_id)
                        .and_then(|n| n.rect)
                })
                .collect();
            mask_frame_rects(&mut frame, &rects);
        }
        let annotated_count = if opts.annotate {
            let targets: Vec<AnnotationTarget> = self
                .graph()
                .regions()
                .iter()
                .flat_map(|r| {
                    r.nodes.iter().map(|n| AnnotationTarget {
                        r#ref: n.r#ref,
                        rect: n.rect,
                        occluded: n.occluded_by.is_some(),
                    })
                })
                .collect();
            let count = targets.len();
            annotate_frame(&mut frame, &targets);
            count
        } else {
            0
        };
        // WebKit doesn't apply clip during capture_frame, so pass clip to optimize_frame for WebKit only.
        let crop_rect = if matches!(self, Self::WebKit(_)) {
            clip
        } else {
            None
        };
        Ok(ShotCapture {
            frame,
            crop_rect,
            annotated_count,
            generation,
            frame_count,
            tab_id,
        })
    }

    pub async fn print_pdf(
        &mut self,
        opts: &PdfOptions,
        paint_backend: PaintBackend,
    ) -> Result<Vec<u8>, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let frame = t
                    .render_full_frame(paint_backend)
                    .map_err(|e| diag(DiagnosticCode::Detached, e))?;
                let margin_pt = opts.margin.as_deref().map(parse_margin_pt).unwrap_or(0.0);
                encode_frame_as_pdf_with_options(
                    &frame,
                    opts.format.as_deref(),
                    opts.landscape,
                    margin_pt,
                )
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))
            }
            Self::Chrome(t) => t
                .print_pdf_with_options(opts)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .print_pdf_with_options(opts)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .print_pdf_with_options(opts)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn vitals(&mut self, net: &NetClient) -> Result<Value, ActionDiagnostic> {
        let url = self.url();
        let kind = self.engine_kind();
        let raw = match self {
            Self::Native(_) => {
                let ttfb = net.with_history(|hist| {
                    hist.iter()
                        .rev()
                        .find(|e| e.final_url == url || e.url == url)
                        .or_else(|| hist.first())
                        .map(|e| e.duration_ms as f64)
                        .unwrap_or(0.0)
                });
                json!({
                    "lcp_ms": ttfb,
                    "cls": 0.0,
                    "inp_ms": 0.0,
                    "fcp_ms": ttfb,
                    "ttfb_ms": ttfb,
                    "dom_content_loaded_ms": ttfb,
                    "load_ms": ttfb,
                })
            }
            Self::Chrome(t) => t
                .vitals()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
            Self::Firefox(t) => t
                .vitals()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
            Self::WebKit(t) => t
                .vitals()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
        };
        Ok(grade_vitals(raw, kind, &url))
    }

    pub async fn memory_snapshot(
        &mut self,
        session_est_mem: usize,
        native_tab_count: u64,
    ) -> Result<MemorySnapshot, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let dom_nodes = t.doc.borrow().all_element_ids().len() as u64;
                Ok(MemorySnapshot {
                    engine: "native".into(),
                    dom_nodes,
                    tracked_live_nodes: dom_nodes,
                    detached_dom_nodes: 0,
                    js_heap_used_bytes: Some(t.estimated_mem_bytes() as u64),
                    js_heap_total_bytes: Some(session_est_mem as u64),
                    js_heap_limit_bytes: None,
                    js_event_listeners: None,
                    documents: Some(native_tab_count),
                    process_rss_kb: current_process_rss_bytes().map(|b| b / 1024),
                })
            }
            Self::Chrome(t) => {
                let raw = t
                    .memory_metrics()
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(serde_json::from_value(raw).unwrap_or_else(|_| MemorySnapshot {
                    engine: "chrome".into(),
                    ..MemorySnapshot::default()
                }))
            }
            Self::Firefox(t) => {
                let raw = t
                    .memory_metrics()
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(serde_json::from_value(raw).unwrap_or_else(|_| MemorySnapshot {
                    engine: "firefox".into(),
                    ..MemorySnapshot::default()
                }))
            }
            Self::WebKit(t) => {
                let raw = t
                    .memory_metrics()
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(serde_json::from_value(raw).unwrap_or_else(|_| MemorySnapshot {
                    engine: "webkit".into(),
                    ..MemorySnapshot::default()
                }))
            }
        }
    }

    pub async fn coverage_start(&mut self, js: bool, css: bool) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .coverage_start(js, css)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Native(_) | Self::Firefox(_) | Self::WebKit(_) => Ok(()),
        }
    }

    pub async fn coverage_stop(&mut self) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let d = t.doc.borrow();
                let scripts = d.inline_scripts();
                let js_bytes: usize = scripts.iter().map(String::len).sum();
                Ok(json!({
                    "engine": "native",
                    "js_files": scripts.len(),
                    "js_used_bytes": js_bytes,
                    "js_total_bytes": js_bytes,
                    "js_pct": if js_bytes > 0 { 100.0 } else { 0.0 },
                    "css_rules_used": 0,
                    "css_rules_total": 0,
                    "css_pct": 0.0,
                }))
            }
            Self::Chrome(t) => t
                .coverage_stop()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .coverage_stop()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .coverage_stop()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn webauthn(&mut self, op: &WebAuthnOp) -> Result<Value, ActionDiagnostic> {
        if let Self::Chrome(t) = self {
            return match op {
                WebAuthnOp::Enable {
                    protocol,
                    transport,
                    user_verified,
                } => t
                    .webauthn_enable(protocol, transport, *user_verified)
                    .await
                    .map(|auth_id| {
                        json!({
                            "enabled": true,
                            "authenticator_id": auth_id,
                            "protocol": protocol,
                            "transport": transport,
                            "user_verified": user_verified,
                            "engine": "chrome",
                        })
                    })
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
                WebAuthnOp::AddCredential {
                    rp_id,
                    user_handle,
                    private_key_b64,
                    sign_count,
                } => t
                    .webauthn_add_credential(
                        rp_id,
                        user_handle,
                        private_key_b64.as_deref(),
                        *sign_count,
                    )
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
                WebAuthnOp::List => t
                    .webauthn_list_credentials()
                    .await
                    .map(|credentials| json!({ "count": credentials.len(), "credentials": credentials }))
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
                WebAuthnOp::Clear => t
                    .webauthn_clear_credentials()
                    .await
                    .map(|()| json!({ "cleared": true }))
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            };
        }
        let eng = self.engine_name();
        let expr = webauthn_js_expression(op);
        let raw = self.eval_js(&expr, None, Duration::from_millis(500)).await?;
        let mut value: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw }));
        if let Some(obj) = value.as_object_mut() {
            obj.insert("engine".into(), json!(eng));
        }
        Ok(value)
    }

    pub async fn probe(
        &mut self,
        op: &ProbeOp,
        paint_backend: PaintBackend,
    ) -> Result<Value, ActionDiagnostic> {
        let eng = self.engine_name();
        let generation = self.generation();
        match op {
            ProbeOp::Refs {
                refs,
                padding,
                out,
                base64,
            } => {
                if refs.is_empty() {
                    return Err(diag(
                        DiagnosticCode::Detached,
                        "probe requires at least one @gN:eM ref",
                    ));
                }
                let snap = self.snapshot();
                let mut targets: Vec<(String, Rect)> = Vec::new();
                let mut missing: Vec<String> = Vec::new();
                for r in refs {
                    if let Some(node) = snap.nodes.iter().find(|n| n.id == r.node_id)
                        && let Some(rect) = node.rect
                        && rect.width > 0.0
                        && rect.height > 0.0
                    {
                        targets.push((r.to_string(), rect));
                    } else {
                        missing.push(r.to_string());
                    }
                }
                if targets.is_empty() {
                    return Err(diag(
                        DiagnosticCode::StaleRef,
                        format!("none of the requested refs have visible boxes: {}", missing.join(", ")),
                    ));
                }
                let frame = self.capture_frame(paint_backend, false, None).await?;
                let strip = compose_probe_strip(&frame, &targets, *padding)
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let encoded = optimize_frame(&strip, ShotFormat::Png, 85, None, None)
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let saved_path = if let Some(p) = out {
                    let norm = farsite_proto::normalize_os_path(p);
                    if let Some(parent) = norm.parent() {
                        let _ = std::fs::create_dir_all(parent);
                    }
                    std::fs::write(&norm, &encoded.bytes)
                        .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                    Some(farsite_proto::format_display_path(&norm))
                } else {
                    None
                };
                let mut payload = json!({
                    "mode": "refs",
                    "engine": eng,
                    "count": targets.len(),
                    "refs": targets.iter().map(|(l, _)| l).collect::<Vec<_>>(),
                    "missing": missing,
                    "width": encoded.width,
                    "height": encoded.height,
                    "bytes": encoded.encoded_bytes,
                    "mime": encoded.mime,
                });
                if let Some(p) = saved_path {
                    payload["path"] = Value::String(p);
                }
                if *base64 || out.is_none() {
                    payload["base64"] = Value::String(encoded.to_base64());
                    payload["data_uri"] = Value::String(encoded.to_data_uri());
                }
                Ok(payload)
            }
            ProbeOp::Point { x, y } => {
                let hits = if let Self::Native(t) = self {
                    let hit_ids = elements_at(&t.doc.borrow(), *x, *y);
                    let snap = self.snapshot();
                    let mut out_hits = Vec::new();
                    for hid in hit_ids {
                        let raw_id = hid.as_u64();
                        if let Some(n) = snap.nodes.iter().find(|n| n.id == raw_id) {
                            out_hits.push(json!({
                                "ref": SnapshotRef::new(generation, n.id),
                                "id": n.id,
                                "tag": n.tag,
                                "role": n.role,
                                "name": n.name,
                                "rect": n.rect,
                            }));
                        }
                        if out_hits.len() >= 20 {
                            break;
                        }
                    }
                    out_hits
                } else {
                    let expr = format!(
                        "globalThis.__farsiteProbePoint ? globalThis.__farsiteProbePoint({x}, {y}, {generation}) : '[]'"
                    );
                    let raw = self.eval_js(&expr, None, Duration::from_millis(500)).await?;
                    serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default()
                };
                Ok(json!({
                    "mode": "point",
                    "engine": eng,
                    "x": x,
                    "y": y,
                    "count": hits.len(),
                    "hits": hits,
                }))
            }
            ProbeOp::Box {
                x,
                y,
                width,
                height,
            } => {
                let bx0 = *x;
                let by0 = *y;
                let bx1 = *x + width.max(0.0);
                let by1 = *y + height.max(0.0);
                let snap = self.snapshot();
                let mut matched: Vec<(f32, Value)> = snap
                    .nodes
                    .iter()
                    .filter(|n| !n.is_visually_hidden())
                    .filter_map(|n| {
                        let r = n.rect?;
                        if r.width <= 0.0 || r.height <= 0.0 {
                            return None;
                        }
                        let rx1 = r.x + r.width;
                        let ry1 = r.y + r.height;
                        let intersects = r.x < bx1 && rx1 > bx0 && r.y < by1 && ry1 > by0;
                        if !intersects {
                            return None;
                        }
                        let area = r.width * r.height;
                        Some((
                            area,
                            json!({
                                "ref": SnapshotRef::new(generation, n.id),
                                "id": n.id,
                                "tag": n.tag,
                                "role": n.role,
                                "name": n.name,
                                "rect": r,
                            }),
                        ))
                    })
                    .collect();
                matched.sort_by(|a, b| a.0.total_cmp(&b.0));
                let hits: Vec<Value> = matched.into_iter().take(25).map(|(_, v)| v).collect();
                Ok(json!({
                    "mode": "box",
                    "engine": eng,
                    "box": { "x": x, "y": y, "width": width, "height": height },
                    "count": hits.len(),
                    "hits": hits,
                }))
            }
        }
    }
}
