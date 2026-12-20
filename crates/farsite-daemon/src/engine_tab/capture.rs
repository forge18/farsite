//! Unified cross-engine screenshots, filmstrips, PDF export, vitals, memory, coverage, and WebAuthn.

use super::{EngineTab, ShotCapture, diag};
use crate::capture::{FilmstripSchedule, VideoRecorder};
use crate::js_shims::webauthn_js_expression;
use crate::page_audit::{MemorySnapshot, grade_vitals};
use farsite_paint::{
    AnnotationTarget, RasterTransform, RenderedFrame, annotate_frame_scaled, compose_filmstrip,
    compose_probe_strip_scaled, crop_frame, mask_frame_rects_scaled, optimize_frame,
};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, PageSnapshot, PdfOptions, ProbeOp, Rect, ShotFormat,
    ShotOptions, SnapshotRef, WebAuthnOp,
};
use farsite_semantic::SemanticOptions;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::time::Duration;

impl<'a> EngineTab<'a> {
    pub async fn capture_frame(
        &mut self,
        full_page: bool,
        clip: Option<Rect>,
    ) -> Result<RenderedFrame, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .capture_frame(full_page, clip)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .capture_frame(full_page, clip)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .capture_frame_with_options(full_page, None)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn capture_inline_frame(&mut self) -> Result<RenderedFrame, String> {
        match self {
            Self::Chrome(t) => t
                .capture_frame(false, None)
                .await
                .map_err(|e| e.to_string()),
            Self::Firefox(t) => t
                .capture_frame(false, None)
                .await
                .map_err(|e| e.to_string()),
            Self::WebKit(t) => t.capture_frame().await.map_err(|e| e.to_string()),
        }
    }

    pub(crate) async fn capture_inline_annotated_frame(&mut self, annotate: bool) -> Result<RenderedFrame, String> {
        if !annotate {
            return self.capture_inline_frame().await;
        }
        let snap = self.snapshot();
        let targets = self.annotation_targets();
        let mut frame = self.capture_inline_frame().await?;
        let transform = RasterTransform::for_capture(&frame, snap.viewport.0 as f32, 0.0, 0.0);
        annotate_frame_scaled(&mut frame, &targets, transform);
        Ok(frame)
    }

    fn annotation_targets(&self) -> Vec<AnnotationTarget> {
        self.graph().regions().iter().flat_map(|r| r.nodes.iter().map(|n| AnnotationTarget {
            r#ref: n.r#ref, rect: n.rect, occluded: n.occluded_by.is_some(),
        })).collect()
    }

    pub async fn capture_shot(&mut self, opts: &ShotOptions) -> Result<ShotCapture, ActionDiagnostic> {
        if opts.target_ref.is_some() && opts.clip.is_some() {
            return Err(diag(DiagnosticCode::InvalidQuery, "--ref and --clip cannot be combined"));
        }
        let tab_id = self.tab_id();
        let initial = self.snapshot();
        let mut options = opts.clone();
        // Establish identity before any refresh (some adapters advance generation on refresh).
        let qualify = |target: SnapshotRef| -> Result<SnapshotRef, ActionDiagnostic> {
            if !target.matches_snapshot(&initial) {
                return Err(diag(DiagnosticCode::StaleRef, format!("shot ref {target} is stale")));
            }
            Ok(initial.node_ref(target.node_id))
        };
        options.target_ref = opts.target_ref.map(qualify).transpose()?;
        options.mask = opts.mask.iter().copied().map(qualify).collect::<Result<_,_>>()?;
        let opts = &options;
        let omit_background = opts.omit_background && matches!(self, Self::Chrome(_));
        if opts.disable_animations {
            self.eval_js(FREEZE_ANIMATIONS, None, Duration::from_millis(500)).await?;
        }
        if omit_background
            && let Self::Chrome(tab) = self
            && let Err(error) = tab.set_default_background_transparent(true).await
        {
            if opts.disable_animations {
                let _ = self.eval_js(RESTORE_ANIMATIONS, None, Duration::from_millis(500)).await;
            }
            return Err(diag(DiagnosticCode::Detached, error.to_string()));
        }
        let capture_res = async {
            let mut frames = Vec::new();
            let mut annotated_count = 0;
            if opts.filmstrip {
                let schedule = FilmstripSchedule::from_params(opts.start, opts.duration_ms, opts.interval_ms);
                tokio::time::sleep(Duration::from_millis(schedule.delay_ms)).await;
                let mut previous = 0;
                for offset in schedule.sample_offsets_ms(false) {
                    if offset > previous {
                        tokio::time::sleep(Duration::from_millis(offset - previous)).await;
                    }
                    previous = offset;
                    let (frame, count) = self.capture_shot_sample(opts).await?;
                    annotated_count = count;
                    frames.push((schedule.delay_ms.saturating_add(offset), frame));
                }
            } else {
                let (frame, count) = self.capture_shot_sample(opts).await?;
                annotated_count = count;
                frames.push((0, frame));
            }
            Ok::<_, ActionDiagnostic>((frames, annotated_count))
        }.await;
        let animation_restore = if opts.disable_animations {
            Some(self.eval_js(RESTORE_ANIMATIONS, None, Duration::from_millis(500)).await)
        } else {
            None
        };
        let background_restore = if omit_background {
            if let Self::Chrome(tab) = self { Some(tab.set_default_background_transparent(false).await) } else { None }
        } else {
            None
        };
        let (mut frames, annotated_count) = capture_res?;
        if let Some(restore) = animation_restore {
            restore?;
        }
        if let Some(restore) = background_restore {
            restore.map_err(|error| diag(DiagnosticCode::Detached, error.to_string()))?;
        }
        let frame_count = frames.len();
        let frame = if opts.filmstrip {
            compose_filmstrip(&frames, 320).map_err(|e| diag(DiagnosticCode::Detached, format!("filmstrip failed: {e}")))?
        } else {
            frames.pop().expect("single frame captured").1
        };
        Ok(ShotCapture { frame, crop_rect: None, annotated_count, generation: self.generation(), frame_count, tab_id })
    }

