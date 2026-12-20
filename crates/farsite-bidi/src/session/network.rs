//! W3C BiDi networking, cookies, storage, emulation, coverage, screenshots, and PDF.

use super::{BidiNetworkEntry, FirefoxTab, diag_err};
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
        {
            let mut origin = self.shared.auth_origin.lock().await;
            if origin.is_empty() || origin.as_str() == "null" {
                *origin = crate::transport::http_origin(self.url());
            }
        }
        self.ensure_auth_intercept().await?;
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
            if cookie["value"]["type"] == "string" {
                cookie["value"] = json!(cookie["value"]["value"].as_str().unwrap_or(""));
            } else if cookie["value"]["type"] == "base64" {
                let raw = cookie["value"]["value"].as_str().unwrap_or("");
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(raw)
                    .map_err(|e| BidiError::Protocol {
                        error: "invalid cookie".into(),
                        message: e.to_string(),
                    })?;
                if let Ok(text) = String::from_utf8(bytes) {
                    cookie["value"] = json!(text);
                }
            }
            if res["partitionKey"].is_object() && cookie.get("partitionKey").is_none() {
                cookie["partitionKey"] = res["partitionKey"].clone();
            }
        }
        Ok(cookies)
    }

    pub(super) async fn set_cookie_raw(&self, cookie: &Value) -> Result<(), BidiError> {
        let mut cookie = cookie.clone();
        let mut partition = json!({"type":"storageKey", "userContext":self.user_context});
        // A restored checkpoint can belong to a new user context.
        if let Some(key) = cookie
            .as_object_mut()
            .and_then(|obj| obj.remove("partitionKey"))
            && let Some(origin) = key["sourceOrigin"].as_str()
        {
            partition["sourceOrigin"] = json!(origin);
        }
        if let Some(value) = cookie["value"].as_str() {
            cookie["value"] = json!({ "type": "string", "value": value });
        }
        self.bidi
            .send(
                "storage.setCookie",
                json!({"cookie":cookie,"partition":partition}),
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
        if !target.matches_snapshot(&self.last_snapshot) {
            return Err(diag_err(
                DiagnosticCode::StaleRef,
                format!("stale ref {target}"),
            ));
        }
        let raw_node = self
            .last_snapshot
            .nodes
            .iter()
            .find(|n| n.id == target.node_id)
            .ok_or_else(|| diag_err(DiagnosticCode::Detached, format!("detached ref {target}")))?;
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
        if !parsed.is_object() || parsed.get("tag").is_none() {
            return Err(diag_err(
                DiagnosticCode::Detached,
                format!("detached ref {target}"),
            ));
        }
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
            state.viewport = Some((w, h));
            self.emulate_state.viewport = state.viewport;
            self.emulate_state.dpr = state.dpr;
            self.emulate_state.landscape = state.landscape;
        }
        if let Some((lat, lon)) = cfg.geolocation {
            self.bidi
                .send(
                    "emulation.setGeolocationOverride",
                    json!({
                        "contexts": [self.context_id],
                        "coordinates": { "latitude": lat, "longitude": lon, "accuracy": 10 }
                    }),
                )
                .await?;
            self.emulate_state.geolocation = state.geolocation;
        }
        if let Some(ref tz) = cfg.timezone {
            self.bidi
                .send(
                    "emulation.setTimezoneOverride",
                    json!({ "contexts": [self.context_id], "timezone": tz }),
                )
                .await?;
            self.emulate_state.timezone = state.timezone.clone();
        }
        if let Some(ref loc) = cfg.locale {
            self.bidi
                .send(
                    "emulation.setLocaleOverride",
                    json!({ "contexts": [self.context_id], "locale": loc }),
                )
                .await?;
            self.emulate_state.locale = state.locale.clone();
        }
        if let Some(ref ua) = cfg.user_agent {
            self.bidi
                .send(
                    "emulation.setUserAgentOverride",
                    json!({ "contexts": [self.context_id], "userAgent": ua }),
                )
                .await?;
            self.emulate_state.user_agent = state.user_agent.clone();
        }
        if let Some(offline) = cfg.offline {
            let previous = self.shared.offline.swap(offline, Ordering::SeqCst);
            if offline && let Err(err) = self.ensure_intercept().await {
                self.shared.offline.store(previous, Ordering::SeqCst);
                self.emulate_state.offline = previous_offline;
                return Err(err);
            }
            self.emulate_state.offline = state.offline;
        }
        if let Some(ref throttle) = cfg.throttle {
            let latency_ms = match throttle.to_ascii_lowercase().as_str() {
                "slow3g" | "slow-3g" => 400,
                "fast3g" | "fast-3g" | "3g" => 150,
                "4g" => 20,
                "none" | "off" => 0,
                other => other.parse::<u64>().unwrap_or(0),
            };
            if latency_ms > 0 {
                self.ensure_intercept().await?;
            }
            self.shared
                .throttle_latency_ms
                .store(latency_ms, Ordering::SeqCst);
            self.emulate_state.throttle = state.throttle.clone();
        }
        if !cfg.grant_permissions.is_empty() {
            let origin = origin_from_url(&self.last_snapshot.url);
            for perm in &cfg.grant_permissions {
                self.bidi
                    .send(
                        "permissions.setPermission",
                        json!({
                            "descriptor":{"name":perm}, "state":"granted",
                            "origin":origin, "userContext":self.user_context
                        }),
                    )
                    .await?;
                self.granted_permissions
                    .entry(origin.clone())
                    .or_default()
                    .insert(perm.clone());
            }
        }
        if cfg.clear_permissions {
            // Include standard permission descriptors and any additional names granted on
            // this tab, across all origins on which the tab previously granted permissions.
            let origin = origin_from_url(self.url());
            let names = self.granted_permissions.entry(origin).or_default();
            names.extend(
                [
                    "accelerometer",
                    "ambient-light-sensor",
                    "background-sync",
                    "camera",
                    "clipboard-read",
                    "clipboard-write",
                    "display-capture",
                    "geolocation",
                    "gyroscope",
                    "magnetometer",
                    "microphone",
                    "midi",
                    "notifications",
                    "payment-handler",
                    "persistent-storage",
                    "push",
                    "screen-wake-lock",
                    "storage-access",
                    "top-level-storage-access",
                    "window-management",
                    "local-fonts",
                    "speaker-selection",
                    "idle-detection",
                    "periodic-background-sync",
                    "bluetooth",
                    "nfc",
                    "xr-spatial-tracking",
                    "fullscreen",
                    "serial",
                    "usb",
                    "hid",
                    "compute-pressure",
                    "publickey-credentials-create",
                    "publickey-credentials-get",
                ]
                .into_iter()
                .map(str::to_owned),
            );
            let mut errors = Vec::new();
            for (origin, names) in &mut self.granted_permissions {
                let mut reset = Vec::new();
                for perm in names.iter() {
                    match self
                        .bidi
                        .send(
                            "permissions.setPermission",
                            json!({
                                "descriptor":{"name":perm}, "state":"prompt",
                                "origin":origin, "userContext":self.user_context
                            }),
                        )
                        .await
                    {
                        Ok(_) => reset.push(perm.clone()),
                        Err(err) => errors.push(format!("{perm}: {err}")),
                    }
                }
                for perm in reset {
                    names.remove(&perm);
                }
            }
            self.granted_permissions
                .retain(|_, names| !names.is_empty());
            if !errors.is_empty() {
                return Err(BidiError::Protocol {
                    error: "permission reset failed".into(),
                    message: errors.join("; "),
                });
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
            let patch = farsite_runtime::build_browser_emulation_js(&state);
            self.bidi
                .send(
                    "script.addPreloadScript",
                    json!({
                        "functionDeclaration": format!("() => {{ {patch} }}"),
                        "contexts": [self.context_id]
                    }),
                )
                .await?;
            self.eval_in_context(&self.context_id, &patch).await?;
            self.emulate_state.is_mobile = state.is_mobile;
            self.emulate_state.has_touch = state.has_touch;
            self.emulate_state.color_scheme = state.color_scheme;
            self.emulate_state.reduced_motion = state.reduced_motion;
            self.emulate_state.prefers_contrast = state.prefers_contrast;
            self.emulate_state.forced_colors = state.forced_colors;
            self.emulate_state.media = state.media;
            self.emulate_state.cpu_throttle = state.cpu_throttle;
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
        let mut routes = self.shared.interceptor.lock().await;
        self.ensure_intercept().await?;
        if rule.stage == InterceptStage::Response {
            self.ensure_response_intercept().await?;
        }
        routes.add_rule(rule);
        Ok(())
    }

    pub async fn list_mocks(&self) -> Vec<MockRule> {
        self.shared.interceptor.lock().await.rules().to_vec()
    }

    pub async fn unmatched_requests(&self) -> Vec<String> {
        self.shared.interceptor.lock().await.unmatched_requests().to_vec()
    }

    pub async fn route_hits(&self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
        self.shared.interceptor.lock().await.route_hits(url_pattern)
    }

    pub async fn unroute(&self, url_pattern: Option<&str>) -> usize {
        self.shared.interceptor.lock().await.unroute(url_pattern)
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
        let tree = self
            .bidi
            .send("browsingContext.getTree", json!({ "root": self.context_id, "maxDepth": 0 }))
            .await?;
        let cw_id = tree["contexts"]
            .as_array()
            .and_then(|contexts| contexts.iter().find(|context| context["context"] == self.context_id))
            .and_then(|context| context["clientWindow"].as_str())
            .unwrap_or("")
            .to_string();
        let windows = self.bidi.send("browser.getClientWindows", json!({})).await?;
        let first = windows["clientWindows"]
            .as_array()
            .and_then(|items| items.iter().find(|item| item["clientWindow"] == cw_id))
            .cloned()
            .unwrap_or_else(|| json!({}));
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
        self.install_intercept("beforeRequestSent", &self.shared.intercept_id)
            .await
    }

    pub(super) async fn ensure_response_intercept(&self) -> Result<(), BidiError> {
        self.install_intercept("responseStarted", &self.shared.response_intercept_id)
            .await
    }

    pub(super) async fn ensure_auth_intercept(&self) -> Result<(), BidiError> {
        let has_auth = self
            .shared
            .extra_headers
            .lock()
            .await
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
        if (!has_auth && self.bidi.proxy_credentials.is_none())
            || self.shared.auth_intercept_id.lock().await.is_some()
        {
            return Ok(());
        }
        self.bidi
            .send(
                "session.subscribe",
                json!({"events":["network.authRequired"]}),
            )
            .await?;
        self.install_intercept("authRequired", &self.shared.auth_intercept_id)
            .await
    }

    async fn install_intercept(
        &self,
        phase: &str,
        slot: &tokio::sync::Mutex<Option<String>>,
    ) -> Result<(), BidiError> {
        let mut slot = slot.lock().await;
        if slot.is_none() {
            let res = self
                .bidi
                .send(
                    "network.addIntercept",
                    json!({
                        "phases": [phase], "contexts": [self.context_id]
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

    pub(super) async fn install_collectors(&self) {
        for (kind, slot) in [
            ("request", &self.shared.request_collector),
            ("response", &self.shared.response_collector),
        ] {
            match self.bidi.send("network.addDataCollector", json!({
                "dataTypes":[kind], "maxEncodedDataSize":262144, "contexts":[self.context_id]
            })).await {
                Ok(result) if result["collector"].is_string() => {
                    *slot.lock().await = result["collector"].as_str().map(str::to_owned);
                }
                result => {
                    super::events::record_network_error(&self.shared,
                        format!("{kind} body collector unavailable: {result:?}")).await;
                }
            }
        }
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
        let res = self
            .bidi
            .send_context_retry("browsingContext.captureScreenshot", params)
            .await?;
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
        let params = print_pdf_params(&self.context_id, opts);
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

    pub async fn diagnostics(&self) -> Value {
        let raw = self
            .eval_in_context(
                &self.context_id,
                farsite_runtime::DIAGNOSTICS_EVAL_JS,
            )
            .await
            .unwrap_or_else(|_| "{\"console\":[],\"js_errors\":[]}".into());
        let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        if !val.is_object() {
            val = json!({});
        }
        let mut console = self.shared.console.lock().await.clone();
        if let Some(logs) = val["console"].as_array() {
            for log in logs {
                if !console.iter().any(|native| {
                    native["level"] == log["level"] && native["message"] == log["message"]
                }) {
                    console.push(log.clone());
                }
            }
        }
        let mut errors = self.shared.js_errors.lock().await.clone();
        if let Some(logs) = val["js_errors"].as_array() {
            for log in logs.iter().filter_map(Value::as_str) {
                if !errors.iter().any(|native| native == log) {
                    errors.push(log.to_owned());
                }
            }
        }
        val["console"] = json!(console);
        val["js_errors"] = json!(errors);
        let failed: Vec<Value> = self
            .shared
            .network_history
            .lock()
            .await
            .iter()
            .filter(|e| e.failed || e.status >= 400)
            .map(|e| {
                let mut failed = json!({ "id": e.id, "url": e.url, "status": e.status });
                if let Some(error) = &e.error_text {
                    failed["error"] = json!(error);
                }
                failed
            })
            .collect();
        val["failed_requests"] = Value::Array(failed);
        val["network_history_metadata"] = self.network_history_metadata().await;
        val["network_errors"] = json!(*self.shared.network_errors.lock().await);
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

    pub async fn network_history_metadata(&self) -> Value {
        use std::sync::atomic::Ordering;
        json!({
            "evicted": self.shared.history_evicted.load(Ordering::Relaxed),
            "events_lost": self.shared.events_lost.load(Ordering::Relaxed),
        })
    }

    pub async fn network_history(&self) -> Vec<BidiNetworkEntry> {
        self.shared.network_history.lock().await.clone()
    }

    /// Retrieve the response body for a recorded Firefox BiDi network request ID.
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
        if let Some(body) = entry.body.or(entry.body_base64) {
            return Ok(body);
        }
        Err(BidiError::Protocol {
            error: "unavailable".into(),
            message: format!("response body for request {id} is unavailable in Firefox BiDi"),
        })
    }

    pub async fn har_json(&self) -> Value {
        self.export_har().await
    }

    pub async fn export_har(&self) -> Value {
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
                body_text: e.body,
                body_base64: e.body_base64,
                duration_ms: None,
                started_date_time: None,
                request_post_data: e.request_body,
                timings: None,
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

fn print_pdf_params(context_id: &str, opts: &PdfOptions) -> Value {
    let mut params = json!({
        "context": context_id,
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
    if let Some(ref margin) = opts.margin {
        let cm = farsite_runtime::parse_margin_cm(margin);
        params["margin"] = json!({ "top": cm, "bottom": cm, "left": cm, "right": cm });
    }
    if let Some(ranges) = opts.page_ranges.as_deref() {
        let ranges = ranges.split(',').map(str::trim).filter(|range| !range.is_empty()).collect::<Vec<_>>();
        params["pageRanges"] = json!(ranges);
    }
    if let Some(scale) = opts.scale {
        params["scale"] = json!(scale);
    }
    params
}

#[cfg(test)]
mod pdf_params_tests {
    use super::*;

    #[test]
    fn print_pdf_params_trim_page_ranges_and_include_scale() {
        let mut opts = PdfOptions::from_path("");
        opts.page_ranges = Some(" 1-3, , 5 ".into());
        opts.scale = Some(0.8);
        let params = print_pdf_params("ctx", &opts);
        assert_eq!(params["pageRanges"], json!(["1-3", "5"]));
        assert!((params["scale"].as_f64().unwrap() - 0.8).abs() < 1e-6);
    }
}
