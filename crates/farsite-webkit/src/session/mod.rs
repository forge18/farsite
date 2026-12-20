//! Real WebKit tab session over the inspector pipe or W3C WebDriver,
//! sharing `farsite-runtime`'s `PRELOAD_SCRIPT`, `PageSnapshot` IR, and `SemanticGraph`.

#![allow(
    clippy::result_large_err,
    reason = "Preserve the ActionDiagnostic API with qualified refs."
)]

mod input;
mod inspector;
mod inspector_input;
mod network;
mod webdriver;

use crate::inspector::PageSettings;
use crate::launcher::parse_proxy;
use crate::transport::{WebDriverClient, WebKitError};
use farsite_net::MockRule;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EngineKind, HttpPolicy, PageSnapshot,
};
use farsite_runtime::PRELOAD_SCRIPT;
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebKitNetworkEntry {
    pub id: u64,
    pub method: String,
    pub url: String,
    pub status: u16,
    #[serde(default = "unknown_protocol")]
    pub http_version: String,
    #[serde(default)]
    pub truncated: bool,
    pub mime_type: Option<String>,
    pub request_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,
    pub response_headers: Vec<(String, String)>,
    pub failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
}

fn unknown_protocol() -> String {
    "unknown".into()
}

impl WebKitNetworkEntry {
    pub(crate) fn into_har_entry(self) -> farsite_runtime::HarNetEntry {
        farsite_runtime::HarNetEntry {
            method: self.method,
            url: self.url,
            status: self.status,
            http_version: self.http_version,
            mime_type: self.mime_type,
            request_headers: self.request_headers,
            response_headers: self.response_headers,
            body_text: if self.truncated { None } else { self.body },
            body_base64: if self.truncated {
                None
            } else {
                self.body_base64
            },
            duration_ms: None,
            started_date_time: None,
            request_post_data: self.request_body,
            timings: None,
        }
    }
}

pub type WebKitStorageState = farsite_runtime::BrowserStorageState;
pub type WebKitCheckpoint = farsite_runtime::BrowserCheckpoint;

pub struct WebKitTab {
    pub id: u64,
    pub attached: bool,
    client: WebDriverClient,
    session_id: String,
    backend: webdriver::Backend,
    frame_owners: std::collections::HashMap<u64, (u64, u64)>,
    driver_document: Option<String>,
    doc_epoch: u64,
    last_dialog: std::sync::Mutex<Option<String>>,
    url: String,
    viewport: (u32, u32),
    generation: u64,
    snapshot: PageSnapshot,
    graph: SemanticGraph,
    semantic_options: SemanticOptions,
    dialog_policy: (DialogAction, Option<String>),
    http_policy: HttpPolicy,
    mocks: Vec<MockRule>,
    extra_headers: Vec<(String, String)>,
    init_scripts: Vec<String>,
}