    async fn capture_shot_sample(&mut self, opts: &ShotOptions) -> Result<(RenderedFrame, usize), ActionDiagnostic> {
        if !opts.mask.is_empty() || opts.target_ref.is_some() {
            self.refresh_snapshot_checked(SemanticOptions::default()).await?;
        }
        let snap = self.snapshot();
        let rebase = |target: SnapshotRef| -> Result<SnapshotRef, ActionDiagnostic> {
            if target.tab_id != Some(snap.tab_id) || target.doc_epoch != Some(snap.doc_epoch) {
                return Err(diag(DiagnosticCode::StaleRef, format!("shot ref {target} changed documents")));
            }
            Ok(snap.node_ref(target.node_id))
        };
        let target_clip = opts.target_ref.map(|target| {
            resolve_mask_rects(&snap, &[rebase(target)?]).map(|rects| rects[0])
        }).transpose()?;
        let live_masks = opts.mask.iter().copied().map(rebase).collect::<Result<Vec<_>,_>>()?;
        let masks = resolve_mask_rects(&snap, &live_masks)?;
        let targets = if opts.annotate { self.annotation_targets() } else { Vec::new() };
        let webkit = matches!(self, Self::WebKit(_));
        // DOM rectangles are viewport-relative. Resolve live scroll, DPR, and document dimensions for every raster.
        let metrics = self.eval_js("JSON.stringify([devicePixelRatio,scrollX,scrollY,innerWidth,Math.max(document.documentElement.scrollWidth,innerWidth),Math.max(document.documentElement.scrollHeight,innerHeight)])", None, Duration::from_millis(500)).await.ok().and_then(|v| serde_json::from_str::<[f32; 6]>(&v).ok());
        let valid_metrics = metrics.filter(|m| m.iter().all(|v| v.is_finite()) && m[0] > 0.0 && m[3..].iter().all(|v| *v > 0.0));
        if (!masks.is_empty() || target_clip.is_some() || opts.clip.is_some()) && valid_metrics.is_none() {
            return Err(diag(DiagnosticCode::Detached, "cannot resolve screenshot coordinate transform"));
        }
        let [dpr, scroll_x, scroll_y, viewport_width, document_width, document_height] = valid_metrics.unwrap_or([
            1.0, 0.0, 0.0, snap.viewport.0 as f32, snap.viewport.0 as f32, snap.viewport.1 as f32,
        ]);
        let native_clip = target_clip.map(|mut rect| {
            if matches!(self, Self::Chrome(_)) || opts.full_page {
                rect.x += scroll_x;
                rect.y += scroll_y;
            }
            rect
        }).or_else(|| (opts.full_page && matches!(self, Self::Chrome(_)) && valid_metrics.is_some()).then_some(
            Rect { x:0.0, y:0.0, width:document_width, height:document_height }
        ));
        let (clip_x, clip_y, css_width) = if let Some(r) = target_clip.filter(|_| !webkit) {
            (r.x,r.y,r.width)
        } else if opts.full_page {
            (-scroll_x,-scroll_y,document_width)
        } else {
            (0.0,0.0,viewport_width)
        };
        let mut frame = self.capture_frame(opts.full_page, native_clip).await?;
        let mut transform = RasterTransform::for_capture(&frame, css_width, clip_x, clip_y);
        if dpr > 0.0 && (css_width * dpr - frame.width as f32).abs() <= 1.0 {
            transform.dpr = dpr;
        }
        if !masks.is_empty() && (!transform.dpr.is_finite() || transform.dpr <= 0.0
            || !transform.clip_x.is_finite() || !transform.clip_y.is_finite()
            || masks.iter().any(|rect| transform.pixel_rect(*rect, &frame).is_none())) {
            return Err(diag(DiagnosticCode::Detached, "cannot transform screenshot mask"));
        }
        annotate_frame_scaled(&mut frame, &targets, transform);
        mask_frame_rects_scaled(&mut frame, &masks, transform);
        if let Some(rect) = target_clip.filter(|_| webkit) {
            let rect = transform.pixel_rect(rect, &frame)
                .ok_or_else(|| diag(DiagnosticCode::Detached, "shot target is outside the image"))?;
            frame = crop_frame(&frame, rect).map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
        }
        if let Some((x, y, width, height)) = opts.clip {
            let rect = Rect { x: x as f32, y: y as f32, width: width as f32, height: height as f32 };
            let rect = transform.pixel_rect(rect, &frame)
                .ok_or_else(|| diag(DiagnosticCode::InvalidQuery, "--clip is outside the captured image"))?;
            frame = crop_frame(&frame, rect).map_err(|error| {
                diag(DiagnosticCode::InvalidQuery, format!("invalid --clip: {error}"))
            })?;
        }
        Ok((frame, targets.len()))
    }

