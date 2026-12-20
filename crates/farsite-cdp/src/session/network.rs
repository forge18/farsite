//! CDP networking, cookies, storage, emulation, coverage, screenshots, PDF, and WebAuthn.

use super::{CdpDownload, CdpNetworkEntry, ChromeTab, diag_err};
use crate::snapshot::split_frame_node_id;
use crate::transport::{CdpConnection, CdpError, DownloadDirectory};
use base64::Engine as _;
use farsite_net::MockRule;
use farsite_paint::{RenderedFrame, decode_image_to_frame};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, HttpPolicy, InterceptStage,
    PdfOptions, Rect, SnapshotRef, WindowOp,
};
use farsite_semantic::validate_target_in_snapshot;
use serde::{Serialize, Serializer};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub use farsite_net::redact_headers;

pub(super) fn serialize_redacted_headers<S: Serializer>(
    headers: &[(String, String)],
    serializer: S,
) -> Result<S::Ok, S::Error> {
    redact_headers(headers).serialize(serializer)
}

pub(super) async fn enable_fetch_for_session(
    cdp: &CdpConnection,
    session_id: &str,
    include_response_stage: bool,
) -> Result<(), CdpError> {
    let mut patterns = vec![json!({ "urlPattern": "*", "requestStage": "Request" })];
    if include_response_stage {
        patterns.push(json!({ "urlPattern": "*", "requestStage": "Response" }));
    }
    cdp.send(
        Some(session_id),
        "Fetch.enable",
        json!({ "patterns": patterns, "handleAuthRequests": true }),
    )
    .await?;
    Ok(())
}

fn user_agent_override(ua: &str, locale: Option<&str>) -> Value {
    let (platform, navigator_platform) = if ua.contains("Android") {
        ("Android", "Linux armv8l")
    } else if ua.contains("Windows") {
        ("Windows", "Win32")
    } else if ua.contains("iPhone") || ua.contains("iPad") {
        (
            "iOS",
            if ua.contains("iPad") {
                "iPad"
            } else {
                "iPhone"
            },
        )
    } else if ua.contains("Macintosh") {
        ("macOS", "MacIntel")
    } else if ua.contains("CrOS") {
        ("Chrome OS", "Linux x86_64")
    } else {
        ("Linux", "Linux x86_64")
    };
    let version = ua
        .split("Chrome/")
        .nth(1)
        .and_then(|s| s.split_whitespace().next())
        .unwrap_or("");
    let major = version.split('.').next().unwrap_or("");
    let mut brands = Vec::new();
    let mut full_versions = Vec::new();
    if !major.is_empty() {
        for brand in ["Chromium", "Google Chrome"] {
            brands.push(json!({"brand":brand, "version":major}));
            full_versions.push(json!({"brand":brand, "version":version}));
        }
    }
    let mut params = json!({
        "userAgent":ua,
        "platform":navigator_platform,
        "userAgentMetadata":{
            "brands":brands, "fullVersionList":full_versions, "fullVersion":version,
            "platform":platform, "platformVersion":"",
            "architecture":if ua.contains("arm") || ua.contains("aarch64") {"arm"} else {"x86"},
            "model":"", "mobile":ua.contains("Mobile"),
            "bitness":if ua.contains("64") {"64"} else {""}
        }
    });
    if let Some(locale) = locale {
        params["acceptLanguage"] = json!(locale);
    }
    params
}

impl ChromeTab {
    pub async fn set_default_background_transparent(&self, transparent: bool) -> Result<(), CdpError> {
        let params = if transparent {
            json!({ "color": { "r": 0, "g": 0, "b": 0, "a": 0 } })
        } else {
            json!({})
        };
        self.cdp
            .send(Some(&self.session_id), "Emulation.setDefaultBackgroundColorOverride", params)
            .await?;
        Ok(())
    }

