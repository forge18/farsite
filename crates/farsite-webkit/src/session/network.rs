//! WebKit networking, cookies, storage, emulation, screenshots, PDF, and diagnostics.

use super::{WebKitNetworkEntry, WebKitStorageState, WebKitTab, diag_err};
use crate::transport::WebKitError;
use base64::Engine as _;
use farsite_net::MockRule;
use farsite_paint::{RenderedFrame, decode_image_to_frame};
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
        listeners: bool,
    ) -> Result<Value, ActionDiagnostic> {
        self.ensure_live_document().await?;
        self.validate_ref(target)?;
        let (_, local) = farsite_runtime::split_frame_node_id(target.node_id);
        let expr = farsite_runtime::inspect_node_js(local, styles, html);
        let raw = self
            .eval_node(target.node_id, &expr)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let mut value: Value = serde_json::from_str(&raw)
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let fields = value
            .as_object_mut()
            .ok_or_else(|| diag_err(DiagnosticCode::Detached, "node is detached"))?;
        if !listeners {
            fields.remove("listeners");
        }
        Ok(value)
    }

    pub async fn capture_frame(&self) -> Result<RenderedFrame, WebKitError> {
        self.capture_frame_with_options(false, None).await
    }

    pub async fn capture_frame_with_options(
        &self,
        full_page: bool,
        clip: Option<farsite_proto::Rect>,
    ) -> Result<RenderedFrame, WebKitError> {
        let val = if let Some(page) = self.backend.page() {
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
            if full_page {
                return Err(crate::pipe::transport(
                    "full-page screenshot is unsupported on WebDriver",
                ));
            }
            self.backend.driver()?.get("/screenshot").await?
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
        let margins_pt = match opts.margin.as_deref() {
            Some(spec) => parse_pdf_margins_pt(spec).ok_or_else(|| WebKitError::Protocol {
                error: "invalid_margin".into(),
                message: "PDF margin must use one, two, or four CSS lengths".into(),
            })?,
            None => [0.0; 4],
        };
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
        if opts.margin.is_some() {
            params["margin"] = json!({
                "top": margins_pt[0] as f64 / 72.0 * 2.54,
                "right": margins_pt[1] as f64 / 72.0 * 2.54,
                "bottom": margins_pt[2] as f64 / 72.0 * 2.54,
                "left": margins_pt[3] as f64 / 72.0 * 2.54,
            });
        }
        if self.backend.page().is_none()
            && let Ok(val) = self.backend.driver()?.post("/print", params).await
            && let Some(b64) = val.as_str()
            && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
        {
            return Ok(bytes);
        }
        // Fallback: rasterize screenshot and wrap as pure-Rust PDF 1.4 when driver lacks /print.
        let frame = self
            .capture_frame_with_options(self.backend.page().is_some(), None)
            .await?;
        farsite_paint::encode_frame_as_pdf_with_margins(
            &frame, opts.format.as_deref(), opts.landscape, margins_pt,
        )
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
        for field in ["secure", "httpOnly", "sameSite", "session"] {
            if let Some(v) = c.get(field) {
                cookie[field] = v.clone();
            }
        }
        let expiry = c["expiry"]
            .as_f64()
            .or_else(|| c["expires"].as_f64())
            .filter(|e| *e >= 0.0);
        if let Some(page) = self.backend.page() {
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
                    "none" => "None",
                    _ =>
                        return Err(crate::pipe::transport(format!(
                            "invalid cookie SameSite value {site}"
                        ))),
                });
            }
            if let Some(partition) = c.get("partitionKey").filter(|value| !value.is_null()) {
                let key = partition
                    .as_str()
                    .or_else(|| partition["topLevelSite"].as_str())
                    .or_else(|| partition["sourceOrigin"].as_str())
                    .ok_or_else(|| crate::pipe::transport("invalid partition key"))?;
                if key.is_empty() {
                    return Err(crate::pipe::transport("empty partition key"));
                }
                cookie["partitionKey"] = json!(key);
                // The Storage domain explicitly accepts partition keys. Older Playwright.setCookies
                // schemas omit the field and can silently create an unpartitioned cookie instead.
                for (name, default) in [
                    ("secure", json!(true)),
                    ("httpOnly", json!(false)),
                    ("sameSite", json!("None")),
                    ("expires", json!(-1)),
                ] {
                    if cookie[name].is_null() {
                        cookie[name] = default;
                    }
                }
                let result = page
                    .target("Storage.setCookie", json!({"cookie":cookie}))
                    .await;
                match result {
                    Ok(_) => {}
                    Err(WebKitError::Protocol { error, .. }) if error == "-32601" => {
                        // Older inspector builds can partition only to the inspected page's site.
                        let origin = page.evaluate("location.origin", None, true).await?;
                        let site = origin.as_str().and_then(url_host).ok_or_else(|| crate::pipe::transport("partitioned cookie requires a loaded HTTP(S) page on this WebKit build"))?;
                        if key != site && origin.as_str() != Some(key) {
                            return Err(crate::pipe::transport(
                                "this WebKit build cannot set cookies for an arbitrary partition",
                            ));
                        }
                        page.target(
                            "Page.setCookie",
                            json!({"cookie":cookie,"shouldPartition":true}),
                        )
                        .await?;
                        let result = page.target("Page.getCookies", json!({})).await?;
                        let stored = result["cookies"].as_array().is_some_and(|cookies| {
                            cookies.iter().any(|c| {
                                c["name"] == cookie["name"]
                                    && c["value"] == cookie["value"]
                                    && c["domain"] == cookie["domain"]
                                    && c["path"] == cookie["path"]
                                    && (c["partitionKey"] == key || c["partitionKey"] == site)
                            })
                        });
                        if !stored {
                            return Err(crate::pipe::transport(
                                "WebKit did not store the requested partitioned cookie",
                            ));
                        }
                    }
                    Err(error) => return Err(error),
                }
                return Ok(());
            }
            page.context_call("Playwright.setCookies", json!({"cookies":[cookie]}))
                .await?;
        } else {
            if c.get("partitionKey").is_some_and(|key| !key.is_null()) {
                return Err(crate::pipe::transport(
                    "partitioned cookies require the WebKit inspector backend",
                ));
            }
            if let Some(expiry) = expiry {
                cookie["expiry"] = json!(expiry as u64);
            }
            self.backend
                .driver()?
                .post("/cookie", json!({"cookie":cookie}))
                .await?;
        }
        Ok(())
    }

    pub async fn get_cookies(&self) -> Result<Vec<Value>, WebKitError> {
        if let Some(page) = self.backend.page() {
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
        let val = self.backend.driver()?.get("/cookie").await?;
        Ok(val.as_array().cloned().unwrap_or_default())
    }

    pub async fn cookies_for_url(&self, url: &str) -> Result<Vec<(String, String)>, WebKitError> {
        let url = reqwest::Url::parse(url).map_err(|e| crate::pipe::transport(e.to_string()))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Ok(Vec::new());
        }
        let mut cookies = self.get_cookies().await?;
        cookies.retain(|c| crate::inspector::cookie_matches(c, &url, 1.0));
        cookies.sort_by_key(|c| std::cmp::Reverse(c["path"].as_str().unwrap_or("/").len()));
        Ok(cookies
            .iter()
            .filter_map(|c| Some((c["name"].as_str()?.into(), c["value"].as_str()?.into())))
            .collect())
    }

    pub async fn set_partitioned_cookie(
        &self,
        name: &str,
        value: &str,
        partition_key: &str,
    ) -> Result<(), WebKitError> {
        self.inspector_page()?;
        self.set_cookie_raw(&json!({"name":name,"value":value,"secure":true,"sameSite":"None","partitionKey":partition_key})).await
    }

    pub fn in_flight_count(&self) -> usize {
        self.backend
            .page()
            .map_or(0, |p| p.state.lock().unwrap().in_flight.len())
    }

    pub async fn delete_cookie(&self, name: &str) -> Result<(), WebKitError> {
        if let Some(page) = self.backend.page() {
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
            .backend
            .driver()?
            .delete(&format!("/cookie/{name}"))
            .await?;
        Ok(())
    }

    pub async fn clear_cookies(&self) -> Result<(), WebKitError> {
        if let Some(page) = self.backend.page() {
            page.context_call("Playwright.deleteAllCookies", json!({}))
                .await?;
            return Ok(());
        }
        let _ = self.backend.driver()?.delete("/cookie").await?;
        Ok(())
    }

    pub async fn export_storage_state(&mut self) -> Result<WebKitStorageState, WebKitError> {
        if let Some(page) = self.backend.page() {
            let origin = page.capture_origins().await?;
            let cookies = self.get_cookies().await?;
            let state = page.state.lock().unwrap();
            let current = state
                .storage_origins
                .get(&origin)
                .cloned()
                .unwrap_or_default();
            return Ok(WebKitStorageState {
                origin,
                cookies,
                local_storage: current.local_storage,
                session_storage: current.session_storage,
                origins: state.storage_origins.values().cloned().collect(),
            });
        }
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

    pub(super) async fn set_storage_bootstrap(
        &self,
        storage: &WebKitStorageState,
    ) -> Result<(), WebKitError> {
        self.inspector_page()?
            .prepare_storage_restore(storage, &self.url)
            .await
    }

    pub async fn save_storage_state(&mut self) -> Result<WebKitStorageState, WebKitError> {
        self.export_storage_state().await
    }

    pub async fn restore_storage_state(
        &mut self,
        storage: &WebKitStorageState,
    ) -> Result<(), WebKitError> {
        if self.backend.page().is_some() {
            for cookie in &storage.cookies {
                self.set_cookie_raw(cookie).await?;
            }
            self.set_storage_bootstrap(storage).await?;
            let page = self.inspector_page()?;
            page.restore_current_origins().await?;
            page.finish_storage_restore().await
        } else {
            self.apply_storage_state(storage).await
        }
    }

    pub(super) async fn apply_storage_state(
        &mut self,
        st: &WebKitStorageState,
    ) -> Result<(), WebKitError> {
        super::webdriver::validate_storage(st)?;
        if !st.origin.is_empty() && self.eval("location.origin").await? != st.origin {
            return Err(crate::pipe::transport(
                "storage state origin does not match current page",
            ));
        }
        for c in &st.cookies {
            self.set_cookie_raw(c).await?;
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
        if let Some(page) = self.backend.page() {
            if cfg.cpu_throttle.is_some() {
                return Err(crate::pipe::transport(
                    "WebKit Inspector has no CPU throttling command",
                ));
            }
            let (mut settings, targets) = {
                let state = page.state.lock().unwrap();
                (state.settings.clone(), state.targets.clone())
            };
            merge_emulation(&mut settings.emulation, cfg);
            settings.viewport = cfg.viewport.unwrap_or(self.viewport);
            page.set_metrics(&settings).await?;
            for target in targets {
                page.apply_target_emulation(&target, &settings.emulation)
                    .await?;
                page.pipe
                    .target(
                        &page.id,
                        &target,
                        "Page.setScreenSizeOverride",
                        json!({"width":settings.viewport.0,"height":settings.viewport.1}),
                    )
                    .await?;
            }
            if let Some(ua) = &cfg.user_agent {
                // WebKit can cache Navigator.userAgent before the native override.
                // Keep already-created execution contexts in sync with the network override.
                let ua = json!(ua);
                let expression = format!(
                    "(()=>{{if(navigator.userAgent!=={ua})Object.defineProperty(Navigator.prototype,'userAgent',{{configurable:true,get:()=>{ua}}});return navigator.userAgent;}})()"
                );
                let contexts = page.state.lock().unwrap().contexts.clone();
                for ((target, _), context) in contexts {
                    page.evaluate_on_target(&target, &expression, Some(context), true)
                        .await?;
                }
            }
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
            self.viewport = settings.viewport;
            {
                let mut state = page.state.lock().unwrap();
                state.settings.emulation = settings.emulation;
                state.settings.viewport = settings.viewport;
            }
            return Ok(());
        }
        if let Some((w, h)) = cfg.viewport {
            self.viewport = (w, h);
            self.backend
                .driver()?
                .post("/window/rect", json!({ "width": w, "height": h }))
                .await?;
        }
        let driver = self.backend.driver()?;
        let mut effective = driver.emulation.lock().unwrap().clone();
        merge_emulation(&mut effective, cfg);
        if cfg.clear_permissions {
            effective.grant_permissions.clear();
            effective.clear_permissions = true;
        } else if !cfg.grant_permissions.is_empty() {
            effective.clear_permissions = false;
            for permission in &cfg.grant_permissions {
                if !effective.grant_permissions.contains(permission) {
                    effective.grant_permissions.push(permission.clone());
                }
            }
        }
        let patch = farsite_runtime::build_browser_emulation_js(&effective);
        if !patch.is_empty() {
            self.execute_sync(&patch).await?;
        }
        *driver.emulation.lock().unwrap() = effective;
        Ok(())
    }

    pub fn set_dialog_policy(&mut self, action: DialogAction, prompt: Option<String>) {
        self.dialog_policy = (action, prompt);
        if let Some(page) = self.backend.page() {
            page.state.lock().unwrap().settings.dialog = self.dialog_policy.clone();
        }
    }

    pub async fn set_http_policy(&mut self, policy: HttpPolicy) {
        self.http_policy = policy;
        if let Ok(driver) = self.backend.driver()
            && !self.http_policy.is_empty()
        {
            driver.block().await;
        } else {
            let _ = self.apply_network_shims().await;
        }
    }

    pub async fn add_mock(&mut self, rule: MockRule) -> Result<(), WebKitError> {
        if let Some(page) = self.backend.page() {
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
        if let Ok(driver) = self.backend.driver() {
            let mut rules = self.mocks.clone();
            rules.push(rule.clone());
            driver
                .install_network(&self.http_policy, &rules, &self.extra_headers)
                .await?;
            self.mocks = rules;
            return Ok(());
        }
        self.mocks.push(rule);
        self.apply_network_shims().await
    }

    pub fn list_mocks(&self) -> Vec<MockRule> {
        self.backend
            .page()
            .map(|p| p.state.lock().unwrap().settings.routes.rules().to_vec())
            .unwrap_or_else(|| self.mocks.clone())
    }

    pub fn unmatched_requests(&self) -> Vec<String> {
        self.backend.page().map(|p| p.state.lock().unwrap().settings.routes.unmatched_requests().to_vec()).unwrap_or_default()
    }

    pub async fn set_strict_unmatched_abort(&self, enabled: bool) -> Result<(), WebKitError> {
        if self.backend.page().is_none() {
            return if enabled {
                Err(crate::pipe::transport(
                    "strict unmatched abort requires the inspector backend",
                ))
            } else {
                Ok(())
            };
        }
        self.inspector_page()?
            .state
            .lock()
            .unwrap()
            .settings
            .routes
            .strict_unmatched_abort = enabled;
        Ok(())
    }

    pub async fn route_hits(&mut self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
        if let Some(page) = self.backend.page() {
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
        if let Some(page) = self.backend.page() {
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
        if let Some(page) = self.backend.page() {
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
            WindowOp::Get => ("normal", self.backend.driver()?.get("/window/rect").await?),
            WindowOp::Maximize => (
                "maximized",
                self.backend
                    .driver()?
                    .post("/window/maximize", json!({}))
                    .await?,
            ),
            WindowOp::Minimize => (
                "minimized",
                self.backend
                    .driver()?
                    .post("/window/minimize", json!({}))
                    .await?,
            ),
            WindowOp::Fullscreen => (
                "fullscreen",
                self.backend
                    .driver()?
                    .post("/window/fullscreen", json!({}))
                    .await?,
            ),
            WindowOp::Restore => (
                "normal",
                self.backend
                    .driver()?
                    .post(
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
                    self.backend
                        .driver()?
                        .post("/window/rect", Value::Object(body))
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
        if let Ok(driver) = self.backend.driver() {
            driver.set_required_headers(&headers);
            self.extra_headers = headers;
            return self.apply_network_shims().await;
        }
        self.extra_headers = headers;
        if let Some(page) = self.backend.page() {
            page.state.lock().unwrap().settings.auth_origin = reqwest::Url::parse(&self.url)
                .ok()
                .map(|u| u.origin().ascii_serialization());
        }
        self.apply_network_shims().await
    }

    pub async fn add_init_script(&mut self, script: String) {
        self.init_scripts.push(script.clone());
        if self.backend.page().is_some() {
            let _ = self.update_bootstrap().await;
        } else {
            let _ = self.execute_sync(&script).await;
        }
    }

    pub fn clear_init_scripts(&mut self) {
        self.init_scripts.clear();
        if let Some(page) = self.backend.page() {
            page.state.lock().unwrap().settings.bootstrap = super::bootstrap_script(&[]);
            page.notify_bootstrap();
        }
    }

    pub async fn network_history(&mut self) -> Vec<WebKitNetworkEntry> {
        if let Some(page) = self.backend.page() {
            return page
                .state
                .lock()
                .unwrap()
                .requests
                .values()
                .cloned()
                .collect();
        }
        match self.backend.driver() {
            Ok(driver) => driver.network_history().await.unwrap_or_default(),
            Err(_) => Vec::new(),
        }
    }

    pub async fn get_response_body(&mut self, id: u64) -> Result<String, WebKitError> {
        let hist = match self.backend.driver() {
            Ok(driver) => driver.network_history().await?,
            Err(_) => self.network_history().await,
        };
        let Some(entry) = hist.into_iter().find(|e| e.id == id) else {
            return Err(WebKitError::Protocol {
                error: "no such request".into(),
                message: format!("request id {id} not found"),
            });
        };
        if entry.truncated {
            return Err(crate::pipe::transport(format!(
                "response body for {id} is truncated"
            )));
        }
        if let Some(body) = entry.body.or_else(|| entry.body_base64.clone()) {
            return Ok(body);
        }
        if let Some(page) = self.backend.page() {
            page.capture_response_body(id).await?;
            let state = page.state.lock().unwrap();
            let entry = state
                .requests
                .get(&id)
                .ok_or_else(|| crate::pipe::transport("missing response"))?;
            if entry.truncated {
                return Err(crate::pipe::transport(format!(
                    "response body for {id} is truncated"
                )));
            }
            return entry
                .body
                .clone()
                .or_else(|| entry.body_base64.clone())
                .ok_or_else(|| {
                    crate::pipe::transport(format!("response body for {id} is unavailable"))
                });
        }
        Err(crate::pipe::transport(format!(
            "response body for {id} is unavailable"
        )))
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
        if let Some(page) = self.backend.page() {
            let ids: Vec<_> = page
                .state
                .lock()
                .unwrap()
                .requests
                .values()
                .filter(|entry| {
                    !entry.failed
                        && entry.status > 0
                        && entry.body.is_none()
                        && entry.body_base64.is_none()
                })
                .map(|entry| entry.id)
                .collect();
            for id in ids {
                let _ = page.capture_response_body(id).await;
            }
        }
        let entries: Vec<farsite_runtime::HarNetEntry> = self
            .network_history()
            .await
            .into_iter()
            .map(WebKitNetworkEntry::into_har_entry)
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
    reqwest::Url::parse(url).ok()?.host_str().map(str::to_owned)
}

fn parse_pdf_margins_pt(spec: &str) -> Option<[f32; 4]> {
    let values = spec.split_whitespace().map(parse_margin_length_pt).collect::<Option<Vec<_>>>()?;
    match values.as_slice() {
        [all] => Some([*all; 4]),
        [vertical, horizontal] => Some([*vertical, *horizontal, *vertical, *horizontal]),
        [top, right, bottom, left] => Some([*top, *right, *bottom, *left]),
        _ => None,
    }
}

fn parse_margin_length_pt(spec: &str) -> Option<f32> {
    let lower = spec.trim().to_ascii_lowercase();
    let (number, factor) = if let Some(value) = lower.strip_suffix("in") {
        (value, 72.0)
    } else if let Some(value) = lower.strip_suffix("mm") {
        (value, 72.0 / 25.4)
    } else if let Some(value) = lower.strip_suffix("cm") {
        (value, 72.0 / 2.54)
    } else if let Some(value) = lower.strip_suffix("px") {
        (value, 0.75)
    } else if let Some(value) = lower.strip_suffix("pt") {
        (value, 1.0)
    } else {
        (lower.as_str(), 72.0)
    };
    let points = number.trim().parse::<f32>().ok()? * factor;
    (points.is_finite() && points >= 0.0).then_some(points)
}

#[cfg(test)]
mod pdf_margin_tests {
    use super::parse_pdf_margins_pt;

    #[test]
    fn parses_pdf_margin_units_and_css_shorthand() {
        assert_eq!(parse_pdf_margins_pt("1"), Some([72.0; 4]));
        assert_eq!(parse_pdf_margins_pt("10px 2pt"), Some([7.5, 2.0, 7.5, 2.0]));
        let margins = parse_pdf_margins_pt("1cm 2mm 3pt 4in").unwrap();
        assert!((margins[0] - 72.0 / 2.54).abs() < 0.001);
        assert!((margins[1] - (72.0 / 25.4 * 2.0)).abs() < 0.001);
        assert_eq!(&margins[2..], &[3.0, 288.0]);
        assert_eq!(parse_pdf_margins_pt("1in 2in 3in"), None);
    }
}

fn merge_emulation(base: &mut EmulateConfig, update: &EmulateConfig) {
    let mut merged = serde_json::to_value(&*base).expect("emulation serializes");
    if let Some(fields) = serde_json::to_value(update)
        .expect("emulation serializes")
        .as_object()
    {
        for (key, value) in fields {
            if !value.is_null() && key != "clear_permissions" && key != "grant_permissions" {
                merged[key] = value.clone();
            }
        }
    }
    *base = serde_json::from_value(merged).expect("valid emulation configuration");
}

#[cfg(test)]
mod tests;