    /// Start a recording tied to this tab and resolve its initial CSS mask boxes.
    pub async fn video_start(
        &mut self,
        out: &str,
        mask: &[SnapshotRef],
    ) -> Result<VideoRecorder, ActionDiagnostic> {
        let snap = self.snapshot();
        let masks = resolve_mask_rects(&snap, mask)?;
        let frame = self.capture_frame(false, None).await?;
        let mut recorder = VideoRecorder::new(
            out,
            self.engine_kind(),
            self.tab_id(),
            frame,
            snap.viewport.0 as f32,
            masks,
        )
        .map_err(|e| diag(DiagnosticCode::Detached, e))?;
        if let Self::Chrome(tab) = self {
            recorder
                .start_screencast(
                    tab.cdp_connection(),
                    tab.session_id().to_owned(),
                    snap.viewport.0 as f32,
                )
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e))?;
        }
        Ok(recorder)
    }

    /// Called by the daemon's periodic sampler for engines without screencast events.
    pub async fn video_sample(
        &mut self,
        recorder: &mut VideoRecorder,
    ) -> Result<(), ActionDiagnostic> {
        if recorder.tab_id == self.tab_id()
            && recorder.engine == self.engine_kind()
            && recorder.sample_due()
        {
            let frame = self.capture_frame(false, None).await?;
            recorder
                .sample(frame, self.snapshot().viewport.0 as f32)
                .map_err(|e| diag(DiagnosticCode::Detached, e))?;
        }
        Ok(())
    }

    pub async fn print_pdf(&mut self, opts: &PdfOptions) -> Result<Vec<u8>, ActionDiagnostic> {
        match self {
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

    pub async fn vitals(&mut self) -> Result<Value, ActionDiagnostic> {
        let url = self.url();
        let kind = self.engine_kind();
        let raw = match self {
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

    pub async fn memory_snapshot(&mut self) -> Result<MemorySnapshot, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => {
                let raw = t
                    .memory_metrics()
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(
                    serde_json::from_value(raw).unwrap_or_else(|_| MemorySnapshot {
                        engine: "chrome".into(),
                        ..MemorySnapshot::default()
                    }),
                )
            }
            Self::Firefox(t) => {
                let raw = t
                    .memory_metrics()
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(
                    serde_json::from_value(raw).unwrap_or_else(|_| MemorySnapshot {
                        engine: "firefox".into(),
                        ..MemorySnapshot::default()
                    }),
                )
            }
            Self::WebKit(t) => {
                let raw = t
                    .memory_metrics()
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(
                    serde_json::from_value(raw).unwrap_or_else(|_| MemorySnapshot {
                        engine: "webkit".into(),
                        ..MemorySnapshot::default()
                    }),
                )
            }
        }
    }

    pub async fn coverage_start(&mut self, js: bool, css: bool) -> Result<(), ActionDiagnostic> {
        let Self::Chrome(tab) = self else {
            return Err(diag(DiagnosticCode::Detached, "coverage is unsupported on this engine"));
        };
        let cdp = tab.cdp_connection();
        let session = Some(tab.session_id());
        let mut commands = Vec::new();
        if js {
            commands.extend([("Profiler.enable", json!({})), ("Profiler.startPreciseCoverage", json!({"callCount":false,"detailed":true}))]);
        }
        if css {
            commands.extend([("DOM.enable", json!({})), ("CSS.enable", json!({})), ("CSS.startRuleUsageTracking", json!({}))]);
        }
        for (method, params) in commands {
            cdp.send(session, method, params).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
        }
        Ok(())
    }

    pub async fn coverage_stop(&mut self) -> Result<Value, ActionDiagnostic> {
        self.coverage_stop_modes(true, true).await
    }

    pub(crate) async fn coverage_stop_modes(&mut self, collect_js: bool, collect_css: bool) -> Result<Value, ActionDiagnostic> {
        let Self::Chrome(tab) = self else {
            return Err(diag(DiagnosticCode::Detached, "coverage is unsupported on this engine"));
        };
        let cdp = tab.cdp_connection();
        let session = Some(tab.session_id());
        let js = if collect_js {
            let result = cdp.send(session, "Profiler.takePreciseCoverage", json!({})).await;
            let stop = cdp.send(session, "Profiler.stopPreciseCoverage", json!({})).await;
            let result = result.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
            stop.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
            Some(result)
        } else { None };
        let css = if collect_css {
            Some(cdp.send(session, "CSS.stopRuleUsageTracking", json!({})).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?)
        } else { None };
        let scripts = js.as_ref().and_then(|v| v["result"].as_array());
        if collect_js && scripts.is_none() {
            return Err(diag(DiagnosticCode::Detached, "invalid profiler coverage response"));
        }
        let (js_used, js_total) = scripts
            .into_iter()
            .flatten()
            .map(script_coverage)
            .fold((0, 0), |(used, total), (u, t)| (used + u, total + t));
        let rules = css.as_ref().and_then(|v| v["ruleUsage"].as_array());
        if collect_css && rules.is_none() {
            return Err(diag(DiagnosticCode::Detached, "invalid CSS coverage response"));
        }
        let css_used = rules
            .into_iter()
            .flatten()
            .filter(|r| r["used"] == true)
            .count();
        let css_total = rules.map_or(0, Vec::len);
        let percent = |used: u64, total: u64| {
            if total == 0 {
                0.0
            } else {
                (used as f64 / total as f64 * 1000.0).round() / 10.0
            }
        };
        Ok(json!({ "engine": "chrome", "supported": true,
            "js_files": scripts.map_or(0, Vec::len), "js_used_bytes": js_used,
            "js_total_bytes": js_total, "js_pct": percent(js_used, js_total),
            "css_rules_used": css_used, "css_rules_total": css_total,
            "css_pct": percent(css_used as u64, css_total as u64),
        }))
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
        let raw = self
            .eval_js(&expr, None, Duration::from_millis(500))
            .await?;
        let mut value: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw }));
        if let Some(obj) = value.as_object_mut() {
            obj.insert("engine".into(), json!(eng));
        }
        Ok(value)
    }

    pub async fn probe(&mut self, op: &ProbeOp) -> Result<Value, ActionDiagnostic> {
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
                if refs.iter().any(|r| !r.matches_snapshot(&snap)) {
                    return Err(diag(DiagnosticCode::StaleRef, "probe ref is stale"));
                }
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
                        format!(
                            "none of the requested refs have visible boxes: {}",
                            missing.join(", ")
                        ),
                    ));
                }
                let frame = self.capture_frame(false, None).await?;
                let transform =
                    RasterTransform::for_capture(&frame, snap.viewport.0 as f32, 0.0, 0.0);
                targets.retain(|(label, rect)| {
                    if transform.pixel_rect(*rect, &frame).is_some() {
                        true
                    } else {
                        missing.push(label.clone());
                        false
                    }
                });
                if targets.is_empty() {
                    return Err(diag(
                        DiagnosticCode::StaleRef,
                        "probe targets are outside the viewport",
                    ));
                }
                let strip = compose_probe_strip_scaled(&frame, &targets, *padding, transform)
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
                let hits = {
                    let expr = format!(
                        "globalThis.__farsiteProbePoint ? globalThis.__farsiteProbePoint({x}, {y}, {generation}) : '[]'"
                    );
                    let raw = self
                        .eval_js(&expr, None, Duration::from_millis(500))
                        .await?;
                    let snap = self.snapshot();
                    let mut parsed = serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default();
                    for hit in &mut parsed {
                        if let Some(id) = hit.get("id").and_then(Value::as_u64) {
                            hit["ref"] = json!(snap.node_ref(id));
                        }
                    }
                    parsed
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
                                "ref": snap.node_ref(n.id),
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

fn resolve_mask_rects(
    snap: &PageSnapshot,
    refs: &[SnapshotRef],
) -> Result<Vec<Rect>, ActionDiagnostic> {
    refs.iter()
        .map(|target| {
            snap.nodes
                .iter()
                .find(|node| target.matches_snapshot(snap) && node.id == target.node_id
                    && node.frame_id == farsite_runtime::split_frame_node_id(target.node_id).0)
                .and_then(|node| node.rect)
                .filter(|rect| {
                    [rect.x, rect.y, rect.width, rect.height]
                        .iter()
                        .all(|v| v.is_finite())
                        && rect.width > 0.0
                        && rect.height > 0.0
                })
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::StaleRef,
                        format!("screenshot mask {target} has no current rectangle"),
                    )
                })
        })
        .collect()
}