    /// Resolve an anchor/download element's `(href, download_attr)` for content-aware download capture.
    pub async fn href_for_ref(
        &self,
        target: SnapshotRef,
    ) -> Result<(Option<String>, Option<String>), ActionDiagnostic> {
        validate_target_in_snapshot(&self.last_snapshot, target)?;
        let (frame_id, local_id) = split_frame_node_id(target.node_id);
        let route = self
            .resolve_frame_session(frame_id)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let res = route
            .evaluate(
                &self.cdp,
                &format!("globalThis.__farsiteGetHref({local_id})"),
                true,
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let raw = res["result"]["value"].as_str().unwrap_or("null");
        let parsed: Value = serde_json::from_str(raw).unwrap_or(Value::Null);
        Ok((
            parsed["href"].as_str().map(ToString::to_string),
            parsed["download"].as_str().map(ToString::to_string),
        ))
    }

    pub fn in_flight_count(&self) -> usize {
        self.shared.in_flight.lock().unwrap().len()
    }

    pub async fn last_dialog_message(&self) -> Option<String> {
        self.shared.last_dialog.lock().await.clone()
    }

    pub(super) async fn register_document_script(&self, script: &str) -> Result<String, CdpError> {
        let result = self
            .cdp
            .send(
                Some(&self.session_id),
                "Page.addScriptToEvaluateOnNewDocument",
                json!({ "source": script }),
            )
            .await?;
        result["identifier"]
            .as_str()
            .map(ToString::to_string)
            .ok_or_else(|| CdpError::Protocol {
                code: -1,
                message: "missing new-document script identifier".into(),
            })
    }

    pub(super) async fn remove_document_script(&self, identifier: &str) -> Result<(), CdpError> {
        self.cdp
            .send(
                Some(&self.session_id),
                "Page.removeScriptToEvaluateOnNewDocument",
                json!({ "identifier": identifier }),
            )
            .await?;
        Ok(())
    }

    pub async fn add_init_script(&self, script: &str) -> Result<(), CdpError> {
        let mut ids = self.init_script_ids.lock().await;
        ids.push(self.register_document_script(script).await?);
        Ok(())
    }

    pub async fn clear_init_scripts(&mut self) -> Result<(), CdpError> {
        while let Some(identifier) = self.init_script_ids.get_mut().last().cloned() {
            self.remove_document_script(&identifier).await?;
            self.init_script_ids.get_mut().pop();
        }
        Ok(())
    }

    pub async fn set_extra_headers(&self, headers: &[(String, String)]) -> Result<(), CdpError> {
        let mut map = serde_json::Map::new();
        let mut auth_val: Option<String> = None;
        for (k, v) in headers {
            if k.eq_ignore_ascii_case("authorization") {
                // Scope Authorization headers to the tab's origin via Fetch.requestPaused so
                // credentials never leak to cross-origin third-party requests.
                auth_val = Some(v.clone());
            } else if !k.eq_ignore_ascii_case("proxy-authorization") {
                map.insert(k.clone(), Value::String(v.clone()));
            }
        }
        {
            let mut ao = self.shared.auth_origin.lock().await;
            if ao.is_empty() && !self.last_snapshot.url.is_empty() {
                *ao = crate::transport::http_origin(&self.last_snapshot.url);
            }
        }
        *self.shared.scoped_auth_header.lock().await = auth_val.clone();
        if auth_val.is_some() {
            self.ensure_fetch_enabled(false).await?;
        }
        self.cdp
            .send(
                Some(&self.session_id),
                "Network.setExtraHTTPHeaders",
                json!({ "headers": Value::Object(map) }),
            )
            .await?;
        Ok(())
    }

    pub async fn set_cookie(&self, name: &str, value: &str) -> Result<(), CdpError> {
        let url = self.last_snapshot.url.clone();
        self.cdp
            .send(
                Some(&self.session_id),
                "Network.setCookie",
                json!({ "name": name, "value": value, "url": url }),
            )
            .await?;
        Ok(())
    }

    pub async fn get_cookies(&self) -> Result<Vec<Value>, CdpError> {
        let params = if self.browser_context_id.is_empty() {
            json!({})
        } else {
            json!({ "browserContextId": self.browser_context_id })
        };
        let res = self.cdp.send(None, "Storage.getCookies", params).await?;
        Ok(res["cookies"].as_array().cloned().unwrap_or_default())
    }

    pub async fn cookies_for_url(&self, url: &str) -> Result<Vec<(String, String)>, CdpError> {
        let res = self
            .raw_cdp("Network.getCookies", json!({"urls": [url]}))
            .await?;
        Ok(res["cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|cookie| {
                Some((
                    cookie["name"].as_str()?.to_owned(),
                    cookie["value"].as_str()?.to_owned(),
                ))
            })
            .collect())
    }

    pub async fn clear_cookies(&self) -> Result<(), CdpError> {
        let _ = self
            .cdp
            .send(Some(&self.session_id), "Network.clearBrowserCookies", json!({}))
            .await?;
        Ok(())
    }

    pub async fn delete_cookie(&self, name: &str) -> Result<(), CdpError> {
        let _ = self
            .cdp
            .send(
                Some(&self.session_id),
                "Network.deleteCookies",
                json!({ "name": name, "url": self.url() }),
            )
            .await?;
        Ok(())
    }

    pub async fn delete_local_storage(&mut self, key: &str) -> Result<(), CdpError> {
        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
        let _ = self.eval(&format!("localStorage.removeItem({k})")).await?;
        Ok(())
    }

    pub async fn delete_session_storage(&mut self, key: &str) -> Result<(), CdpError> {
        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
        let _ = self.eval(&format!("sessionStorage.removeItem({k})")).await?;
        Ok(())
    }

    pub async fn get_response_body(&self, id: u64) -> Result<String, CdpError> {
        let body = self.get_response_body_encoded(id).await?;
        let raw = body["body"].as_str().unwrap_or("");
        if body["base64Encoded"] == true {
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(raw)
                .map_err(|e| CdpError::Protocol {
                    code: -1,
                    message: format!("decode response body: {e}"),
                })?;
            return String::from_utf8(bytes).map_err(|_| CdpError::Protocol {
                code: -1,
                message: "response body is binary; use get_response_body_encoded".into(),
            });
        }
        Ok(raw.to_owned())
    }

    /// Return the body and its original CDP base64Encoded flag.
    pub async fn get_response_body_encoded(&self, id: u64) -> Result<Value, CdpError> {
        let req_id = {
            let hist = self.shared.network_history.lock().await;
            hist.iter()
                .find(|e| e.id == id && !e.redirected)
                .map(|e| (e.session_id.clone(), e.request_id.clone()))
        };
        let Some((session_id, request_id)) = req_id else {
            return Err(CdpError::Protocol {
                code: -1,
                message: format!("request id {id} not found"),
            });
        };
        let res = self
            .cdp
            .send(
                Some(&session_id),
                "Network.getResponseBody",
                json!({ "requestId": request_id }),
            )
            .await?;
        if !res["body"].is_string() {
            return Err(CdpError::Protocol {
                code: -1,
                message: "response body unavailable".into(),
            });
        }
        Ok(res)
    }

