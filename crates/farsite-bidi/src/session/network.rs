//! W3C BiDi networking, cookies, storage, emulation, coverage, screenshots, and PDF.

use super::{BidiNetworkEntry, FirefoxStorageState, FirefoxTab, diag_err};
use crate::transport::BidiError;
use base64::Engine as _;
use farsite_net::MockRule;
use farsite_paint::{RenderedFrame, decode_image_to_frame};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, HttpPolicy, InterceptStage,
    PdfOptions, Rect, SnapshotRef, WindowOp,
};
use farsite_runtime::split_frame_node_id;
use farsite_semantic::validate_target_in_snapshot;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::Ordering;

impl FirefoxTab {
    pub async fn href_for_ref(
        &self,
        target: SnapshotRef,
    ) -> Result<(Option<String>, Option<String>), ActionDiagnostic> {
        validate_target_in_snapshot(&self.last_snapshot, target)?;
        let (frame_id, local_id) = split_frame_node_id(target.node_id);
        let target_ctx = self
            .resolve_frame_context(frame_id)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let raw = self
            .eval_in_context(&target_ctx, &format!("globalThis.__farsiteGetHref({local_id})"))
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let parsed: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        Ok((
            parsed["href"].as_str().map(ToString::to_string),
            parsed["download"].as_str().map(ToString::to_string),
        ))
    }

    pub fn in_flight_count(&self) -> usize {
        self.shared.in_flight.load(Ordering::SeqCst)
    }

    pub async fn last_dialog_message(&self) -> Option<String> {
        self.shared.last_dialog.lock().await.clone()
    }

    pub(super) async fn register_preload_script(
        &self,
        function: &str,
    ) -> Result<String, BidiError> {
        let res = self
            .bidi
            .send(
                "script.addPreloadScript",
                json!({
                    "functionDeclaration": function,
                    "contexts": [self.context_id]
                }),
            )
            .await?;
        res["script"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| BidiError::Protocol {
                error: "missing_script".into(),
                message: "script.addPreloadScript returned no script id".into(),
            })
    }

    pub async fn add_init_script(&mut self, script: &str) -> Result<(), BidiError> {
        let id = self
            .register_preload_script(&format!("() => {{ {script} }}"))
            .await?;
        self.init_script_ids.push(id);
        Ok(())
    }

    pub async fn clear_init_scripts(&mut self) -> Result<(), BidiError> {
        while let Some(script) = self.init_script_ids.last() {
            self.bidi
                .send("script.removePreloadScript", json!({ "script": script }))
                .await?;
            self.init_script_ids.pop();
        }
        Ok(())
    }

    pub async fn set_extra_headers(
        &self,
        headers: &[(String, String)],
    ) -> Result<(), BidiError> {
        *self.shared.extra_headers.lock().await = headers.to_vec();
        if !headers.is_empty() {
            self.ensure_intercept().await?;
        }
        Ok(())
    }

