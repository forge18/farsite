use super::{Browser, Page, PageSettings};
use crate::transport::WebKitError;
use serde_json::{Value, json};
use std::sync::{Arc, Weak};
use tokio::sync::mpsc;

pub(super) async fn run(browser: Weak<Browser>, mut events: mpsc::UnboundedReceiver<Value>) {
    while let Some(event) = events.recv().await {
        let Some(browser) = browser.upgrade() else {
            break;
        };
        browser.event(event).await;
    }
}

impl Browser {
    async fn event(&self, event: Value) {
        let params = &event["params"];
        let method = event["method"].as_str().unwrap_or("");
        if method == "Playwright.pageProxyCreated" {
            let Some(id) = params["pageProxyId"].as_str() else {
                return;
            };
            let Some(context) = params["browserContextId"].as_str() else {
                return;
            };
            let mut opener = params["openerId"].as_str().and_then(|id| self.page(id));
            if opener.is_none()
                && self
                    .pending_page
                    .lock()
                    .unwrap()
                    .as_ref()
                    .is_none_or(|(expected, _)| expected != context)
            {
                // A noopener popup can omit openerId. Only associate it when
                // one page in this context reported windowOpen.
                let candidates: Vec<_> = self
                    .pages
                    .lock()
                    .unwrap()
                    .values()
                    .filter(|p| p.context == context && p.state.lock().unwrap().pending_window)
                    .cloned()
                    .collect();
                if candidates.len() == 1 {
                    opener = candidates.into_iter().next();
                }
            }
            let settings = if let Some(opener) = &opener {
                let mut state = opener.state.lock().unwrap();
                state.pending_window = false;
                state.popups.push(id.to_string());
                state.settings.clone()
            } else {
                let Some((expected, settings)) = self.pending_page.lock().unwrap().clone() else {
                    return;
                };
                if expected != context {
                    return;
                }
                settings
            };
            let page = Arc::new(Page::new(
                id.to_string(),
                context.to_string(),
                self.pipe.clone(),
                settings,
            ));
            self.pages.lock().unwrap().insert(id.to_string(), page);
            self.changed.notify_one();
            return;
        }
        let page_id = event["pageProxyId"]
            .as_str()
            .or_else(|| params["pageProxyId"].as_str());
        if method == "Playwright.pageProxyDestroyed" {
            if let Some(id) = page_id
                && let Some(page) = self.pages.lock().unwrap().remove(id)
            {
                page.state.lock().unwrap().error = Some("WebKit page closed".into());
            }
            return;
        }
        // Download completion/filename events carry only the download UUID.
        if matches!(
            method,
            "Playwright.downloadFilenameSuggested" | "Playwright.downloadFinished"
        ) {
            for page in self.pages.lock().unwrap().values() {
                let mut state = page.state.lock().unwrap();
                if let Some(download) = state
                    .downloads
                    .iter_mut()
                    .find(|d| d["uuid"] == params["uuid"])
                {
                    if method == "Playwright.downloadFinished" {
                        download["finished"] = json!(true);
                        download["error"] = params["error"].clone();
                    } else {
                        download["suggestedFilename"] = params["suggestedFilename"].clone();
                    }
                }
            }
            return;
        }
        let Some(page) = page_id.and_then(|id| self.page(id)) else {
            return;
        };
        match method {
            "Target.targetCreated" => {
                let info = &params["targetInfo"];
                let Some(target) = info["targetId"].as_str() else {
                    return;
                };
                if matches!(info["type"].as_str(), Some("worker" | "shared-worker")) {
                    page.add_target_worker(target, info).await;
                    return;
                }
                if info["type"] != "page" && info["type"] != "frame" {
                    if info["isPaused"] == true {
                        let _ = page
                            .proxy("Target.resume", json!({"targetId":target}))
                            .await;
                    }
                    return;
                }
                let provisional = info["isProvisional"] == true;
                let settings = {
                    let mut state = page.state.lock().unwrap();
                    state.targets.insert(target.to_string());
                    if info["type"] == "frame" {
                        state.frame_targets.insert(target.to_string());
                    }
                    state.settings.clone()
                };
                let result = page
                    .initialize_target(target, &settings, info["isPaused"] == true, provisional)
                    .await;
                let mut state = page.state.lock().unwrap();
                match result {
                    Ok(()) if !provisional && state.target.is_empty() => {
                        state.target = target.to_string();
                        state.ready = true;
                    }
                    Err(e) => state.error = Some(e.to_string()),
                    _ => {}
                }
                page.changed.notify_one();
            }
            "Target.didCommitProvisionalTarget" => {
                let mut state = page.state.lock().unwrap();
                if let Some(target) = params["newTargetId"].as_str() {
                    if let Some(old) = params["oldTargetId"].as_str() {
                        state.targets.remove(old);
                        state.contexts.retain(|(t, _), _| t != old);
                        state.in_flight.retain(|(t, _)| t != old);
                        state.workers.retain(|_, w| w.target != old);
                    }
                    state.target = target.to_string();
                    state.epoch += 1;
                    state.loader.clear();
                    state.chooser = None;
                }
                page.changed.notify_one();
            }
            "Target.targetDestroyed" => {
                let target = params["targetId"].as_str().unwrap_or("");
                let mut state = page.state.lock().unwrap();
                state.contexts.retain(|(t, _), _| t != target);
                state.targets.remove(target);
                state.frame_targets.remove(target);
                state.workers.retain(|_, worker| worker.target != target);
                state.in_flight.retain(|(t, _)| t != target);
                state.effective_requests.retain(|(t, _), _| t != target);
                state.response_bypassed.retain(|(t, _)| t != target);
                state.request_documents.retain(|(t, _), _| t != target);
                if state.target == target && params["crashed"] == true {
                    state.error = Some("WebKit target crashed".into());
                }
            }
            "Target.dispatchMessageFromTarget" => {
                let target = params["targetId"].as_str().unwrap_or("");
                if let Some(inner) = params["message"]
                    .as_str()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                {
                    page.target_event(target, &inner).await;
                }
            }
            "Dialog.javascriptDialogOpening" | "Page.javascriptDialogOpening" => {
                let (action, prompt) = {
                    let mut state = page.state.lock().unwrap();
                    state.last_dialog = params["message"].as_str().map(str::to_string);
                    state.settings.dialog.clone()
                };
                let mut body = json!({"accept":action == farsite_proto::DialogAction::Accept});
                if let Some(prompt) = prompt {
                    body["promptText"] = json!(prompt);
                }
                let _ = page.proxy("Dialog.handleJavaScriptDialog", body).await;
            }
            "Playwright.windowOpen" => {
                page.state.lock().unwrap().pending_window = true;
            }
            "Playwright.provisionalLoadFailed" => {
                let loader = params["loaderId"].as_str().unwrap_or("").to_string();
                let error = params["error"]
                    .as_str()
                    .unwrap_or("navigation failed")
                    .to_string();
                page.state.lock().unwrap().navigation_error = Some((loader, error));
                page.changed.notify_one();
            }
            "Playwright.downloadCreated" => {
                let Some(path) = params["uuid"]
                    .as_str()
                    .and_then(|uuid| download_path(&self.download_dir, uuid))
                else {
                    return;
                };
                let mut download = params.clone();
                download["path"] = json!(path);
                page.state.lock().unwrap().downloads.push(download);
            }
            "Network.requestIntercepted" | "Network.responseIntercepted" => {
                let target = page.state.lock().unwrap().target.clone();
                let method = method.to_string();
                let params = params.clone();
                tokio::spawn(async move {
                    page.intercept(&target, &method, &params, true).await;
                });
            }
            _ => {}
        }
    }
}