    pub async fn set_partitioned_cookie(
        &self,
        name: &str,
        value: &str,
        partition_key: &str,
        has_cross_site_ancestor: bool,
    ) -> Result<(), CdpError> {
        let url = self.last_snapshot.url.clone();
        let result = self
            .cdp
            .send(
                Some(&self.session_id),
                "Network.setCookie",
                json!({
                    "name": name,
                    "value": value,
                    "url": url,
                    "secure": true,
                    "sameSite": "None",
                    "partitionKey": {
                        "topLevelSite": partition_key,
                        "hasCrossSiteAncestor": has_cross_site_ancestor
                    }
                }),
            )
            .await?;
        if result["success"].as_bool() == Some(false) {
            return Err(CdpError::Protocol {
                code: -1,
                message: "Network.setCookie rejected partitioned cookie".into(),
            });
        }
        Ok(())
    }

    /// Enable CDP WebAuthn virtual authenticator for deterministic passkey testing.
    pub async fn webauthn_enable(
        &self,
        protocol: &str,
        transport: &str,
        user_verified: bool,
    ) -> Result<String, CdpError> {
        self.cdp
            .send(Some(&self.session_id), "WebAuthn.enable", json!({}))
            .await?;
        let res = self
            .cdp
            .send(
                Some(&self.session_id),
                "WebAuthn.addVirtualAuthenticator",
                json!({
                    "options": {
                        "protocol": protocol,
                        "transport": transport,
                        "hasResidentKey": true,
                        "hasUserVerification": true,
                        "isUserVerified": user_verified,
                        "automaticPresenceSimulation": true
                    }
                }),
            )
            .await?;
        let auth_id = res["authenticatorId"]
            .as_str()
            .ok_or_else(|| CdpError::Protocol {
                code: -1,
                message: "WebAuthn.addVirtualAuthenticator returned no authenticatorId".into(),
            })?
            .to_string();
        *self.shared.authenticator_id.lock().await = Some(auth_id.clone());
        Ok(auth_id)
    }

    /// Add a resident passkey credential to the active virtual authenticator (auto-enabling if needed).
    pub async fn webauthn_add_credential(
        &self,
        rp_id: &str,
        user_handle: &str,
        private_key_b64: Option<&str>,
        sign_count: u32,
    ) -> Result<Value, CdpError> {
        // Synthetic P-256 PKCS#8 DER test key for local Chromium virtual authenticator only.
        const DEFAULT_TEST_PKCS8_P256: &str = "MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgQNHPkyD9oXZ+/7gHe7kRvw8sKvifCSgF7U6YFDaLPy6hRANCAATZqaTJuNOr8DXcWtplNz583ZWPFGGX60FjD2F5tfqtkJILko6Yi86eh1mnsUhqEb88DtstjCMZDfeyG+/VG2Un";
        let auth_id = match self.shared.authenticator_id.lock().await.clone() {
            Some(id) => id,
            None => self.webauthn_enable("ctap2", "internal", true).await?,
        };
        let cred_id_b64 = base64::engine::general_purpose::STANDARD
            .encode(format!("farsite-cred-{rp_id}-{user_handle}").as_bytes());
        let user_handle_b64 =
            base64::engine::general_purpose::STANDARD.encode(user_handle.as_bytes());
        let pk = private_key_b64.unwrap_or(DEFAULT_TEST_PKCS8_P256);
        self.cdp
            .send(
                Some(&self.session_id),
                "WebAuthn.addCredential",
                json!({
                    "authenticatorId": auth_id,
                    "credential": {
                        "credentialId": cred_id_b64,
                        "isResidentCredential": true,
                        "rpId": rp_id,
                        "privateKey": pk,
                        "userHandle": user_handle_b64,
                        "signCount": sign_count
                    }
                }),
            )
            .await?;
        Ok(json!({
            "authenticator_id": auth_id,
            "credential_id": cred_id_b64,
            "rp_id": rp_id,
            "user_handle": user_handle,
            "sign_count": sign_count,
        }))
    }

    pub async fn webauthn_list_credentials(&self) -> Result<Vec<Value>, CdpError> {
        let Some(auth_id) = self.shared.authenticator_id.lock().await.clone() else {
            return Ok(Vec::new());
        };
        let res = self
            .cdp
            .send(
                Some(&self.session_id),
                "WebAuthn.getCredentials",
                json!({ "authenticatorId": auth_id }),
            )
            .await?;
        Ok(res["credentials"]
            .as_array()
            .cloned()
            .unwrap_or_default())
    }