// Sweep V8's nested ranges in offset order. The most specific active range
// determines execution; uncovered nested ranges override their covered parents.
fn script_coverage(script: &Value) -> (u64, u64) {
    let mut events = Vec::new();
    for range in script["functions"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|f| f["ranges"].as_array().into_iter().flatten())
    {
        let (Some(start), Some(end), Some(count)) = (
            range["startOffset"].as_u64(),
            range["endOffset"].as_u64(),
            range["count"].as_u64(),
        ) else {
            continue;
        };
        if end > start {
            let key = (end - start, std::cmp::Reverse(count > 0), events.len());
            events.push((start, true, key));
            events.push((end, false, key));
        }
    }
    events.sort_unstable();
    let mut active = BTreeSet::new();
    let mut previous = 0;
    let (mut used, mut total) = (0, 0);
    for (offset, starts, key) in events {
        if let Some(&(_, std::cmp::Reverse(covered), _)) = active.first() {
            total += offset - previous;
            if covered {
                used += offset - previous;
            }
        }
        if starts {
            active.insert(key);
        } else {
            active.remove(&key);
        }
        previous = offset;
    }
    (used, total)
}

const FREEZE_ANIMATIONS: &str = r#"(() => {
    const styles = [], paused = [];
    globalThis.__farsiteCaptureFreeze = {styles, paused};
    const seen = new Set();
    function freeze(root) {
        for (const a of root.getAnimations?.() || []) {
            if (seen.has(a)) continue;
            seen.add(a);
            if (a.playState === 'running') { try { a.pause(); paused.push(a); } catch (_) {} }
        }
        const style = root.ownerDocument ? root.ownerDocument.createElement('style') : root.createElement('style');
        style.textContent = '*,*::before,*::after{animation-duration:0s!important;animation-delay:0s!important;animation-play-state:paused!important;transition-duration:0s!important;transition-delay:0s!important;caret-color:transparent!important;}';
        (root.head || root.documentElement || root).appendChild(style);
        styles.push(style);
        for (const el of root.querySelectorAll('*')) {
            if (el.shadowRoot) freeze(el.shadowRoot);
            if (el.tagName === 'IFRAME') { try { if(el.contentDocument) freeze(el.contentDocument); } catch(_) {} }
        }
    }
    freeze(document);
    return true;
})()"#;

const RESTORE_ANIMATIONS: &str = r#"(() => {
    const state = globalThis.__farsiteCaptureFreeze;
    if (state) {
        state.styles.forEach(style => style.remove());
        state.paused.forEach(a => { if(a.playState === 'paused') a.play(); });
        delete globalThis.__farsiteCaptureFreeze;
    }
    return true;
})()"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_counts_nested_ranges_once() {
        let script = json!({"functions": [
            {"ranges": [{"startOffset": 0, "endOffset": 100, "count": 1},
                {"startOffset": 20, "endOffset": 60, "count": 0}]},
            {"ranges": [{"startOffset": 30, "endOffset": 40, "count": 1}]},
            {"ranges": [{"startOffset": 80, "endOffset": 95, "count": 1}]}
        ]});
        assert_eq!(script_coverage(&script), (70, 100));
    }
}
