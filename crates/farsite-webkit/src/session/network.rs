//! W3C WebDriver networking, cookies, storage, emulation, screenshots, PDF, and diagnostics.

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
        let expr = farsite_runtime::inspect_node_js(target.node_id, styles, html);
        let raw = self
            .eval(&expr)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({})))
    }

    pub async fn capture_frame(&self) -> Result<RenderedFrame, WebKitError> {
        let val = self.client.get(&self.session_id, "/screenshot").await?;
        let b64 = val.as_str().ok_or_else(|| WebKitError::Protocol {
            error: "missing_data".into(),
            message: "WebDriver /screenshot returned non-string".into(),
        })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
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
        if let Ok(val) = self.client.post(&self.session_id, "/print", params).await
            && let Some(b64) = val.as_str()
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
        {
            return Ok(bytes);
        }
        // Fallback: rasterize screenshot and wrap as pure-Rust PDF 1.4 when driver lacks /print.
        let frame = self.capture_frame().await?;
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
        let _ = self
            .client
            .post(&self.session_id, "/cookie", json!({ "cookie": cookie }))
            .await?;
        let stored = self
            .get_cookies()
            .await
            .is_ok_and(|list| list.iter().any(|c| c["name"].as_str() == Some(name)));
        if !stored {
            let line = serde_json::to_string(&format!("{name}={value}; path=/"))
                .unwrap_or_else(|_| "\"\"".into());
            let _ = self
                .execute_sync(&format!("document.cookie = {line}; return true;"))
                .await;
        }
        Ok(())
    }

    async fn set_cookie_raw(&self, c: &Value) -> Result<(), WebKitError> {
        let (Some(name), Some(value)) = (c["name"].as_str(), c["value"].as_str()) else {
            return Ok(());
        };
        let path = c["path"].as_str().unwrap_or("/");
        let mut obj = serde_json::Map::new();
        obj.insert("name".into(), json!(name));
        obj.insert("value".into(), json!(value));
        obj.insert("path".into(), json!(path));
        if let Some(dom) = c["domain"].as_str().filter(|d| !d.is_empty()) {
            obj.insert("domain".into(), json!(dom));
        } else if let Some(host) = url_host(&self.url) {
            obj.insert("domain".into(), json!(host));
        }
        if let Some(s) = c["secure"].as_bool() {
            obj.insert("secure".into(), json!(s));
        }
        if let Some(h) = c["httpOnly"].as_bool() {
            obj.insert("httpOnly".into(), json!(h));
        }
        if let Some(exp) = c["expiry"].as_u64() {
            obj.insert("expiry".into(), json!(exp));
        }
        let _ = self
            .client
            .post(
                &self.session_id,
                "/cookie",
                json!({ "cookie": Value::Object(obj) }),
            )
            .await?;
        let stored = self
            .get_cookies()
            .await
            .is_ok_and(|list| list.iter().any(|item| item["name"].as_str() == Some(name)));
        if !stored {
            let sec_flag = if c["secure"].as_bool() == Some(true) {
                "; secure"
            } else {
                ""
            };
            let line = serde_json::to_string(&format!("{name}={value}; path={path}{sec_flag}"))
                .unwrap_or_else(|_| "\"\"".into());
            let _ = self
                .execute_sync(&format!("document.cookie = {line}; return true;"))
                .await;
        }
        Ok(())
    }

    pub async fn get_cookies(&self) -> Result<Vec<Value>, WebKitError> {
        let val = self.client.get(&self.session_id, "/cookie").await?;
        Ok(val.as_array().cloned().unwrap_or_default())
    }

    pub async fn delete_cookie(&self, name: &str) -> Result<(), WebKitError> {
        let _ = self
            .client
            .delete(&self.session_id, &format!("/cookie/{name}"))
            .await?;
        Ok(())
    }

    pub async fn clear_cookies(&self) -> Result<(), WebKitError> {
        let _ = self.client.delete(&self.session_id, "/cookie").await?;
        Ok(())
    }

    pub async fn export_storage_state(&mut self) -> Result<WebKitStorageState, WebKitError> {
        let cookies = self.get_cookies().await.unwrap_or_default();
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
        })
    }

    pub(super) async fn apply_storage_state(&mut self, st: &WebKitStorageState) {
        for c in &st.cookies {
            let _ = self.set_cookie_raw(c).await;
        }
        for (k, v) in &st.local_storage {
            let kj = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into());
            let vj = serde_json::to_string(v).unwrap_or_else(|_| "\"\"".into());
            let _ = self.eval(&format!("localStorage.setItem({kj}, {vj})")).await;
        }
        for (k, v) in &st.session_storage {
            let kj = serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into());
            let vj = serde_json::to_string(v).unwrap_or_else(|_| "\"\"".into());
            let _ = self
                .eval(&format!("sessionStorage.setItem({kj}, {vj})"))
                .await;
        }
    }

    pub async fn emulate(&mut self, cfg: &EmulateConfig) -> Result<(), WebKitError> {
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
    }

    pub async fn set_http_policy(&mut self, policy: HttpPolicy) {
        self.http_policy = policy;
        let _ = self.apply_network_shims().await;
    }

    pub async fn add_mock(&mut self, rule: MockRule) -> Result<(), WebKitError> {
        self.mocks.push(rule);
        self.apply_network_shims().await
    }

    pub fn list_mocks(&self) -> Vec<MockRule> {
        self.mocks.clone()
    }

    pub async fn route_hits(&mut self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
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
        let h = rect_val["height"].as_u64().unwrap_or(self.viewport.1 as u64);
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

    pub async fn set_extra_headers(&mut self, headers: Vec<(String, String)>) -> Result<(), WebKitError> {
        self.extra_headers = headers;
        self.apply_network_shims().await
    }

    pub async fn add_init_script(&mut self, script: String) {
        self.init_scripts.push(script.clone());
        let _ = self.execute_sync(&script).await;
    }

    pub fn clear_init_scripts(&mut self) {
        self.init_scripts.clear();
    }

    pub async fn network_history(&mut self) -> Vec<WebKitNetworkEntry> {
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