    pub async fn webauthn_clear_credentials(&self) -> Result<(), CdpError> {
        let Some(auth_id) = self.shared.authenticator_id.lock().await.clone() else {
            return Ok(());
        };
        let _ = self
            .cdp
            .send(
                Some(&self.session_id),
                "WebAuthn.clearCredentials",
                json!({ "authenticatorId": auth_id }),
            )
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
        let route = self
            .resolve_frame_session(raw_node.frame_id)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let res = route
            .evaluate(
                &self.cdp,
                &farsite_runtime::inspect_node_js(local_id, styles, html),
                true,
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let mut parsed: Value =
            serde_json::from_str(res["result"]["value"].as_str().unwrap_or("{}"))
                .unwrap_or_else(|_| json!({}));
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

    pub async fn emulate(&mut self, cfg: &EmulateConfig) -> Result<(), CdpError> {
        let mut state = self.emulate_state.clone();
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
        let mut errors = Vec::new();
        // Record rejected commands while letting independent requested settings apply.
        macro_rules! apply {
            ($session:expr, $method:expr, $params:expr) => {{
                match self.cdp.send($session, $method, $params).await {
                    Ok(_) => true,
                    Err(error) => {
                        errors.push(format!("{}: {error}", $method));
                        false
                    }
                }
            }};
        }
        let session = Some(self.session_id.as_str());
        if cfg.viewport.is_some()
            || cfg.dpr.is_some()
            || cfg.is_mobile.is_some()
            || cfg.landscape.is_some()
        {
            let mut viewport = state.viewport.unwrap_or(self.viewport);
            if let Some(landscape) = state.landscape
                && ((landscape && viewport.1 > viewport.0)
                    || (!landscape && viewport.0 > viewport.1))
            {
                viewport = (viewport.1, viewport.0);
            }
            let landscape = viewport.0 >= viewport.1;
            if apply!(
                session,
                "Emulation.setDeviceMetricsOverride",
                json!({
                    "width":viewport.0, "height":viewport.1, "deviceScaleFactor":state.dpr.unwrap_or(1.0),
                    "mobile":state.is_mobile.unwrap_or(false),
                    "screenOrientation":{"type":if landscape {"landscapePrimary"} else {"portraitPrimary"},
                        "angle":if landscape {90} else {0}}
                })
            ) {
                self.viewport = viewport;
                self.emulate_state.viewport = Some(viewport);
                self.emulate_state.dpr = state.dpr;
                self.emulate_state.is_mobile = state.is_mobile;
                self.emulate_state.landscape = state.landscape;
            }
        }
        if let Some(touch) = cfg.has_touch {
            let enabled = apply!(
                session,
                "Emulation.setTouchEmulationEnabled",
                json!({"enabled":touch,"maxTouchPoints":if touch {5} else {1}})
            );
            let emitted = apply!(
                session,
                "Emulation.setEmitTouchEventsForMouse",
                json!({
                    "enabled":touch,"configuration":if self.emulate_state.is_mobile.unwrap_or(false) {"mobile"} else {"desktop"}
                })
            );
            if enabled && emitted {
                self.emulate_state.has_touch = Some(touch);
            }
        }
        if cfg.color_scheme.is_some()
            || cfg.reduced_motion.is_some()
            || cfg.prefers_contrast.is_some()
            || cfg.forced_colors.is_some()
            || cfg.media.is_some()
        {
            let mut features = Vec::new();
            for (name, value) in [
                ("prefers-color-scheme", state.color_scheme.as_deref()),
                (
                    "prefers-reduced-motion",
                    state
                        .reduced_motion
                        .map(|reduce| if reduce { "reduce" } else { "no-preference" }),
                ),
                ("prefers-contrast", state.prefers_contrast.as_deref()),
                ("forced-colors", state.forced_colors.as_deref()),
            ] {
                if let Some(value) = value {
                    features.push(json!({"name":name,"value":value.to_ascii_lowercase()}));
                }
            }
            let mut params = json!({"features":features});
            if let Some(media) = &state.media {
                params["media"] = json!(media);
            }
            if apply!(session, "Emulation.setEmulatedMedia", params) {
                self.emulate_state.color_scheme = state.color_scheme;
                self.emulate_state.reduced_motion = state.reduced_motion;
                self.emulate_state.prefers_contrast = state.prefers_contrast;
                self.emulate_state.forced_colors = state.forced_colors;
                self.emulate_state.media = state.media;
            }
        }
        if let Some(rate) = cfg.cpu_throttle
            && apply!(
                session,
                "Emulation.setCPUThrottlingRate",
                json!({"rate":rate.max(1.0)})
            )
        {
            self.emulate_state.cpu_throttle = Some(rate);
        }
        if cfg.user_agent.is_some() || cfg.locale.is_some() {
            let ua = if let Some(ua) = &state.user_agent {
                Some(ua.clone())
            } else {
                match self.cdp.send(None, "Browser.getVersion", json!({})).await {
                    Ok(result) => result["userAgent"].as_str().map(str::to_owned),
                    Err(error) => {
                        errors.push(format!("Browser.getVersion: {error}"));
                        None
                    }
                }
            };
            if let Some(ua) = ua {
                let params = user_agent_override(&ua, state.locale.as_deref());
                if apply!(session, "Emulation.setUserAgentOverride", params) {
                    self.emulate_state.user_agent = state.user_agent;
                }
            } else {
                errors.push("Emulation.setUserAgentOverride: missing browser user agent".into());
            }
        }
        if let Some(locale) = &cfg.locale
            && apply!(
                session,
                "Emulation.setLocaleOverride",
                json!({"locale":locale})
            )
        {
            self.emulate_state.locale = state.locale;
        }
        if let Some(timezone) = &cfg.timezone
            && apply!(
                session,
                "Emulation.setTimezoneOverride",
                json!({"timezoneId":timezone})
            )
        {
            self.emulate_state.timezone = state.timezone;
        }
        if let Some((lat, lon)) = cfg.geolocation
            && apply!(
                session,
                "Emulation.setGeolocationOverride",
                json!({"latitude":lat,"longitude":lon,"accuracy":10})
            )
        {
            self.emulate_state.geolocation = state.geolocation;
        }
        if cfg.offline.is_some() || cfg.throttle.is_some() {
            let (latency, down, up) = match state
                .throttle
                .as_deref()
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("slow-3g" | "slow3g") => (400, 50 * 1024, 25 * 1024),
                Some("fast-3g" | "3g" | "fast3g") => (150, 180 * 1024, 84 * 1024),
                Some("4g" | "lte") => (40, 1500 * 1024, 750 * 1024),
                _ => (0, -1, -1),
            };
            if apply!(
                session,
                "Network.emulateNetworkConditions",
                json!({
                    "offline":state.offline.unwrap_or(false),"latency":latency,
                    "downloadThroughput":down,"uploadThroughput":up
                })
            ) {
                self.emulate_state.offline = state.offline;
                self.emulate_state.throttle = state.throttle;
            }
        }
        if cfg.clear_permissions {
            let mut params = json!({});
            if !self.browser_context_id.is_empty() {
                params["browserContextId"] = json!(self.browser_context_id);
            }
            apply!(None, "Browser.resetPermissions", params);
        }
        if !cfg.grant_permissions.is_empty() {
            let mut params = json!({"permissions":cfg.grant_permissions});
            if !self.browser_context_id.is_empty() {
                params["browserContextId"] = json!(self.browser_context_id);
            }
            let origin = crate::transport::http_origin(&self.last_snapshot.url);
            if !origin.is_empty() {
                params["origin"] = json!(origin);
            }
            apply!(None, "Browser.grantPermissions", params);
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(CdpError::Protocol {
                code: -1,
                message: errors.join("; "),
            })
        }
    }

    pub async fn set_dialog_policy(&self, action: DialogAction, prompt: Option<String>) {
        *self.shared.dialog_policy.lock().await = (action, prompt);
    }

    pub async fn set_http_policy(&self, policy: HttpPolicy) -> Result<(), CdpError> {
        let should_enable = !policy.is_empty();
        *self.shared.http_policy.lock().await = policy;
        if should_enable {
            self.ensure_fetch_enabled(false).await?;
        }
        Ok(())
    }

    pub async fn set_strict_unmatched_abort(&self, enabled: bool) -> Result<(), CdpError> {
        self.shared.interceptor.lock().await.strict_unmatched_abort = enabled;
        if enabled {
            self.ensure_fetch_enabled(false).await?;
        }
        Ok(())
    }

    pub async fn add_mock(&self, rule: MockRule) -> Result<(), CdpError> {
        let needs_resp = rule.stage == InterceptStage::Response;
        self.shared.interceptor.lock().await.add_rule(rule);
        self.ensure_fetch_enabled(needs_resp).await?;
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

    pub async fn vitals(&self) -> Result<Value, CdpError> {
        let res = self
            .cdp
            .send(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({
                    "expression": farsite_runtime::VITALS_EVAL_JS,
                    "returnByValue": true
                }),
            )
            .await?;
        let raw = res["result"]["value"].as_str().unwrap_or("{}");
        Ok(serde_json::from_str(raw).unwrap_or_else(|_| json!({})))
    }

    pub async fn memory_metrics(&self) -> Result<Value, CdpError> {
        let _ = self
            .cdp
            .send(Some(&self.session_id), "Performance.enable", json!({}))
            .await;
        let perf = self
            .cdp
            .send(Some(&self.session_id), "Performance.getMetrics", json!({}))
            .await
            .unwrap_or_else(|_| json!({}));
        let dom_counters = self
            .cdp
            .send(Some(&self.session_id), "Memory.getDOMCounters", json!({}))
            .await
            .unwrap_or_else(|_| json!({}));
        let js_eval = self
            .cdp
            .send(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({
                    "expression": farsite_runtime::MEMORY_METRICS_EVAL_JS,
                    "returnByValue": true
                }),
            )
            .await
            .ok()
            .and_then(|v| v["result"]["value"].as_str().map(ToString::to_string))
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_else(|| json!({}));

        let mut js_heap_used = js_eval["js_heap_used_bytes"].as_u64();
        let mut js_heap_total = js_eval["js_heap_total_bytes"].as_u64();
        let mut nodes = dom_counters["nodes"]
            .as_u64()
            .or_else(|| js_eval["dom_nodes"].as_u64())
            .unwrap_or(0);
        let mut listeners = dom_counters["jsEventListeners"].as_u64();
        let mut documents = dom_counters["documents"].as_u64();

        if let Some(arr) = perf["metrics"].as_array() {
            for m in arr {
                let name = m["name"].as_str().unwrap_or("");
                let val = m["value"].as_f64().unwrap_or(0.0) as u64;
                match name {
                    "JSHeapUsedSize" => js_heap_used = Some(val),
                    "JSHeapTotalSize" => js_heap_total = Some(val),
                    "Nodes" if nodes == 0 => nodes = val,
                    "JSEventListeners" if listeners.is_none() => listeners = Some(val),
                    "Documents" if documents.is_none() => documents = Some(val),
                    _ => {}
                }
            }
        }
        Ok(json!({
            "engine": "chrome",
            "dom_nodes": nodes,
            "tracked_live_nodes": js_eval["tracked_live_nodes"].as_u64().unwrap_or(0),
            "detached_dom_nodes": js_eval["detached_dom_nodes"].as_u64().unwrap_or(0),
            "js_heap_used_bytes": js_heap_used,
            "js_heap_total_bytes": js_heap_total,
            "js_heap_limit_bytes": js_eval["js_heap_limit_bytes"].as_u64(),
            "js_event_listeners": listeners,
            "documents": documents,
        }))
    }

    pub async fn window_op(&mut self, op: &WindowOp) -> Result<Value, CdpError> {
        let win_info = self
            .cdp
            .send(
                None,
                "Browser.getWindowForTarget",
                json!({ "targetId": self.target_id }),
            )
            .await?;
        let window_id = win_info["windowId"].as_i64().unwrap_or(0);
        match op {
            WindowOp::Get => {}
            WindowOp::Maximize => {
                let _ = self
                    .cdp
                    .send(
                        None,
                        "Browser.setWindowBounds",
                        json!({ "windowId": window_id, "bounds": { "windowState": "maximized" } }),
                    )
                    .await?;
            }
            WindowOp::Minimize => {
                let _ = self
                    .cdp
                    .send(
                        None,
                        "Browser.setWindowBounds",
                        json!({ "windowId": window_id, "bounds": { "windowState": "minimized" } }),
                    )
                    .await?;
            }
            WindowOp::Fullscreen => {
                let _ = self
                    .cdp
                    .send(
                        None,
                        "Browser.setWindowBounds",
                        json!({ "windowId": window_id, "bounds": { "windowState": "fullscreen" } }),
                    )
                    .await?;
            }
            WindowOp::Restore => {
                let _ = self
                    .cdp
                    .send(
                        None,
                        "Browser.setWindowBounds",
                        json!({ "windowId": window_id, "bounds": { "windowState": "normal" } }),
                    )
                    .await?;
            }
            WindowOp::SetRect {
                x,
                y,
                width,
                height,
            } => {
                self.cdp.send(None, "Browser.setWindowBounds",
                    json!({ "windowId": window_id, "bounds": { "windowState": "normal" } })).await?;
                let mut bounds = serde_json::Map::new();
                if let Some(left) = x {
                    bounds.insert("left".into(), json!(left));
                }
                if let Some(top) = y {
                    bounds.insert("top".into(), json!(top));
                }
                if let Some(w) = width {
                    bounds.insert("width".into(), json!(w));
                    self.viewport.0 = *w;
                }
                if let Some(h) = height {
                    bounds.insert("height".into(), json!(h));
                    self.viewport.1 = *h;
                }
                self.cdp
                    .send(
                        None,
                        "Browser.setWindowBounds",
                        json!({ "windowId": window_id, "bounds": Value::Object(bounds) }),
                    )
                    .await?;
            }
        }
        let after = self
            .cdp
            .send(
                None,
                "Browser.getWindowBounds",
                json!({ "windowId": window_id }),
            )
            .await
            .unwrap_or(win_info);
        let b = &after["bounds"];
        Ok(json!({
            "engine": "chrome",
            "window_id": window_id,
            "state": b["windowState"].as_str().unwrap_or("normal"),
            "x": b["left"].as_i64().unwrap_or(0),
            "y": b["top"].as_i64().unwrap_or(0),
            "width": b["width"].as_u64().unwrap_or(self.viewport.0 as u64),
            "height": b["height"].as_u64().unwrap_or(self.viewport.1 as u64),
        }))
    }

    pub async fn coverage_start(&self, js: bool, css: bool) -> Result<(), CdpError> {
        if js {
            let _ = self.cdp.send(Some(&self.session_id), "Profiler.enable", json!({})).await;
            let _ = self
                .cdp
                .send(
                    Some(&self.session_id),
                    "Profiler.startPreciseCoverage",
                    json!({ "callCount": false, "detailed": true }),
                )
                .await;
        }
        if css {
            let _ = self.cdp.send(Some(&self.session_id), "DOM.enable", json!({})).await;
            let _ = self.cdp.send(Some(&self.session_id), "CSS.enable", json!({})).await;
            let _ = self
                .cdp
                .send(Some(&self.session_id), "CSS.startRuleUsageTracking", json!({}))
                .await;
        }
        Ok(())
    }

    pub async fn coverage_stop(&self) -> Result<Value, CdpError> {
        let mut js_files = 0usize;
        let mut js_used = 0usize;
        let mut js_total = 0usize;
        if let Ok(res) = self
            .cdp
            .send(Some(&self.session_id), "Profiler.takePreciseCoverage", json!({}))
            .await
            && let Some(arr) = res["result"].as_array()
        {
            js_files = arr.len();
            for s in arr {
                if let Some(fns) = s["functions"].as_array() {
                    for f in fns {
                        if let Some(ranges) = f["ranges"].as_array() {
                            for r in ranges {
                                let start = r["startOffset"].as_u64().unwrap_or(0) as usize;
                                let end = r["endOffset"].as_u64().unwrap_or(0) as usize;
                                let len = end.saturating_sub(start);
                                js_total += len;
                                if r["count"].as_u64().unwrap_or(0) > 0 {
                                    js_used += len;
                                }
                            }
                        }
                    }
                }
            }
        }
        let _ = self
            .cdp
            .send(Some(&self.session_id), "Profiler.stopPreciseCoverage", json!({}))
            .await;
        let mut css_used = 0usize;
        let mut css_total = 0usize;
        if let Ok(res) = self
            .cdp
            .send(Some(&self.session_id), "CSS.stopRuleUsageTracking", json!({}))
            .await
            && let Some(arr) = res["ruleUsage"].as_array()
        {
            css_total = arr.len();
            css_used = arr
                .iter()
                .filter(|r| r["used"].as_bool() == Some(true))
                .count();
        }
        let js_pct = if js_total == 0 {
            0.0
        } else {
            ((js_used as f64 / js_total as f64) * 1000.0).round() / 10.0
        };
        let css_pct = if css_total == 0 {
            0.0
        } else {
            ((css_used as f64 / css_total as f64) * 1000.0).round() / 10.0
        };
        Ok(json!({
            "engine": "chrome",
            "js_files": js_files,
            "js_used_bytes": js_used,
            "js_total_bytes": js_total,
            "js_pct": js_pct,
            "css_rules_used": css_used,
            "css_rules_total": css_total,
            "css_pct": css_pct,
        }))
    }

    pub(super) async fn ensure_fetch_enabled(
        &self,
        include_response_stage: bool,
    ) -> Result<(), CdpError> {
        let mut enabled = self.shared.fetch_enabled.lock().await;
        let mut resp_enabled = self.shared.fetch_response_enabled.lock().await;
        if !*enabled || (include_response_stage && !*resp_enabled) {
            let need_resp = include_response_stage || *resp_enabled;
            enable_fetch_for_session(&self.cdp, &self.session_id, need_resp).await?;
            let children = self.shared.child_frames.lock().await.clone();
            for child in children {
                enable_fetch_for_session(&self.cdp, &child.session_id, need_resp).await?;
            }
            for worker in self.list_workers().await {
                enable_fetch_for_session(&self.cdp, &worker.session_id, need_resp).await?;
            }
            *enabled = true;
            *resp_enabled = need_resp;
        }
        Ok(())
    }

    /// Capture a viewport PNG directly from Chrome without decoding or re-encoding pixels.
    pub async fn capture_encoded_png(&self) -> Result<(Vec<u8>, u32, u32), CdpError> {
        let res = self
            .cdp
            .send(
                Some(&self.session_id),
                "Page.captureScreenshot",
                json!({ "format": "png", "captureBeyondViewport": false }),
            )
            .await?;
        let b64 = res["data"].as_str().ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "missing screenshot data".into(),
        })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| CdpError::Protocol {
                code: -1,
                message: format!("decode screenshot base64: {e}"),
            })?;
        let (width, height) = png_dimensions(&bytes).ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "invalid PNG header in Chrome screenshot".into(),
        })?;
        Ok((bytes, width, height))
    }

    /// Capture a PNG screenshot directly from Chrome and decode into [`RenderedFrame`]
    /// so `annotate_frame`, `optimize_frame`, `compose_filmstrip`, and `diff_frames` work identically.
    pub async fn capture_frame(
        &self,
        full_page: bool,
        clip: Option<Rect>,
    ) -> Result<RenderedFrame, CdpError> {
        let mut params = json!({
            "format": "png",
            "captureBeyondViewport": full_page,
        });
        if let Some(r) = clip {
            params["clip"] = json!({
                "x": r.x,
                "y": r.y,
                "width": r.width.max(1.0),
                "height": r.height.max(1.0),
                "scale": 1.0
            });
        }
        let res = self
            .cdp
            .send(Some(&self.session_id), "Page.captureScreenshot", params)
            .await?;
        let b64 = res["data"].as_str().ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "missing screenshot data".into(),
        })?;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| CdpError::Protocol {
                code: -1,
                message: format!("decode screenshot base64: {e}"),
            })?;
        decode_image_to_frame(&bytes).map_err(|e| CdpError::Protocol {
            code: -1,
            message: format!("decode PNG frame: {e}"),
        })
    }

    /// Render the active page to a real Chromium PDF (`Page.printToPDF`).
    pub async fn print_pdf(&self) -> Result<Vec<u8>, CdpError> {
        self.print_pdf_with_options(&PdfOptions::from_path("")).await
    }

    pub async fn print_pdf_with_options(&self, opts: &PdfOptions) -> Result<Vec<u8>, CdpError> {
        let params = print_pdf_params(opts);
        let res = self
            .cdp
            .send(Some(&self.session_id), "Page.printToPDF", params)
            .await?;
        let b64 = res["data"].as_str().ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "missing PDF data".into(),
        })?;
        base64::engine::general_purpose::STANDARD
            .decode(b64)
            .map_err(|e| CdpError::Protocol {
                code: -1,
                message: format!("decode PDF base64: {e}"),
            })
    }

    pub async fn diagnostics(&self) -> Value {
        let diag_str = self
            .cdp
            .send(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({
                    "expression": farsite_runtime::DIAGNOSTICS_EVAL_JS,
                    "returnByValue": true
                }),
            )
            .await
            .ok()
            .and_then(|v| v["result"]["value"].as_str().map(ToString::to_string))
            .unwrap_or_else(|| "{\"console\":[],\"js_errors\":[]}".into());
        let mut val: Value = serde_json::from_str(&diag_str).unwrap_or_else(|_| json!({}));
        let failed: Vec<Value> = self
            .shared
            .network_history
            .lock()
            .await
            .iter()
            .filter(|e| e.failed || e.status >= 400)
            .map(|e| json!({ "id": e.id, "url": e.url, "status": e.status }))
            .collect();
        if !val.is_object() {
            val = json!({});
        }
        for (key, entries) in [
            ("console", self.shared.worker_console.lock().await.clone()),
            ("js_errors", self.shared.worker_errors.lock().await.clone()),
        ] {
            if !val[key].is_array() {
                val[key] = json!([]);
            }
            val[key].as_array_mut().unwrap().extend(entries);
        }
        val["failed_requests"] = Value::Array(failed);
        val["network_history_metadata"] = self.network_history_metadata().await;
        val["websocket_events"] = json!(*self.shared.websocket_events.lock().await);
        val["network_errors"] = json!(*self.shared.network_errors.lock().await);
        val
    }

    pub async fn inline_scripts(&self) -> Vec<String> {
        let res = self
            .cdp
            .send(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({
                    "expression": "JSON.stringify(globalThis.__farsiteInlineScripts ? globalThis.__farsiteInlineScripts() : [])",
                    "returnByValue": true
                }),
            )
            .await
            .ok()
            .and_then(|v| v["result"]["value"].as_str().map(ToString::to_string));
        res.and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    }

    pub async fn network_history_metadata(&self) -> Value {
        use std::sync::atomic::Ordering;
        json!({
            "evicted": self.shared.history_evicted.load(Ordering::Relaxed),
            "events_lost": self.shared.events_lost.load(Ordering::Relaxed),
        })
    }

    pub async fn network_history(&self) -> Vec<CdpNetworkEntry> {
        self.shared.network_history.lock().await.clone()
    }

    pub async fn har_json(&self) -> Value {
        self.export_har().await
    }

    pub async fn export_har(&self) -> Value {
        const MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
        let mut entries = Vec::new();
        for e in self.network_history().await {
            let mut body_text = None;
            let mut body_base64 = None;
            if e.completed
                && !e.redirected
                && let Ok(res) = self
                    .cdp
                    .send(
                        Some(&e.session_id),
                        "Network.getResponseBody",
                        json!({"requestId": e.request_id}),
                    )
                    .await
                && let Some(body) = res["body"].as_str()
            {
                if res["base64Encoded"].as_bool() == Some(true) {
                    if body.len() <= MAX_BODY_BYTES.div_ceil(3) * 4
                        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(body)
                        && bytes.len() <= MAX_BODY_BYTES
                    {
                        body_base64 = Some(body.to_owned());
                    }
                } else if body.len() <= MAX_BODY_BYTES {
                    body_text = Some(body.to_owned());
                }
            }
            entries.push(farsite_runtime::HarNetEntry {
                method: e.method,
                url: e.url,
                status: e.status,
                http_version: e.http_version,
                mime_type: e.mime_type,
                request_headers: redact_headers(&e.request_headers),
                response_headers: redact_headers(&e.response_headers),
                body_text,
                body_base64,
                duration_ms: None,
                started_date_time: None,
                request_post_data: e.request_body,
                timings: None,
            });
        }
        farsite_runtime::build_har_json("farsite-cdp", &entries)
    }

    pub(super) async fn enable_downloads(&mut self) -> Result<(), CdpError> {
        let dir = DownloadDirectory::create()?;
        let context_dir = self
            .cdp
            .context_download_directory(&self.browser_context_id, &dir)
            .await?;
        *self.shared.download_dir.lock().await = Some(dir.0.clone());
        *self.shared.context_download_dir.lock().await = Some(context_dir.0.clone());
        self.download_dir = Some(dir);
        self.context_download_dir = Some(context_dir);
        Ok(())
    }

    pub(super) async fn cancel_pending_downloads(&self) {
        let pending = std::mem::take(&mut *self.shared.pending_downloads.lock().await);
        for (guid, _) in pending {
            let mut params = json!({"guid": guid});
            if !self.browser_context_id.is_empty() {
                params["browserContextId"] = json!(self.browser_context_id);
            }
            let _ = self
                .cdp
                .send_with_timeout(
                    None,
                    "Browser.cancelDownload",
                    params,
                    std::time::Duration::from_secs(2),
                )
                .await;
        }
    }

    pub(super) async fn cleanup_download_files(&mut self) {
        if let Some(dir) = self.context_download_dir.take() {
            for guid in self.shared.download_guids.lock().await.iter() {
                let _ = std::fs::remove_file(dir.0.join(guid));
                let _ = std::fs::remove_file(dir.0.join(format!("{guid}.crdownload")));
            }
            drop(self.download_dir.take());
            if !self.owns_context {
                self.cdp.release_context_download_directory(&self.browser_context_id, dir).await;
            }
        }
    }

    pub async fn list_downloads(&self) -> Vec<CdpDownload> {
        self.shared.downloads.lock().await.clone()
    }

    pub async fn drain_downloads(&self) -> Vec<CdpDownload> {
        std::mem::take(&mut *self.shared.downloads.lock().await)
    }
}