impl Page {
    async fn initialize_target(
        &self,
        target: &str,
        settings: &PageSettings,
        paused: bool,
        provisional: bool,
    ) -> Result<(), WebKitError> {
        for domain in ["Page", "Runtime", "Network", "Console", "Worker"] {
            self.pipe
                .target(&self.id, target, &format!("{domain}.enable"), json!({}))
                .await?;
        }
        self.pipe
            .target(
                &self.id,
                target,
                "Runtime.addBinding",
                json!({"name":super::storage::STORAGE_BINDING}),
            )
            .await?;
        self.pipe
            .target(
                &self.id,
                target,
                "Page.setBootstrapScript",
                json!({"source":self.bootstrap_source()}),
            )
            .await?;
        self.pipe
            .target(
                &self.id,
                target,
                "Page.setInterceptFileChooserDialog",
                json!({"enabled":true}),
            )
            .await?;
        self.pipe
            .target(
                &self.id,
                target,
                "Network.setInterceptionEnabled",
                json!({"enabled":true}),
            )
            .await?;
        self.pipe
            .target(
                &self.id,
                target,
                "Network.setResourceCachingDisabled",
                json!({"disabled":true}),
            )
            .await?;
        self.pipe
            .target(
                &self.id,
                target,
                "Network.addInterception",
                json!({"url":".*","stage":"request","isRegex":true}),
            )
            .await?;
        for pattern in super::network::response_patterns(&settings.routes) {
            self.pipe
                .target(
                    &self.id,
                    target,
                    "Network.addInterception",
                    json!({"url":pattern,"stage":"response","isRegex":true,"caseSensitive":true}),
                )
                .await?;
        }
        self.pipe
            .target(
                &self.id,
                target,
                "Network.setExtraHTTPHeaders",
                json!({"headers":headers_object(&settings.headers.iter().filter(|(k,_)|!k.eq_ignore_ascii_case("authorization") && !k.eq_ignore_ascii_case("proxy-authorization")).cloned().collect::<Vec<_>>())}),
            )
            .await?;
        self.apply_target_emulation(target, &settings.emulation)
            .await?;
        self.pipe
            .target(
                &self.id,
                target,
                "Page.setScreenSizeOverride",
                json!({"width":settings.viewport.0,"height":settings.viewport.1}),
            )
            .await?;
        if !provisional {
            self.proxy("Dialog.enable", json!({})).await?;
            self.proxy("Emulation.setActiveAndFocused", json!({"active":true}))
                .await?;
            self.set_metrics(settings).await?;
        }
        if paused {
            self.proxy("Target.resume", json!({"targetId":target}))
                .await?;
        }
        Ok(())
    }