    pub async fn set_cookie(&self, name: &str, value: &str) -> Result<(), BidiError> {
        let domain = url_host(&self.last_snapshot.url);
        self.bidi
            .send(
                "storage.setCookie",
                json!({
                    "cookie": {
                        "name": name,
                        "value": { "type": "string", "value": value },
                        "domain": domain,
                        "path": "/",
                    },
                    "partition": { "type": "storageKey", "userContext": self.user_context }
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn set_partitioned_cookie(
        &self,
        name: &str,
        value: &str,
        partition_key: &str,
    ) -> Result<(), BidiError> {
        let domain = url_host(&self.last_snapshot.url);
        self.bidi
            .send(
                "storage.setCookie",
                json!({
                    "cookie": {
                        "name": name,
                        "value": { "type": "string", "value": value },
                        "domain": domain,
                        "path": "/",
                        "secure": true,
                        "sameSite": "none",
                    },
                    "partition": {
                        "type": "storageKey",
                        "userContext": self.user_context,
                        "sourceOrigin": partition_key
                    }
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn get_cookies(&self) -> Result<Vec<Value>, BidiError> {
        let res = self
            .bidi
            .send(
                "storage.getCookies",
                json!({ "partition": { "type": "storageKey", "userContext": self.user_context } }),
            )
            .await?;
        let mut cookies = res["cookies"].as_array().cloned().unwrap_or_default();
        for cookie in &mut cookies {
            if cookie["value"]["type"] == "string"
                && let Some(value) = cookie["value"]["value"].as_str()
            {
                cookie["value"] = json!(value);
            }
        }
        Ok(cookies)
    }

    pub(super) async fn set_cookie_raw(&self, cookie: &Value) -> Result<(), BidiError> {
        let mut cookie = cookie.clone();
        if let Some(value) = cookie["value"].as_str() {
            cookie["value"] = json!({ "type": "string", "value": value });
        }
        self.bidi
            .send(
                "storage.setCookie",
                json!({
                    "cookie": cookie,
                    "partition": { "type": "storageKey", "userContext": self.user_context }
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn clear_cookies(&self) -> Result<(), BidiError> {
        let _ = self
            .bidi
            .send(
                "storage.deleteCookies",
                json!({
                    "partition": { "type": "storageKey", "userContext": self.user_context }
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn delete_cookie(&self, name: &str) -> Result<(), BidiError> {
        let _ = self
            .bidi
            .send(
                "storage.deleteCookies",
                json!({
                    "filter": { "name": name },
                    "partition": { "type": "storageKey", "userContext": self.user_context }
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn delete_local_storage(&self, key: &str) -> Result<(), BidiError> {
        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
        let _ = self
            .eval_in_context(&self.context_id, &format!("localStorage.removeItem({k})"))
            .await?;
        Ok(())
    }

    pub async fn delete_session_storage(&self, key: &str) -> Result<(), BidiError> {
        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
        let _ = self
            .eval_in_context(&self.context_id, &format!("sessionStorage.removeItem({k})"))
            .await?;
        Ok(())
    }

    pub async fn inspect_node(
        &self,
        target: SnapshotRef,
        styles: bool,
        html: bool,
        listeners: bool,
    ) -> Result<Value, ActionDiagnostic> {
        let raw_node = validate_target_in_snapshot(&self.last_snapshot, target)?;
        let (_, local_id) = split_frame_node_id(target.node_id);
        let ctx = self
            .resolve_frame_context(raw_node.frame_id)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let raw = self
            .eval_in_context(
                &ctx,
                &farsite_runtime::inspect_node_js(local_id, styles, html),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let mut parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        parsed["ref"] = Value::String(target.to_string());
        if !listeners && let Some(obj) = parsed.as_object_mut() {
            obj.remove("listeners");
        }
        Ok(parsed)
    }

    pub async fn emulate(&mut self, cfg: &EmulateConfig) -> Result<(), BidiError> {
        let mut state = self.emulate_state.clone();
        let previous_offline = state.offline;
        // Keep incremental overrides, while applying one-shot commands only from cfg.
        state.viewport = cfg.viewport.or(state.viewport);
        state.dpr = cfg.dpr.or(state.dpr);
        state.landscape = cfg.landscape.or(state.landscape);
        state.is_mobile = cfg.is_mobile.or(state.is_mobile);
        state.has_touch = cfg.has_touch.or(state.has_touch);
        state.user_agent = cfg.user_agent.clone().or(state.user_agent.take());
        state.locale = cfg.locale.clone().or(state.locale.take());
        state.timezone = cfg.timezone.clone().or(state.timezone.take());
        state.geolocation = cfg.geolocation.or(state.geolocation);
        state.offline = cfg.offline.or(state.offline);
        state.color_scheme = cfg.color_scheme.clone().or(state.color_scheme.take());
        state.reduced_motion = cfg.reduced_motion.or(state.reduced_motion);
        state.throttle = cfg.throttle.clone().or(state.throttle.take());
        state.prefers_contrast = cfg
            .prefers_contrast
            .clone()
            .or(state.prefers_contrast.take());
        state.forced_colors = cfg.forced_colors.clone().or(state.forced_colors.take());
        state.media = cfg.media.clone().or(state.media.take());
        state.cpu_throttle = cfg.cpu_throttle.or(state.cpu_throttle);
        if cfg.viewport.is_some() || cfg.dpr.is_some() || cfg.landscape.is_some() {
            let (mut w, mut h) = state.viewport.unwrap_or(self.viewport);
            if let Some(land) = state.landscape
                && ((land && h > w) || (!land && w > h))
            {
                std::mem::swap(&mut w, &mut h);
            }
            self.bidi
                .send(
                    "browsingContext.setViewport",
                    json!({
                        "context": self.context_id,
                        "viewport": { "width": w, "height": h },
                        "devicePixelRatio": state.dpr.unwrap_or(1.0)
                    }),
                )
                .await?;
            self.viewport = (w, h);
        }
        self.emulate_state = state;
        if let Some((lat, lon)) = cfg.geolocation {
            let _ = self
                .bidi
                .send(
                    "emulation.setGeolocationOverride",
                    json!({
                        "contexts": [self.context_id],
                        "coordinates": { "latitude": lat, "longitude": lon, "accuracy": 10 }
                    }),
                )
                .await;
        }
        if let Some(ref tz) = cfg.timezone {
            let _ = self
                .bidi
                .send(
                    "emulation.setTimezoneOverride",
                    json!({ "contexts": [self.context_id], "timezone": tz }),
                )
                .await;
        }
        if let Some(ref loc) = cfg.locale {
            let _ = self
                .bidi
                .send(
                    "emulation.setLocaleOverride",
                    json!({ "contexts": [self.context_id], "locale": loc }),
                )
                .await;
        }
        if let Some(ref ua) = cfg.user_agent {
            let _ = self
                .bidi
                .send(
                    "emulation.setUserAgentOverride",
                    json!({ "contexts": [self.context_id], "userAgent": ua }),
                )
                .await;
        }
        if let Some(offline) = cfg.offline {
            let previous = self.shared.offline.swap(offline, Ordering::SeqCst);
            if offline && let Err(err) = self.ensure_intercept().await {
                self.shared.offline.store(previous, Ordering::SeqCst);
                self.emulate_state.offline = previous_offline;
                return Err(err);
            }
        }
        if let Some(ref throttle) = cfg.throttle {
            let latency_ms = match throttle.to_ascii_lowercase().as_str() {
                "slow3g" | "slow-3g" => 400,
                "fast3g" | "fast-3g" | "3g" => 150,
                "4g" => 20,
                "none" | "off" => 0,
                other => other.parse::<u64>().unwrap_or(0),
            };
            self.shared
                .throttle_latency_ms
                .store(latency_ms, Ordering::SeqCst);
            if latency_ms > 0 {
                let _ = self.ensure_intercept().await;
            }
        }
        if !cfg.grant_permissions.is_empty() {
            let origin = origin_from_url(&self.last_snapshot.url);
            for perm in &cfg.grant_permissions {
                let _ = self
                    .bidi
                    .send(
                        "permissions.setPermission",
                        json!({
                            "descriptor": { "name": perm },
                            "state": "granted",
                            "origin": origin,
                            "userContext": self.user_context,
                        }),
                    )
                    .await;
            }
        }
        if cfg.clear_permissions {
            let origin = origin_from_url(self.url());
            for perm in ["notifications", "geolocation", "microphone", "camera", "clipboard-read", "clipboard-write"] {
                let _ = self
                    .bidi
                    .send(
                        "permissions.setPermission",
                        json!({
                            "descriptor": { "name": perm },
                            "state": "prompt",
                            "origin": origin,
                            "userContext": self.user_context
                        }),
                    )
                    .await;
            }
        }
        if cfg.is_mobile.is_some()
            || cfg.has_touch.is_some()
            || cfg.color_scheme.is_some()
            || cfg.reduced_motion.is_some()
            || cfg.prefers_contrast.is_some()
            || cfg.forced_colors.is_some()
            || cfg.media.is_some()
            || cfg.cpu_throttle.is_some()
            || cfg.offline.is_some()
        {
            let patch_config = EmulateConfig {
                grant_permissions: cfg.grant_permissions.clone(),
                clear_permissions: cfg.clear_permissions,
                ..self.emulate_state.clone()
            };
            let patch = farsite_runtime::build_browser_emulation_js(&patch_config);
            let _ = self
                .bidi
                .send(
                    "script.addPreloadScript",
                    json!({
                        "functionDeclaration": format!("() => {{ {patch} }}"),
                        "contexts": [self.context_id]
                    }),
                )
                .await;
            let _ = self.eval_in_context(&self.context_id, &patch).await;
        }
        Ok(())
    }

    pub async fn set_dialog_policy(&self, action: DialogAction, prompt: Option<String>) {
        *self.shared.dialog_policy.lock().await = (action, prompt);
    }

    pub async fn set_http_policy(&self, policy: HttpPolicy) -> Result<(), BidiError> {
        let need = !policy.is_empty();
        *self.shared.http_policy.lock().await = policy;
        if need {
            self.ensure_intercept().await?;
        }
        Ok(())
    }

    pub async fn add_mock(&self, rule: MockRule) -> Result<(), BidiError> {
        let is_resp = rule.stage == InterceptStage::Response;
        self.shared.interceptor.lock().await.add_rule(rule);
        if is_resp {
            self.sync_response_rules_to_page().await;
        } else {
            self.ensure_intercept().await?;
        }
        Ok(())
    }

    async fn sync_response_rules_to_page(&self) {
        let resp_rules: Vec<Value> = self
            .shared
            .interceptor
            .lock()
            .await
            .rules()
            .iter()
            .filter(|m| m.stage == InterceptStage::Response)
            .map(|m| {
                json!({
                    "url_pattern": m.url_pattern,
                    "status": m.status,
                    "replace_body": m.replace_body,
                    "patch_json": m.patch_json,
                    "set_headers": m.extra_headers,
                })
            })
            .collect();
        let rules_json = serde_json::to_string(&resp_rules).unwrap_or_else(|_| "[]".into());
        let arg = serde_json::to_string(&rules_json).unwrap_or_else(|_| "\"[]\"".into());
        let _ = self
            .eval_in_context(
                &self.context_id,
                &format!(
                    "globalThis.__farsiteSetResponseRules && globalThis.__farsiteSetResponseRules({arg})"
                ),
            )
            .await;
    }

    pub async fn list_mocks(&self) -> Vec<MockRule> {
        self.shared.interceptor.lock().await.rules().to_vec()
    }

    pub async fn route_hits(&self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
        let mut map = self.shared.interceptor.lock().await.route_hits(None);
        if let Ok(raw) = self
            .eval_in_context(
                &self.context_id,
                farsite_runtime::ROUTE_HITS_EVAL_JS,
            )
            .await
            && let Ok(js_map) = serde_json::from_str::<BTreeMap<String, usize>>(&raw)
        {
            for (k, v) in js_map {
                *map.entry(k).or_insert(0) += v;
            }
        }
        match url_pattern {
            Some(pat) if !pat.is_empty() => {
                let mut out = BTreeMap::new();
                out.insert(pat.to_string(), map.get(pat).copied().unwrap_or(0));
                out
            }
            _ => map,
        }
    }

    pub async fn unroute(&self, url_pattern: Option<&str>) -> usize {
        let removed = self.shared.interceptor.lock().await.unroute(url_pattern);
        self.sync_response_rules_to_page().await;
        let pat_js = url_pattern
            .map(|p| serde_json::to_string(p).unwrap_or_else(|_| "null".into()))
            .unwrap_or_else(|| "null".into());
        let _ = self
            .eval_in_context(
                &self.context_id,
                &format!(
                    "globalThis.__farsiteClearRouteHits && globalThis.__farsiteClearRouteHits({pat_js})"
                ),
            )
            .await;
        removed
    }

    pub async fn vitals(&self) -> Result<Value, BidiError> {
        let raw = self
            .eval_in_context(&self.context_id, farsite_runtime::VITALS_EVAL_JS)
            .await?;
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({})))
    }

    pub async fn memory_metrics(&self) -> Result<Value, BidiError> {
        let raw = self
            .eval_in_context(&self.context_id, farsite_runtime::MEMORY_METRICS_EVAL_JS)
            .await?;
        let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        val["engine"] = json!("firefox");
        Ok(val)
    }

    pub async fn window_op(&mut self, op: &WindowOp) -> Result<Value, BidiError> {
        let wins = self
            .bidi
            .send("browser.getClientWindows", json!({}))
            .await
            .unwrap_or_else(|_| json!({ "clientWindows": [] }));
        let first = wins["clientWindows"]
            .as_array()
            .and_then(|a| a.first())
            .cloned()
            .unwrap_or_else(|| json!({}));
        let cw_id = first["clientWindow"].as_str().unwrap_or("").to_string();
        if !cw_id.is_empty() {
            let params = match op {
                WindowOp::Get => None,
                WindowOp::Maximize => Some(json!({ "clientWindow": cw_id, "state": "maximized" })),
                WindowOp::Minimize => Some(json!({ "clientWindow": cw_id, "state": "minimized" })),
                WindowOp::Fullscreen => Some(json!({ "clientWindow": cw_id, "state": "fullscreen" })),
                WindowOp::Restore => Some(json!({ "clientWindow": cw_id, "state": "normal" })),
                WindowOp::SetRect {
                    x,
                    y,
                    width,
                    height,
                } => {
                    let mut m = serde_json::Map::new();
                    m.insert("clientWindow".into(), json!(cw_id));
                    m.insert("state".into(), json!("normal"));
                    if let Some(v) = x {
                        m.insert("x".into(), json!(v));
                    }
                    if let Some(v) = y {
                        m.insert("y".into(), json!(v));
                    }
                    if let Some(v) = width {
                        m.insert("width".into(), json!(v));
                        self.viewport.0 = *v;
                    }
                    if let Some(v) = height {
                        m.insert("height".into(), json!(v));
                        self.viewport.1 = *v;
                    }
                    Some(Value::Object(m))
                }
            };
            if let Some(p) = params {
                let res = self.bidi.send("browser.setClientWindowState", p).await?;
                return Ok(json!({
                    "engine": "firefox",
                    "client_window": cw_id,
                    "state": res["state"].as_str().unwrap_or("normal"),
                    "x": res["x"].as_i64().unwrap_or(0),
                    "y": res["y"].as_i64().unwrap_or(0),
                    "width": res["width"].as_u64().unwrap_or(self.viewport.0 as u64),
                    "height": res["height"].as_u64().unwrap_or(self.viewport.1 as u64),
                }));
            }
        }
        Ok(json!({
            "engine": "firefox",
            "client_window": cw_id,
            "state": first["state"].as_str().unwrap_or("normal"),
            "x": first["x"].as_i64().unwrap_or(0),
            "y": first["y"].as_i64().unwrap_or(0),
            "width": first["width"].as_u64().unwrap_or(self.viewport.0 as u64),
            "height": first["height"].as_u64().unwrap_or(self.viewport.1 as u64),
        }))
    }

    pub async fn coverage_stop(&self) -> Result<Value, BidiError> {
        let js = farsite_runtime::build_coverage_stop_js("firefox");
        let raw = self.eval_in_context(&self.context_id, &js).await?;
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "engine": "firefox" })))
    }

    pub(super) async fn ensure_intercept(&self) -> Result<(), BidiError> {
        let mut slot = self.shared.intercept_id.lock().await;
        if slot.is_none() {
            let res = self
                .bidi
                .send(
                    "network.addIntercept",
                    json!({
                        "phases": ["beforeRequestSent"],
                        "contexts": [self.context_id]
                    }),
                )
                .await?;
            *slot = Some(
                res["intercept"]
                    .as_str()
                    .filter(|id| !id.is_empty())
                    .ok_or_else(|| BidiError::Protocol {
                        error: "missing_intercept".into(),
                        message: "network.addIntercept returned no intercept id".into(),
                    })?
                    .to_owned(),
            );
        }
        Ok(())
    }

    pub async fn capture_frame(
        &self,
        full_page: bool,
        clip: Option<Rect>,
    ) -> Result<RenderedFrame, BidiError> {
        let mut params = json!({
            "context": self.context_id,
            "origin": if full_page { "document" } else { "viewport" }
        });
        if let Some(r) = clip {
            params["clip"] = json!({
                "type": "box",
                "x": r.x,
                "y": r.y,
                "width": r.width.max(1.0),
                "height": r.height.max(1.0)
            });
        }
        let res = self.bidi.send("browsingContext.captureScreenshot", params).await?;
        let b64 = res["data"].as_str().ok_or_else(|| BidiError::Protocol {
            error: "missing_data".into(),
            message: "captureScreenshot returned no base64 data".into(),
        })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BidiError::Protocol {
                error: "base64_error".into(),
                message: e.to_string(),
            })?;
        decode_image_to_frame(&bytes).map_err(|e| BidiError::Protocol {
            error: "decode_error".into(),
            message: e.to_string(),
        })
    }

    pub async fn print_pdf(&self) -> Result<Vec<u8>, BidiError> {
        self.print_pdf_with_options(&PdfOptions::from_path("")).await
    }

    pub async fn print_pdf_with_options(&self, opts: &PdfOptions) -> Result<Vec<u8>, BidiError> {
        let mut params = json!({
            "context": self.context_id,
            "background": opts.print_background,
            "orientation": if opts.landscape { "landscape" } else { "portrait" },
        });
        if let Some(ref fmt) = opts.format {
            let (w, h) = match fmt.trim().to_ascii_lowercase().as_str() {
                "a4" => (21.0, 29.7),
                "legal" => (21.59, 35.56),
                "tabloid" => (27.94, 43.18),
                _ => (21.59, 27.94),
            };
            params["page"] = json!({ "width": w, "height": h });
        }
        if let Some(ref m) = opts.margin {
            let cm = farsite_runtime::parse_margin_cm(m);
            params["margin"] = json!({ "top": cm, "bottom": cm, "left": cm, "right": cm });
        }
        let res = self.bidi.send("browsingContext.print", params).await?;
        let b64 = res["data"].as_str().ok_or_else(|| BidiError::Protocol {
            error: "missing_data".into(),
            message: "browsingContext.print returned no PDF data".into(),
        })?;
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| BidiError::Protocol {
                error: "base64_error".into(),
                message: e.to_string(),
            })
    }

    pub async fn export_storage_state(&self) -> Result<FirefoxStorageState, BidiError> {
        let cookies = self.get_cookies().await.unwrap_or_default();

        let raw = self
            .eval_in_context(
                &self.context_id,
                "JSON.stringify({ origin: location.origin, local: Object.assign({}, localStorage), session: Object.assign({}, sessionStorage) })",
            )
            .await
            .unwrap_or_else(|_| "{}".into());
        let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        let local_storage = parsed["local"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let session_storage = parsed["session"]
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default();

        Ok(FirefoxStorageState {
            origin: parsed["origin"].as_str().unwrap_or("").to_string(),
            cookies,
            local_storage,
            session_storage,
        })
    }

    pub async fn diagnostics(&self) -> Value {
        let raw = self
            .eval_in_context(
                &self.context_id,
                farsite_runtime::DIAGNOSTICS_EVAL_JS,
            )
            .await
            .unwrap_or_else(|_| "{\"console\":[],\"js_errors\":[]}".into());
        let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        let failed: Vec<Value> = self
            .shared
            .network_history
            .lock()
            .await
            .iter()
            .filter(|e| e.failed || e.status >= 400)
            .map(|e| json!({ "id": e.id, "url": e.url, "status": e.status }))
            .collect();
        val["failed_requests"] = Value::Array(failed);
        val
    }

    pub async fn inline_scripts(&self) -> Vec<String> {
        self.eval_in_context(
            &self.context_id,
            "JSON.stringify(globalThis.__farsiteInlineScripts ? globalThis.__farsiteInlineScripts() : [])",
        )
        .await
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
    }

    pub async fn network_history(&self) -> Vec<BidiNetworkEntry> {
        self.shared.network_history.lock().await.clone()
    }

    /// Retrieve the response body for a recorded Firefox BiDi network request ID.
    /// Uses (1) mocked response body if fulfilled locally, (2) preload `fetch`/`XHR` body cache,
    /// or (3) `document.documentElement.outerHTML` fallback for the active document request.
    pub async fn get_response_body(&self, id: u64) -> Result<String, BidiError> {
        let entry = {
            let hist = self.shared.network_history.lock().await;
            hist.iter().find(|e| e.id == id).cloned()
        };
        let Some(entry) = entry else {
            return Err(BidiError::Protocol {
                error: "no such request".into(),
                message: format!("request id {id} not found"),
            });
        };
        if let Some(body) = entry.body {
            return Ok(body);
        }
        let url_js = serde_json::to_string(&entry.url).unwrap_or_else(|_| "\"\"".into());
        let method_js = serde_json::to_string(&entry.method).unwrap_or_else(|_| "\"GET\"".into());
        let expr = format!(
            "globalThis.__farsiteGetNetBody ? globalThis.__farsiteGetNetBody({url_js}, {method_js}) : JSON.stringify({{found:false,body:''}})"
        );
        if let Ok(raw) = self.eval_in_context(&self.context_id, &expr).await
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && val["found"].as_bool() == Some(true)
        {
            return Ok(val["body"].as_str().unwrap_or("").to_string());
        }
        let entry_base = entry.url.split('#').next().unwrap_or(&entry.url);
        let tab_base = self.url().split('#').next().unwrap_or(self.url());
        if entry_base == tab_base
            && let Ok(html) = self
                .eval_in_context(
                    &self.context_id,
                    "document.documentElement ? document.documentElement.outerHTML : ''",
                )
                .await
            && !html.is_empty()
        {
            return Ok(html);
        }
        Err(BidiError::Protocol {
            error: "unavailable".into(),
            message: format!(
                "response body for request {id} ({}) is unavailable in Firefox BiDi",
                entry.url
            ),
        })
    }

    pub async fn har_json(&self) -> Value {
        let entries: Vec<farsite_runtime::HarNetEntry> = self
            .network_history()
            .await
            .into_iter()
            .map(|e| farsite_runtime::HarNetEntry {
                method: e.method,
                url: e.url,
                status: e.status,
                http_version: e.http_version,
                mime_type: e.mime_type,
                request_headers: e.request_headers,
                response_headers: e.response_headers,
                body_text: None,
                duration_ms: None,
            })
            .collect();
        farsite_runtime::build_har_json("farsite-bidi", &entries)
    }
}

fn url_host(url: &str) -> String {
    if let Some(rest) = url.split("://").nth(1) {
        let host_port = rest.split('/').next().unwrap_or("localhost");
        return host_port.split(':').next().unwrap_or("localhost").to_string();
    }
    "localhost".to_string()
}

fn origin_from_url(url: &str) -> String {
    if let Some(scheme_end) = url.find("://") {
        let rest = &url[scheme_end + 3..];
        let origin_end = rest
            .find('/')
            .map(|p| scheme_end + 3 + p)
            .unwrap_or(url.len());
        return url[..origin_end].to_string();
    }
    url.to_string()
}