fn print_pdf_params(opts: &PdfOptions) -> Value {
    let mut params = json!({
        "printBackground": opts.print_background,
        "landscape": opts.landscape,
    });
    if let Some(ref fmt) = opts.format {
        let (w, h) = match fmt.trim().to_ascii_lowercase().as_str() {
            "a4" => (8.27, 11.69),
            "legal" => (8.5, 14.0),
            "tabloid" => (11.0, 17.0),
            _ => (8.5, 11.0),
        };
        params["paperWidth"] = json!(w);
        params["paperHeight"] = json!(h);
    }
    if let Some(ref margin) = opts.margin {
        let inches = farsite_runtime::parse_margin_inches(margin);
        params["marginTop"] = json!(inches);
        params["marginBottom"] = json!(inches);
        params["marginLeft"] = json!(inches);
        params["marginRight"] = json!(inches);
    }
    if let Some(ranges) = opts.page_ranges.as_deref().filter(|ranges| !ranges.trim().is_empty()) {
        params["pageRanges"] = json!(ranges);
    }
    if let Some(scale) = opts.scale {
        params["scale"] = json!(scale);
    }
    if opts.header_template.is_some() || opts.footer_template.is_some() {
        params["displayHeaderFooter"] = json!(true);
        if let Some(ref template) = opts.header_template {
            params["headerTemplate"] = json!(template);
        }
        if let Some(ref template) = opts.footer_template {
            params["footerTemplate"] = json!(template);
        }
    }
    params
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

#[cfg(test)]
mod pdf_params_tests {
    use super::*;

    #[test]
    fn print_pdf_params_include_page_ranges_and_scale() {
        let mut opts = PdfOptions::from_path("");
        opts.page_ranges = Some("1-3,5".into());
        opts.scale = Some(0.75);
        let params = print_pdf_params(&opts);
        assert_eq!(params["pageRanges"], "1-3,5");
        assert_eq!(params["scale"], 0.75);
    }
}