    pub async fn set_metrics(&self, settings: &PageSettings) -> Result<(), WebKitError> {
        let mut params = json!({"width":settings.viewport.0,"height":settings.viewport.1,"fixedLayout":settings.emulation.is_mobile.unwrap_or(false)});
        params["deviceScaleFactor"] = json!(settings.emulation.dpr.unwrap_or(1.0));
        self.proxy("Emulation.setDeviceMetricsOverride", params)
            .await?;
        Ok(())
    }

    pub async fn apply_target_emulation(
        &self,
        target: &str,
        cfg: &farsite_proto::EmulateConfig,
    ) -> Result<(), WebKitError> {
        let mut commands = Vec::new();
        if let Some(ua) = &cfg.user_agent {
            commands.push(("Page.overrideUserAgent", json!({"value":ua})));
        }
        if let Some(touch) = cfg.has_touch.or(cfg.is_mobile) {
            commands.push(("Page.setTouchEmulationEnabled", json!({"enabled":touch})));
        }
        if let Some(timezone) = &cfg.timezone {
            commands.push(("Page.setTimeZone", json!({"timeZone":timezone})));
        }
        if let Some(offline) = cfg.offline {
            commands.push(("Network.setEmulateOfflineState", json!({"offline":offline})));
        }
        if let Some(media) = &cfg.media {
            commands.push(("Page.setEmulatedMedia", json!({"media":media})));
        }
        if let Some(scheme) = &cfg.color_scheme {
            let value = match scheme.as_str() {
                "dark" => Some("Dark"),
                "light" => Some("Light"),
                "no-preference" => Some("NoPreference"),
                "no-override" => None,
                _ => {
                    return Err(crate::pipe::transport(format!(
                        "unsupported WebKit color scheme {scheme}"
                    )));
                }
            };
            let mut params = json!({"name":"PrefersColorScheme"});
            if let Some(value) = value {
                params["value"] = json!(value);
            }
            commands.push(("Page.overrideUserPreference", params));
        }
        if let Some(reduced) = cfg.reduced_motion {
            commands.push(("Page.overrideUserPreference", json!({"name":"PrefersReducedMotion","value":if reduced {"Reduce"} else {"NoPreference"}})));
        }
        if let Some(contrast) = &cfg.prefers_contrast {
            let value = match contrast.as_str() {
                "more" => Some("More"),
                "no-preference" => Some("NoPreference"),
                "no-override" => None,
                _ => {
                    return Err(crate::pipe::transport(format!(
                        "unsupported WebKit contrast preference {contrast}"
                    )));
                }
            };
            let mut params = json!({"name":"PrefersContrast"});
            if let Some(value) = value {
                params["value"] = json!(value);
            }
            commands.push(("Page.overrideUserPreference", params));
        }
        if let Some(colors) = &cfg.forced_colors {
            let params = match colors.as_str() {
                "active" => json!({"forcedColors":"Active"}),
                "none" => json!({"forcedColors":"None"}),
                "no-override" => json!({}),
                _ => {
                    return Err(crate::pipe::transport(format!(
                        "unsupported WebKit forced colors {colors}"
                    )));
                }
            };
            commands.push(("Page.setForcedColors", params));
        }
        if let Some(throttle) = &cfg.throttle {
            let (latency, bandwidth) = match throttle.to_ascii_lowercase().as_str() {
                "slow-3g" | "slow3g" => (400, 50 * 1024),
                "fast-3g" | "3g" | "fast3g" => (150, 180 * 1024),
                "4g" | "lte" => (40, 1500 * 1024),
                _ => (0, 0),
            };
            commands.push((
                "Network.setEmulatedConditions",
                json!({"latency":latency,"bandwidth":bandwidth}),
            ));
        }
        for (method, params) in commands {
            self.pipe.target(&self.id, target, method, params).await?;
        }
        Ok(())
    }

