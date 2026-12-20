//! WebKit networking, cookies, storage, emulation, screenshots, PDF, and diagnostics.

use super::{WebKitNetworkEntry, WebKitStorageState, WebKitTab, diag_err};
use crate::transport::WebKitError;
use base64::Engine as _;
use farsite_net::MockRule;
use farsite_paint::{RenderedFrame, decode_image_to_frame, encode_frame_as_pdf_with_options};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, HttpPolicy, PdfOptions,
    SnapshotRef, WindowOp,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;

impl WebKitTab {
    pub async fn inspect_node(
        &mut self,
        target: SnapshotRef,
        styles: bool,
        html: bool,
        _listeners: bool,
    ) -> Result<Value, ActionDiagnostic> {
        farsite_semantic::validate_target_in_snapshot(&self.snapshot, target)?;
        let (_, local) = farsite_runtime::split_frame_node_id(target.node_id);
        let expr = farsite_runtime::inspect_node_js(local, styles, html);
        let raw = self
            .eval_node(target.node_id, &expr)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({})))
    }

    pub async fn capture_frame(&self) -> Result<RenderedFrame, WebKitError> {
        self.capture_frame_with_options(false, None).await
    }

    pub async fn capture_frame_with_options(
        &self,
        full_page: bool,
        clip: Option<farsite_proto::Rect>,
    ) -> Result<RenderedFrame, WebKitError> {
        let val = if let Some(page) = &self.page {
            let (w, h) = if full_page {
                let size = page.evaluate("JSON.stringify([Math.max(document.documentElement.scrollWidth,innerWidth),Math.max(document.documentElement.scrollHeight,innerHeight)])",None,true).await?;
                serde_json::from_str::<(u32, u32)>(
                    size.as_str()
                        .ok_or_else(|| crate::pipe::transport("invalid document size"))?,
                )
                .map_err(|e| crate::pipe::transport(e.to_string()))?
            } else {
                self.viewport
            };
            let rect = clip.unwrap_or(farsite_proto::Rect {
                x: 0.0,
                y: 0.0,
                width: w as f32,
                height: h as f32,
            });
            let screenshot = page.target("Page.snapshotRect",json!({"x":rect.x.round() as i32,"y":rect.y.round() as i32,"width":rect.width.ceil().max(1.0) as u32,"height":rect.height.ceil().max(1.0) as u32,"coordinateSystem":if full_page {"Page"}else{"Viewport"},"format":"png"})).await?;
            screenshot["dataURL"].clone()
        } else {
            self.client.get(&self.session_id, "/screenshot").await?
        };
        let b64 = val.as_str().ok_or_else(|| WebKitError::Protocol {
            error: "missing_data".into(),
            message: "WebDriver /screenshot returned non-string".into(),
        })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.strip_prefix("data:image/png;base64,").unwrap_or(b64))
            .map_err(|e| WebKitError::Protocol {
                error: "base64_error".into(),
                message: e.to_string(),
            })?;
        decode_image_to_frame(&bytes).map_err(|e| WebKitError::Protocol {
            error: "decode_error".into(),
            message: e.to_string(),
        })
    }

    pub async fn print_pdf_with_options(&self, opts: &PdfOptions) -> Result<Vec<u8>, WebKitError> {
        let mut params = json!({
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
        if self.page.is_none()
            && let Ok(val) = self.client.post(&self.session_id, "/print", params).await
            && let Some(b64) = val.as_str()
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
        {
            return Ok(bytes);
        }
        // Fallback: rasterize screenshot and wrap as pure-Rust PDF 1.4 when driver lacks /print.
        let frame = self
            .capture_frame_with_options(self.page.is_some(), None)
            .await?;
        encode_frame_as_pdf_with_options(&frame, opts.format.as_deref(), opts.landscape, 0.0)
            .map_err(|e| WebKitError::Protocol {
                error: "pdf_error".into(),
                message: e.to_string(),
            })
    }

    pub async fn set_cookie(&self, name: &str, value: &str) -> Result<(), WebKitError> {
        let mut cookie = json!({ "name": name, "value": value, "path": "/" });
        if let Some(host) = url_host(&self.url) {
            cookie["domain"] = json!(host);
        }
        self.set_cookie_raw(&cookie).await
    }

    pub(super) async fn set_cookie_raw(&self, c: &Value) -> Result<(), WebKitError> {
        let (Some(name), Some(value)) = (c["name"].as_str(), c["value"].as_str()) else {
            return Err(crate::pipe::transport(
                "cookie requires a name and string value",
            ));
        };
        let domain = c["domain"]
            .as_str()
            .filter(|d| !d.is_empty())
            .map(str::to_string)
            .or_else(|| url_host(&self.url));
        let mut cookie =
            json!({"name":name,"value":value,"path":c["path"].as_str().unwrap_or("/")});
        if let Some(domain) = domain {
            cookie["domain"] = json!(domain);
        }
        for field in ["secure", "httpOnly", "sameSite", "partitionKey", "session"] {
            if let Some(v) = c.get(field) {
                cookie[field] = v.clone();
            }
        }
        let expiry = c["expiry"]
            .as_f64()
            .or_else(|| c["expires"].as_f64())
            .filter(|e| *e > 0.0);
        if let Some(page) = &self.page {
            if cookie["domain"].is_null() {
                return Err(crate::pipe::transport("cookie requires a domain"));
            }
            if let Some(expiry) = expiry {
                cookie["expires"] = json!(expiry * 1000.0);
            }
            if c["session"].is_null() {
                cookie["session"] = json!(expiry.is_none());
            }
            if let Some(site) = cookie["sameSite"].as_str() {
                cookie["sameSite"] = json!(match site.to_ascii_lowercase().as_str() {
                    "strict" => "Strict",
                    "lax" => "Lax",
                    _ => "None",
                });
            }
            page.context_call("Playwright.setCookies", json!({"cookies":[cookie]}))
                .await?;
        } else {
            if let Some(expiry) = expiry {
                cookie["expiry"] = json!(expiry as u64);
            }
            self.client
                .post(&self.session_id, "/cookie", json!({"cookie":cookie}))
                .await?;
        }
        Ok(())
    }

    pub async fn get_cookies(&self) -> Result<Vec<Value>, WebKitError> {
        if let Some(page) = &self.page {
            let result = page
                .context_call("Playwright.getAllCookies", json!({}))
                .await?;
            let mut cookies = result["cookies"]
                .as_array()
                .cloned()
                .ok_or_else(|| crate::pipe::transport("missing cookies"))?;
            for cookie in &mut cookies {
                if let Some(ms) = cookie["expires"].as_f64() {
                    cookie["expires"] = json!(if cookie["session"] == true {
                        -1.0
                    } else {
                        ms / 1000.0
                    });
                }
            }
            return Ok(cookies);
        }
        let val = self.client.get(&self.session_id, "/cookie").await?;
        Ok(val.as_array().cloned().unwrap_or_default())
    }

    pub async fn delete_cookie(&self, name: &str) -> Result<(), WebKitError> {
        if let Some(page) = &self.page {
            let cookies = page
                .context_call("Playwright.getAllCookies", json!({}))
                .await?;
            let mut expired = Vec::new();
            for mut cookie in cookies["cookies"].as_array().cloned().unwrap_or_default() {
                if cookie["name"] == name {
                    cookie["expires"] = json!(1);
                    cookie["session"] = json!(false);
                    expired.push(cookie);
                }
            }
            if !expired.is_empty() {
                page.context_call("Playwright.setCookies", json!({"cookies":expired}))
                    .await?;
            }
            return Ok(());
        }
        let _ = self
            .client
            .delete(&self.session_id, &format!("/cookie/{name}"))
            .await?;
        Ok(())
    }

    pub async fn clear_cookies(&self) -> Result<(), WebKitError> {
        if let Some(page) = &self.page {
            page.context_call("Playwright.deleteAllCookies", json!({}))
                .await?;
            return Ok(());
        }
        let _ = self.client.delete(&self.session_id, "/cookie").await?;
        Ok(())
    }

    pub async fn export_storage_state(&mut self) -> Result<WebKitStorageState, WebKitError> {
        let cookies = self.get_cookies().await?;
        let raw = self
            .eval("JSON.stringify({ origin: location.origin, local: Object.assign({}, localStorage), session: Object.assign({}, sessionStorage) })")
            .await
            .unwrap_or_else(|_| "{}".into());
        let val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        let map_obj = |v: &Value| -> BTreeMap<String, String> {
            v.as_object()
                .map(|m| {
                    m.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
                        .collect()
                })
                .unwrap_or_default()
        };
        Ok(WebKitStorageState {
            origin: val["origin"].as_str().unwrap_or("").to_string(),
            cookies,
            local_storage: map_obj(&val["local"]),
            session_storage: map_obj(&val["session"]),
            origins: Vec::new(),
        })
    }

    pub(super) async fn apply_storage_state(
        &mut self,
        st: &WebKitStorageState,
    ) -> Result<(), WebKitError> {
        for c in &st.cookies {
            self.set_cookie_raw(c).await?;
        }
        if !st.origin.is_empty() && self.eval("location.origin").await? != st.origin {
            return Err(crate::pipe::transport(
                "storage state origin does not match current page",
            ));
        }
        for (k, v) in &st.local_storage {
            let kj = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into());
            let vj = serde_json::to_string(v).unwrap_or_else(|_| "\"\"".into());
            self.eval(&format!("localStorage.setItem({kj}, {vj})"))
                .await?;
        }
        for (k, v) in &st.session_storage {
            let kj = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into());
            let vj = serde_json::to_string(v).unwrap_or_else(|_| "\"\"".into());
            self.eval(&format!("sessionStorage.setItem({kj}, {vj})"))
                .await?;
        }
        Ok(())
    }

    pub async fn emulate(&mut self, cfg: &EmulateConfig) -> Result<(), WebKitError> {
        if let Some(page) = &self.page {
            if let Some(viewport) = cfg.viewport {
                self.viewport = viewport;
            }
            let settings = {
                let mut state = page.state.lock().unwrap();
                merge_emulation(&mut state.settings.emulation, cfg);
                state.settings.viewport = self.viewport;
                state.settings.clone()
            };
            page.set_metrics(&settings).await?;
            let target = page.state.lock().unwrap().target.clone();
            page.apply_target_emulation(&target, &settings.emulation)
                .await?;
            if let Some(locale) = &cfg.locale {
                page.context_call("Playwright.setLanguages", json!({"languages":[locale]}))
                    .await?;
            }
            if let Some((latitude, longitude)) = cfg.geolocation {
                page.context_call("Playwright.setGeolocationOverride",json!({"geolocation":{"timestamp":0,"latitude":latitude,"longitude":longitude,"accuracy":0}})).await?;
            }
            if let Some(landscape) = cfg.landscape {
                page.proxy(
                    "Emulation.setOrientationOverride",
                    json!({"angle":if landscape {90}else{0}}),
                )
                .await?;
            }
            if cfg.clear_permissions {
                page.proxy("Emulation.resetPermissions", json!({})).await?;
            }
            if !cfg.grant_permissions.is_empty() {
                let origin = reqwest::Url::parse(&self.url)
                    .map_err(|e| crate::pipe::transport(e.to_string()))?
                    .origin()
                    .ascii_serialization();
                page.proxy(
                    "Emulation.grantPermissions",
                    json!({"origin":origin,"permissions":cfg.grant_permissions}),
                )
                .await?;
            }
            return Ok(());
        }
        if let Some((w, h)) = cfg.viewport {
            self.viewport = (w, h);
            let _ = self
                .client
                .post(
                    &self.session_id,
                    "/window/rect",
                    json!({ "width": w, "height": h }),
                )
                .await;
        }
        let patch = farsite_runtime::build_browser_emulation_js(cfg);
        if !patch.is_empty() {
            let _ = self.execute_sync(&patch).await;
        }
        Ok(())
    }

    pub fn set_dialog_policy(&mut self, action: DialogAction, prompt: Option<String>) {
        self.dialog_policy = (action, prompt);
        if let Some(page) = &self.page {
            page.state.lock().unwrap().settings.dialog = self.dialog_policy.clone();
        }
    }

    pub async fn set_http_policy(&mut self, policy: HttpPolicy) {
        self.http_policy = policy;
        let _ = self.apply_network_shims().await;
    }

    pub async fn add_mock(&mut self, rule: MockRule) -> Result<(), WebKitError> {
        if let Some(page) = &self.page {
            let (before, after) = {
                let mut state = page.state.lock().unwrap();
                let before = state.settings.routes.clone();
                state.settings.routes.add_rule(rule.clone());
                (before, state.settings.routes.clone())
            };
            if let Err(e) = page.change_response_patterns(&before, &after).await {
                page.state.lock().unwrap().settings.routes = before;
                return Err(e);
            }
        }
        self.mocks.push(rule);
        self.apply_network_shims().await
    }

    pub fn list_mocks(&self) -> Vec<MockRule> {
        self.mocks.clone()
    }

    pub async fn route_hits(&mut self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
        if let Some(page) = &self.page {
            return page
                .state
                .lock()
                .unwrap()
                .settings
                .routes
                .route_hits(url_pattern);
        }
        let raw = self
            .eval(farsite_runtime::ROUTE_HITS_EVAL_JS)
            .await
            .unwrap_or_else(|_| "{}".into());
        let map: BTreeMap<String, usize> = serde_json::from_str(&raw).unwrap_or_default();
        match url_pattern {
            Some(pat) if !pat.is_empty() => {
                let mut out = BTreeMap::new();
                out.insert(pat.to_string(), map.get(pat).copied().unwrap_or(0));
                out
            }
            _ => map,
        }
    }

    pub async fn unroute(&mut self, url_pattern: Option<&str>) -> usize {
        if let Some(page) = &self.page {
            let (before, after, count) = {
                let mut state = page.state.lock().unwrap();
                let before = state.settings.routes.clone();
                let count = state.settings.routes.unroute(url_pattern);
                (before, state.settings.routes.clone(), count)
            };
            if page
                .change_response_patterns(&before, &after)
                .await
                .is_err()
            {
                page.state.lock().unwrap().settings.routes = before;
                return 0;
            }
            self.mocks = after.rules().to_vec();
            return count;
        }
        let before = self.mocks.len();
        match url_pattern {
            Some(pat) if !pat.is_empty() => {
                self.mocks.retain(|m| m.url_pattern != pat);
                let pat_js = serde_json::to_string(pat).unwrap_or_else(|_| "\"\"".into());
                let _ = self
                    .eval(&format!(
                        "globalThis.__farsiteClearRouteHits && globalThis.__farsiteClearRouteHits({pat_js})"
                    ))
                    .await;
            }
            _ => {
                self.mocks.clear();
                let _ = self
                    .eval("globalThis.__farsiteClearRouteHits && globalThis.__farsiteClearRouteHits()")
                    .await;
            }
        }
        let _ = self.apply_network_shims().await;
        before.saturating_sub(self.mocks.len())
    }

    pub async fn vitals(&mut self) -> Result<Value, WebKitError> {
        let raw = self.eval(farsite_runtime::VITALS_EVAL_JS).await?;
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({})))
    }

    pub async fn memory_metrics(&mut self) -> Result<Value, WebKitError> {
        let raw = self.eval(farsite_runtime::MEMORY_METRICS_EVAL_JS).await?;
        let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        val["engine"] = json!("webkit");
        Ok(val)
    }

    pub async fn window_op(&mut self, op: &WindowOp) -> Result<Value, WebKitError> {
        if let Some(page) = &self.page {
            match op {
                WindowOp::SetRect { width, height, .. } => {
                    self.viewport = (
                        width.unwrap_or(self.viewport.0),
                        height.unwrap_or(self.viewport.1),
                    );
                    let settings = {
                        let mut state = page.state.lock().unwrap();
                        state.settings.viewport = self.viewport;
                        state.settings.clone()
                    };
                    page.set_metrics(&settings).await?;
                }
                WindowOp::Get | WindowOp::Restore => {}
                _ => {
                    return Err(crate::pipe::transport(
                        "window state is unavailable in inspector mode",
                    ));
                }
            }
            return Ok(
                json!({"engine":"webkit","state":"normal","x":0,"y":0,"width":self.viewport.0,"height":self.viewport.1}),
            );
        }
        let (state, rect_val) = match op {
            WindowOp::Get => (
                "normal",
                self.client.get(&self.session_id, "/window/rect").await?,
            ),
            WindowOp::Maximize => (
                "maximized",
                self.client
                    .post(&self.session_id, "/window/maximize", json!({}))
                    .await?,
            ),
            WindowOp::Minimize => (
                "minimized",
                self.client
                    .post(&self.session_id, "/window/minimize", json!({}))
                    .await?,
            ),
            WindowOp::Fullscreen => (
                "fullscreen",
                self.client
                    .post(&self.session_id, "/window/fullscreen", json!({}))
                    .await?,
            ),
            WindowOp::Restore => (
                "normal",
                self.client
                    .post(
                        &self.session_id,
                        "/window/rect",
                        json!({ "width": self.viewport.0, "height": self.viewport.1 }),
                    )
                    .await?,
            ),
            WindowOp::SetRect {
                x,
                y,
                width,
                height,
            } => {
                let mut body = serde_json::Map::new();
                if let Some(v) = x {
                    body.insert("x".into(), json!(v));
                }
                if let Some(v) = y {
                    body.insert("y".into(), json!(v));
                }
                if let Some(v) = width {
                    body.insert("width".into(), json!(v));
                    self.viewport.0 = *v;
                }
                if let Some(v) = height {
                    body.insert("height".into(), json!(v));
                    self.viewport.1 = *v;
                }
                (
                    "normal",
                    self.client
                        .post(&self.session_id, "/window/rect", Value::Object(body))
                        .await?,
                )
            }
        };
        let w = rect_val["width"].as_u64().unwrap_or(self.viewport.0 as u64);
        let h = rect_val["height"]
            .as_u64()
            .unwrap_or(self.viewport.1 as u64);
        self.viewport = (w as u32, h as u32);
        Ok(json!({
            "engine": "webkit",
            "state": state,
            "x": rect_val["x"].as_i64().unwrap_or(0),
            "y": rect_val["y"].as_i64().unwrap_or(0),
            "width": w,
            "height": h,
        }))
    }

    pub async fn set_extra_headers(
        &mut self,
        headers: Vec<(String, String)>,
    ) -> Result<(), WebKitError> {
        self.extra_headers = headers;
        if let Some(page) = &self.page {
            page.state.lock().unwrap().settings.auth_origin = reqwest::Url::parse(&self.url)
                .ok()
                .map(|u| u.origin().ascii_serialization());
        }
        self.apply_network_shims().await
    }

    pub async fn add_init_script(&mut self, script: String) {
        self.init_scripts.push(script.clone());
        if self.page.is_some() {
            let _ = self.update_bootstrap().await;
        } else {
            let _ = self.execute_sync(&script).await;
        }
    }

    pub fn clear_init_scripts(&mut self) {
        self.init_scripts.clear();
        if let Some(page) = &self.page {
            let source = super::bootstrap_script(&[]);
            let mut state = page.state.lock().unwrap();
            state.settings.bootstrap = source.clone();
            page.pipe.notify_target(
                &page.id,
                &state.target,
                "Page.setBootstrapScript",
                json!({"source":source}),
            );
        }
    }

    pub async fn network_history(&mut self) -> Vec<WebKitNetworkEntry> {
        if let Some(page) = &self.page {
            return page
                .state
                .lock()
                .unwrap()
                .requests
                .values()
                .cloned()
                .collect();
        }
        let raw = self
            .eval("JSON.stringify(globalThis.__farsiteWkNet || [])")
            .await
            .unwrap_or_else(|_| "[]".into());
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub async fn get_response_body(&mut self, id: u64) -> Result<String, WebKitError> {
        let hist = self.network_history().await;
        let Some(entry) = hist.into_iter().find(|e| e.id == id) else {
            return Err(WebKitError::Protocol {
                error: "no such request".into(),
                message: format!("request id {id} not found"),
            });
        };
        if let Some(body) = entry.body {
            return Ok(body);
        }
        if let Some(page) = &self.page {
            let key = page
                .state
                .lock()
                .unwrap()
                .request_ids
                .iter()
                .find(|(_, entry_id)| **entry_id == id)
                .map(|(key, _)| key.clone())
                .ok_or_else(|| crate::pipe::transport(format!("request {id} is unavailable")))?;
            let result = page
                .pipe
                .target(
                    &page.id,
                    &key.0,
                    "Network.getResponseBody",
                    json!({"requestId":key.1}),
                )
                .await?;
            return result["body"].as_str().map(str::to_string).ok_or_else(|| {
                crate::pipe::transport(format!("response body for {id} is unavailable"))
            });
        }
        let u_json = serde_json::to_string(&entry.url).unwrap_or_else(|_| "\"\"".into());
        let m_json = serde_json::to_string(&entry.method).unwrap_or_else(|_| "\"GET\"".into());
        if let Ok(raw) = self
            .eval(&format!(
                "globalThis.__farsiteGetNetBody ? globalThis.__farsiteGetNetBody({u_json}, {m_json}) : JSON.stringify({{found:false}})"
            ))
            .await
            && let Ok(val) = serde_json::from_str::<Value>(&raw)
            && val["found"].as_bool() == Some(true)
        {
            return Ok(val["body"].as_str().unwrap_or("").to_string());
        }
        self.eval("document.documentElement ? document.documentElement.outerHTML : ''")
            .await
    }

    pub async fn diagnostics(&mut self) -> Value {
        let raw = self
            .eval(farsite_runtime::DIAGNOSTICS_EVAL_JS)
            .await
            .unwrap_or_else(|_| "{\"console\":[],\"js_errors\":[]}".into());
        let mut val: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({}));
        let failed: Vec<Value> = self
            .network_history()
            .await
            .into_iter()
            .filter(|e| e.failed || e.status >= 400)
            .map(|e| json!({ "id": e.id, "url": e.url, "status": e.status }))
            .collect();
        val["failed_requests"] = Value::Array(failed);
        val
    }

    pub async fn inline_scripts(&mut self) -> Vec<String> {
        let raw = self
            .eval("JSON.stringify(globalThis.__farsiteInlineScripts ? globalThis.__farsiteInlineScripts() : [])")
            .await
            .unwrap_or_else(|_| "[]".into());
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub async fn har_json(&mut self) -> Value {
        let entries: Vec<farsite_runtime::HarNetEntry> = self
            .network_history()
            .await
            .into_iter()
            .map(|e| farsite_runtime::HarNetEntry {
                method: e.method,
                url: e.url,
                status: e.status,
                http_version: "HTTP/1.1".into(),
                mime_type: e.mime_type,
                request_headers: e.request_headers,
                response_headers: e.response_headers,
                body_text: e.body,
                body_base64: None,
                duration_ms: None,
            })
            .collect();
        farsite_runtime::build_har_json("farsite-webkit", &entries)
    }

    pub async fn coverage_stop(&mut self) -> Result<Value, WebKitError> {
        let js = farsite_runtime::build_coverage_stop_js("webkit");
        let raw = self.eval(&js).await?;
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "engine": "webkit" })))
    }
}

fn url_host(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?.split(':').next()?;
    if host.is_empty() {
        None
    } else {
        Some(host.to_ascii_lowercase())
    }
}

fn merge_emulation(base: &mut EmulateConfig, update: &EmulateConfig) {
    let mut merged = serde_json::to_value(&*base).expect("emulation serializes");
    if let Some(fields) = serde_json::to_value(update)
        .expect("emulation serializes")
        .as_object()
    {
        for (key, value) in fields {
            if !value.is_null() {
                merged[key] = value.clone();
            }
        }
    }
    *base = serde_json::from_value(merged).expect("valid emulation configuration");
}
