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
            if let Some(id) = page_id {
                self.pages.lock().unwrap().remove(id);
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
                if info["type"] != "page" && info["type"] != "frame" {
                    if info["isPaused"] == true {
                        let _ = page
                            .proxy("Target.resume", json!({"targetId":target}))
                            .await;
                    }
                    return;
                }
                let provisional = info["isProvisional"] == true;
                let settings = page.state.lock().unwrap().settings.clone();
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
                let mut download = params.clone();
                if let Some(uuid) = params["uuid"].as_str() {
                    download["path"] = json!(self.download_dir.join(uuid));
                }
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
        for domain in ["Page", "Runtime", "Network", "Console"] {
            self.pipe
                .target(&self.id, target, &format!("{domain}.enable"), json!({}))
                .await?;
        }
        self.pipe
            .target(
                &self.id,
                target,
                "Page.setBootstrapScript",
                json!({"source":settings.bootstrap}),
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
                json!({"headers":headers_object(&settings.headers.iter().filter(|(k,_)|!k.eq_ignore_ascii_case("authorization")).cloned().collect::<Vec<_>>())}),
            )
            .await?;
        self.apply_target_emulation(target, &settings.emulation)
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
        if let Some(touch) = cfg.has_touch {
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
                "dark" => "Dark",
                "light" => "Light",
                _ => "NoPreference",
            };
            commands.push((
                "Page.overrideUserPreference",
                json!({"name":"PrefersColorScheme","value":value}),
            ));
        }
        if let Some(reduced) = cfg.reduced_motion {
            commands.push(("Page.overrideUserPreference", json!({"name":"PrefersReducedMotion","value":if reduced {"Reduce"} else {"NoPreference"}})));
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
                }
                if let Some(frame) = frame["id"].as_str() {
                    state
                        .contexts
                        .remove(&(target.to_string(), frame.to_string()));
                }
                self.changed.notify_one();
            }
            "Page.frameDetached" => {
                let mut state = self.state.lock().unwrap();
                if let Some(frame) = params["frameId"].as_str() {
                    state
                        .contexts
                        .remove(&(target.to_string(), frame.to_string()));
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