    async fn target_event(self: &Arc<Self>, target: &str, event: &Value) {
        let params = &event["params"];
        let method = event["method"].as_str().unwrap_or("");
        match method {
            "Worker.workerCreated" => self.add_worker(target, params).await,
            "Worker.workerTerminated" | "Worker.workerDestroyed" => {
                self.state.lock().unwrap().workers.retain(|_, worker| {
                    !(worker.target == target
                        && worker.worker_id == params["workerId"].as_str().unwrap_or(""))
                });
            }
            "Runtime.bindingCalled" => self.storage_consumed(params).await,
            "Runtime.executionContextDestroyed" => {
                if let Some(id) = params["executionContextId"].as_i64() {
                    self.state
                        .lock()
                        .unwrap()
                        .contexts
                        .retain(|(t, _), context| t != target || *context != id);
                }
            }
            "Runtime.executionContextCreated" => {
                let context = &params["context"];
                if context["type"] == "normal"
                    && let (Some(frame), Some(id)) =
                        (context["frameId"].as_str(), context["id"].as_i64())
                {
                    self.state
                        .lock()
                        .unwrap()
                        .contexts
                        .insert((target.to_string(), frame.to_string()), id);
                    self.changed.notify_waiters();
                }
            }
            "Page.frameNavigated" => {
                let frame = &params["frame"];
                let mut state = self.state.lock().unwrap();
                if frame["parentId"].is_null() && state.target == target {
                    state.document_url = frame["url"].as_str().unwrap_or("").to_string();
                    let loader = frame["loaderId"].as_str().unwrap_or("");
                    if state.loader != loader {
                        state.epoch += 1;
                        state.loader = loader.to_string();
                        state.chooser = None;
                    }
                } else if frame["id"]
                    .as_str()
                    .is_some_and(|id| state.frame_ids.contains_key(id))
                {
                    // A frame can navigate without changing the top-level loader.
                    // Its local runtime node IDs may be reused in the new document.
                    state.epoch += 1;
                }

                self.changed.notify_one();
            }
            "Page.frameDetached" => {
                let mut state = self.state.lock().unwrap();
                if let Some(frame) = params["frameId"].as_str() {
                    state
                        .contexts
                        .remove(&(target.to_string(), frame.to_string()));
                    if state.frame_ids.contains_key(frame) {
                        state.epoch += 1;
                    }
                }
            }
            "Page.fileChooserOpened" => {
                if let Some(object) = params["element"]["objectId"].as_str() {
                    self.state.lock().unwrap().chooser =
                        Some((target.to_string(), object.to_string()));
                }
            }
            "Network.requestIntercepted" | "Network.responseIntercepted" => {
                let page = self.clone();
                let target = target.to_string();
                let method = method.to_string();
                let params = params.clone();
                tokio::spawn(async move {
                    page.intercept(&target, &method, &params, false).await;
                });
            }
            _ if method.starts_with("Network.") => self.network_event(target, method, params),
            _ => {}
        }
    }
}

pub(super) fn headers_object(headers: &[(String, String)]) -> Value {
    Value::Object(headers.iter().map(|(k, v)| (k.clone(), json!(v))).collect())
}

fn download_path(dir: &std::path::Path, uuid: &str) -> Option<std::path::PathBuf> {
    if uuid.is_empty() || !uuid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(dir.join(uuid))
}

#[cfg(test)]
mod download_tests {
    use super::download_path;
    use std::path::Path;

    #[test]
    fn valid_download_uuid_stays_inside_directory() {
        let dir = Path::new("downloads");
        let path = download_path(dir, "Ab01-23cd").unwrap();
        assert_eq!(path.parent(), Some(dir));
        assert_eq!(path.file_name().unwrap(), "Ab01-23cd");
    }

    #[test]
    fn rejects_unsafe_download_identifiers() {
        for uuid in [
            "",
            "../etc/passwd",
            "/etc/passwd",
            "C:\\secret",
            ".",
            "a_b",
            "é",
        ] {
            assert!(
                download_path(Path::new("downloads"), uuid).is_none(),
                "{uuid}"
            );
        }
    }
}