impl WebKitTab {
    #[allow(clippy::too_many_arguments)]
    pub async fn open_with_options(
        client: WebDriverClient,
        tab_id: u64,
        url: &str,
        viewport: (u32, u32),
        attached: bool,
        ignore_https_errors: bool,
        proxy: Option<&str>,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        initial_storage: Option<&WebKitStorageState>,
        init_scripts: &[String],
        extra_headers: &[(String, String)],
    ) -> Result<Self, WebKitError> {
        if let Err(reason) = http_policy.check("GET", url) {
            return Err(WebKitError::Transport(reason));
        }
        if client.inspector.is_none() {
            webdriver::validate_network(&http_policy, &mocks, extra_headers)?;
            if let Some(storage) = initial_storage {
                webdriver::validate_storage(storage)?;
            }
        }
        let client = if initial_storage.is_some() {
            client.isolated()
        } else {
            client
        };
        let page = if client.inspector.is_some() {
            let proxy_settings = parse_proxy(proxy)?;
            let mut upstream = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .danger_accept_invalid_certs(ignore_https_errors);
            if let Some(proxy) = &proxy_settings {
                let mut upstream_proxy = reqwest::Proxy::all(&proxy.server)
                    .map_err(|e| WebKitError::Transport(e.to_string()))?;
                if let Some((username, password)) = &proxy.credentials {
                    upstream_proxy = upstream_proxy.basic_auth(username, password);
                }
                upstream = upstream.proxy(upstream_proxy);
            }
            let mut headers = extra_headers.to_vec();
            if let Some(authorization) = proxy_settings
                .as_ref()
                .and_then(|settings| settings.authorization.as_ref())
            {
                headers.retain(|(name, _)| !name.eq_ignore_ascii_case("proxy-authorization"));
                headers.push(("Proxy-Authorization".into(), authorization.clone()));
            }
            let settings = PageSettings {
                viewport,
                bootstrap: bootstrap_script(init_scripts),
                policy: http_policy.clone(),
                routes: farsite_net::RouteInterceptor::from_rules(mocks.clone()),
                headers,
                auth_origin: reqwest::Url::parse(url)
                    .ok()
                    .map(|u| u.origin().ascii_serialization()),
                upstream: upstream
                    .build()
                    .map_err(|e| WebKitError::Transport(e.to_string()))?,
                dialog: (DialogAction::Accept, None),
                emulation: Default::default(),
            };
            Some(
                client
                    .open_page(
                        settings,
                        ignore_https_errors,
                        proxy_settings
                            .as_ref()
                            .map(|settings| settings.server.as_str()),
                    )
                    .await?,
            )
        } else {
            None
        };
        let session_id = if let Some(page) = &page {
            page.id.clone()
        } else {
            let id = client.create_session(ignore_https_errors, proxy).await?;
            let _ = client
                .post(
                    &id,
                    "/window/rect",
                    json!({"width":viewport.0,"height":viewport.1}),
                )
                .await;
            id
        };

        let empty_snap = PageSnapshot {
            url: url.to_string(),
            title: String::new(),
            generation: 1,
            tab_id,
            doc_epoch: 1,
            engine: EngineKind::Webkit,
            viewport,
            frames: Vec::new(),
            nodes: Vec::new(),
            dirty_ids: Vec::new(),
            removed_refs: Vec::new(),
            active_dialog: None,
        };
        let empty_graph = SemanticGraph::from_snapshot(&empty_snap, SemanticOptions::default());
        let mut tab = Self {
            id: tab_id,
            attached,
            client: client.clone(),
            session_id: session_id.clone(),
            backend: match page {
                Some(page) => webdriver::Backend::Inspector(page),
                None => webdriver::Backend::Driver(Box::new(webdriver::Driver::new(
                    client.clone(),
                    session_id.clone(),
                ))),
            },
            frame_owners: Default::default(),
            driver_document: None,
            doc_epoch: 1,
            last_dialog: Default::default(),
            url: url.to_string(),
            viewport,
            generation: 1,
            snapshot: empty_snap,
            graph: empty_graph,
            semantic_options: SemanticOptions::default(),
            dialog_policy: (DialogAction::Accept, None),
            http_policy,
            mocks,
            extra_headers: extra_headers.to_vec(),
            init_scripts: init_scripts.to_vec(),
        };

        let result = async {
            if let Ok(driver) = tab.backend.driver() {
                driver.initialize_handles().await;
            }
            if let Some(st) = initial_storage {
                if tab.backend.page().is_some() {
                    for cookie in &st.cookies {
                        tab.set_cookie_raw(cookie).await?;
                    }
                    tab.set_storage_bootstrap(st).await?;
                    tab.navigate(url).await?;
                    tab.backend.page().unwrap().finish_storage_restore().await?;
                } else {
                    tab.navigate(url).await?;
                    tab.apply_storage_state(st).await?;
                    tab.navigate(url).await?;
                }
            } else {
                tab.navigate(url).await?;
            }
            tab.refresh_snapshot(SemanticOptions::default()).await?;
            Ok::<_, WebKitError>(())
        }
        .await;
        if let Err(e) = result {
            tab.close().await;
            return Err(e);
        }
        Ok(tab)
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn snapshot(&self) -> &PageSnapshot {
        &self.snapshot
    }

    pub fn graph(&self) -> &SemanticGraph {
        &self.graph
    }

    pub fn client(&self) -> WebDriverClient {
        self.client.clone()
    }

    pub async fn navigate_to(
        &mut self,
        url: &str,
        sem_opts: SemanticOptions,
    ) -> Result<&PageSnapshot, WebKitError> {
        self.navigate(url).await?;
        self.generation += 1;
        self.refresh_snapshot(sem_opts).await
    }

    pub async fn restore_checkpoint(
        &mut self,
        cp: &WebKitCheckpoint,
        sem_opts: SemanticOptions,
    ) -> Result<&PageSnapshot, WebKitError> {
        if self.backend.page().is_some() {
            for cookie in &cp.storage.cookies {
                self.set_cookie_raw(cookie).await?;
            }
            self.set_storage_bootstrap(&cp.storage).await?;
        } else {
            webdriver::validate_storage(&cp.storage)?;
            self.navigate(&cp.url).await?;
            self.apply_storage_state(&cp.storage).await?;
        }
        self.navigate(&cp.url).await?;
        self.refresh_snapshot(sem_opts).await
    }

    async fn navigate(&mut self, url: &str) -> Result<(), WebKitError> {
        if let Err(reason) = self.http_policy.check("GET", url) {
            return Err(WebKitError::Transport(reason));
        }
        if let Some(page) = self.backend.page() {
            let _ = page.capture_origins().await;
            page.state.lock().unwrap().navigation_error = None;
            page.install_bootstrap().await?;
            let result = page
                .pipe
                .root(
                    "Playwright.navigate",
                    json!({"pageProxyId":page.id,"url":url}),
                )
                .await?;
            self.wait_for_navigation(result["loaderId"].as_str(), Duration::from_secs(30))
                .await?;
            self.url = url.to_string();
            return Ok(());
        }
        webdriver::validate_network(&self.http_policy, &self.mocks, &self.extra_headers)?;
        self.doc_epoch += 1;
        let _ = self
            .backend
            .driver()?
            .post("/url", json!({ "url": url }))
            .await?;
        self.url = url.to_string();
        self.install_runtime().await?;
        Ok(())
    }

    async fn install_runtime(&mut self) -> Result<(), WebKitError> {
        if self.backend.page().is_some() {
            return Ok(());
        }
        self.execute_sync(PRELOAD_SCRIPT).await?;
        self.apply_network_shims().await?;
        for script in &self.init_scripts {
            self.execute_sync(script).await?;
        }
        let driver = self.backend.driver()?;
        let cfg = driver.emulation.lock().unwrap().clone();
        let patch = farsite_runtime::build_browser_emulation_js(&cfg);
        if !patch.is_empty() {
            driver.execute_sync(&patch).await?;
        }
        self.driver_document = driver.document_token(true).await?;
        if self.driver_document.is_none() {
            return Err(crate::pipe::transport(
                "WebDriver document identity is unavailable",
            ));
        }
        Ok(())
    }

    async fn apply_network_shims(&self) -> Result<(), WebKitError> {
        if let Some(page) = self.backend.page() {
            let headers: serde_json::Map<String, Value> = self
                .extra_headers
                .iter()
                .filter(|(k, _)| {
                    !k.eq_ignore_ascii_case("authorization")
                        && !k.eq_ignore_ascii_case("proxy-authorization")
                })
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            {
                let mut state = page.state.lock().unwrap();
                state.settings.policy = self.http_policy.clone();
                let proxy_authorization = state
                    .settings
                    .headers
                    .iter()
                    .filter(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization"))
                    .cloned()
                    .collect::<Vec<_>>();
                state.settings.headers = self.extra_headers.clone();
                state.settings.headers.extend(proxy_authorization);
            }
            page.target("Network.setExtraHTTPHeaders", json!({"headers":headers}))
                .await?;
            return Ok(());
        }
        self.backend
            .driver()?
            .install_network(&self.http_policy, &self.mocks, &self.extra_headers)
            .await
    }

    async fn execute_sync(&self, script: &str) -> Result<Value, WebKitError> {
        if let Some(page) = self.backend.page() {
            return page
                .evaluate(&format!("(function(){{{script}\n}})()"), None, true)
                .await;
        }
        self.backend.driver()?.execute_sync(script).await
    }

    pub async fn eval(&mut self, expression: &str) -> Result<String, WebKitError> {
        match &self.backend {
            webdriver::Backend::Inspector(page) => {
                Self::inspector_eval(page, expression, None).await
            }
            webdriver::Backend::Driver(driver) => driver.eval(expression).await,
        }
    }

    pub async fn eval_in_frame(
        &mut self,
        frame_id: u64,
        expression: &str,
    ) -> Result<String, WebKitError> {
        if frame_id == 0 {
            return self.eval(expression).await;
        }
        if let Some(page) = self.backend.page() {
            let (target, context) = self.frame_context(frame_id).await?;
            return Self::inspector_eval(page, expression, Some((&target, context))).await;
        }
        self.backend
            .driver()?
            .eval_in_frame(frame_id, expression)
            .await
    }

    pub async fn find_by_selector(
        &mut self,
        selector: &str,
        xpath: bool,
        limit: usize,
        frame_id: Option<u64>,
        pierce_shadow: bool,
    ) -> Result<Value, WebKitError> {
        let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".into());
        let fid = frame_id.unwrap_or(0);
        let epoch = self.doc_epoch;
        let raw = self.eval_in_frame(fid, &format!("globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow})")).await?;
        let mut parsed: Value = serde_json::from_str(&raw).map_err(|e| WebKitError::Protocol {
            error: "invalid_json".into(),
            message: e.to_string(),
        })?;
        self.refresh_snapshot(self.semantic_options).await?;
        if let Some(arr) = parsed.get_mut("hits").and_then(Value::as_array_mut) {
            let stride_base = fid.saturating_mul(farsite_runtime::FRAME_ID_STRIDE);
            arr.retain(|item| {
                epoch == self.doc_epoch
                    && item["id"].as_u64().is_some_and(|id| {
                        id > 0
                            && id < farsite_runtime::FRAME_ID_STRIDE
                            && self
                                .snapshot
                                .nodes
                                .iter()
                                .any(|node| node.id == stride_base + id && node.frame_id == fid)
                    })
            });
            for item in arr {
                let local_id = item["id"].as_u64().unwrap_or(0);
                let global_id = stride_base + local_id;
                item["ref"] = Value::String(self.snapshot.node_ref(global_id).to_string());
                item["frame_id"] = json!(fid);
            }
        }
        Ok(parsed)
    }

    pub async fn refresh_snapshot(
        &mut self,
        sem_opts: SemanticOptions,
    ) -> Result<&PageSnapshot, WebKitError> {
        self.semantic_options = sem_opts;
        if self.backend.page().is_some() {
            return self.refresh_inspector_snapshot(sem_opts).await;
        }
        let document = self.backend.driver()?.document_token(true).await?;
        if document.is_none() {
            return Err(crate::pipe::transport(
                "WebDriver document identity is unavailable",
            ));
        }
        if self.driver_document != document {
            self.doc_epoch += 1;
            self.install_runtime().await?;
        }
        self.execute_sync(PRELOAD_SCRIPT).await?;
        let next_gen = self.generation.max(1);
        let expr = farsite_runtime::collect_snapshot_expr(0, 0.0, 0.0, next_gen, 0);
        let raw = self
            .execute_sync(&format!(
                "return globalThis.__farsiteCollectSnapshot ? {expr} : JSON.stringify({{url:location.href,title:document.title,viewport:[window.innerWidth||1280,window.innerHeight||720],nodes:[],dirty_ids:[],removed_refs:[],iframe_rects:[]}});"
            ))
            .await?;
        let json_str = raw.as_str().unwrap_or("{}");
        let payload = farsite_runtime::decode_frame_snapshot(json_str).map_err(|message| {
            WebKitError::Protocol {
                error: "snapshot_parse".into(),
                message,
            }
        })?;
        let children = self
            .backend
            .driver()?
            .collect_frames(&payload, next_gen)
            .await;
        self.frame_owners = children
            .iter()
            .filter_map(|(id, _, _, p)| Some((*id, (p.parent_frame_id?, p.owner_node_id?))))
            .collect();
        self.generation = next_gen;
        self.url = payload.url.clone();
        let mut snap = farsite_runtime::stitch_page_snapshot(
            EngineKind::Webkit,
            payload,
            children,
            self.generation,
            None,
        );
        self.qualify_snapshot(&mut snap);
        self.graph = SemanticGraph::from_snapshot(&snap, sem_opts);
        self.snapshot = snap;
        Ok(&self.snapshot)
    }

    pub async fn settle(&self, timeout: Duration) -> Result<(), ActionDiagnostic> {
        tokio::time::timeout(timeout, async {
            match &self.backend {
                webdriver::Backend::Inspector(_) => self.wait_for_navigation(None, timeout).await,
                webdriver::Backend::Driver(driver) => {
                    loop {
                        if self.handle_pending_alert().await.is_some() {
                            return Ok(());
                        }
                        let ready = driver.eval("document.readyState === 'complete' && (!globalThis.__farsiteNavPending || !globalThis.__farsiteNavToken)").await?;
                        if ready == "true" {
                            return Ok(());
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                }
            }
        }).await.map_err(|_| diag_err(DiagnosticCode::SettleTimeout, "WebKit navigation did not settle before the deadline"))?
          .map_err(|e| {
              let message = e.to_string();
              let code = if message.contains("navigation did not settle") { DiagnosticCode::SettleTimeout } else { DiagnosticCode::Detached };
              diag_err(code, message)
          })
    }

    async fn handle_pending_alert(&self) -> Option<String> {
        if let Some(page) = self.backend.page() {
            return page.state.lock().unwrap().last_dialog.clone();
        }
        let text = self
            .backend
            .driver()
            .ok()?
            .get("/alert/text")
            .await
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))?;
        if let Some(ref p) = self.dialog_policy.1 {
            let _ = self
                .backend
                .driver()
                .ok()?
                .post("/alert/text", json!({ "text": p }))
                .await;
        }
        let ep = match self.dialog_policy.0 {
            DialogAction::Accept => "/alert/accept",
            DialogAction::Dismiss => "/alert/dismiss",
        };
        let _ = self.backend.driver().ok()?.post(ep, json!({})).await;
        *self.last_dialog.lock().unwrap() = Some(text.clone());
        Some(text)
    }

    pub async fn back(&mut self, sem_opts: SemanticOptions) -> Result<(), WebKitError> {
        if self.backend.page().is_some() {
            self.history_navigation("Page.goBack").await?;
            self.generation += 1;
            self.refresh_snapshot(sem_opts).await?;
            return Ok(());
        }
        self.doc_epoch += 1;
        self.generation += 1;
        let _ = self.backend.driver()?.post("/back", json!({})).await?;
        self.install_runtime().await?;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn forward(&mut self, sem_opts: SemanticOptions) -> Result<(), WebKitError> {
        if self.backend.page().is_some() {
            self.history_navigation("Page.goForward").await?;
            self.generation += 1;
            self.refresh_snapshot(sem_opts).await?;
            return Ok(());
        }
        self.doc_epoch += 1;
        self.generation += 1;
        let _ = self.backend.driver()?.post("/forward", json!({})).await?;
        self.install_runtime().await?;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn reload(&mut self, sem_opts: SemanticOptions) -> Result<(), WebKitError> {
        if self.backend.page().is_some() {
            self.history_navigation("Page.reload").await?;
            self.generation += 1;
            self.refresh_snapshot(sem_opts).await?;
            return Ok(());
        }
        self.doc_epoch += 1;
        self.generation += 1;
        let _ = self.backend.driver()?.post("/refresh", json!({})).await?;
        self.install_runtime().await?;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn set_content(
        &mut self,
        html: &str,
        sem_opts: SemanticOptions,
    ) -> Result<(), WebKitError> {
        self.doc_epoch += 1;
        let enc = serde_json::to_string(html).unwrap_or_else(|_| "\"\"".into());
        let _ = self
            .eval(&format!(
                "document.open(); document.write({enc}); document.close(); true"
            ))
            .await?;
        if let Some(page) = self.backend.page() {
            page.evaluate(PRELOAD_SCRIPT, None, true).await?;
            page.state.lock().unwrap().epoch += 1;
        } else {
            self.install_runtime().await?;
        }
        self.generation += 1;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn checkpoint(&mut self, name: &str) -> Result<WebKitCheckpoint, WebKitError> {
        let storage = self.export_storage_state().await?;
        Ok(WebKitCheckpoint {
            name: name.to_string(),
            url: self.url.clone(),
            viewport: self.viewport,
            storage,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fork_from_checkpoint_with_options(
        client: WebDriverClient,
        new_tab_id: u64,
        cp: &WebKitCheckpoint,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        init_scripts: &[String],
        extra_headers: &[(String, String)],
    ) -> Result<Self, WebKitError> {
        Self::open_with_options(
            client,
            new_tab_id,
            &cp.url,
            cp.viewport,
            false,
            false,
            None,
            http_policy,
            mocks,
            Some(&cp.storage),
            init_scripts,
            extra_headers,
        )
        .await
    }

    pub async fn close(&self) {
        if let Some(browser) = &self.client.inspector {
            let _ = browser.close_page(&self.session_id).await;
        } else if let Ok(driver) = self.backend.driver() {
            driver.close().await;
        }
    }
}

fn wd_key_value(key: &str) -> String {
    farsite_runtime::w3c_key_value(key)
}

fn diag_err(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

fn bootstrap_script(init_scripts: &[String]) -> String {
    let mut script = PRELOAD_SCRIPT.to_string();
    for init in init_scripts {
        script.push_str("\n;");
        script.push_str(init);
        script.push_str("\n;");
    }
    script
}
