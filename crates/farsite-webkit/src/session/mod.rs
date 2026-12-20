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

use crate::inspector::{Page, PageSettings};
use crate::transport::{WebDriverClient, WebKitError};
use farsite_net::MockRule;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EngineKind, HttpPolicy, PageSnapshot,
};
use farsite_runtime::PRELOAD_SCRIPT;
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebKitNetworkEntry {
    pub id: u64,
    pub method: String,
    pub url: String,
    pub status: u16,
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

impl WebKitNetworkEntry {
    pub(crate) fn into_har_entry(self) -> farsite_runtime::HarNetEntry {
        farsite_runtime::HarNetEntry {
            method: self.method,
            url: self.url,
            status: self.status,
            http_version: "HTTP/1.1".into(),
            mime_type: self.mime_type,
            request_headers: self.request_headers,
            response_headers: self.response_headers,
            body_text: self.body,
            body_base64: self.body_base64,
            duration_ms: None,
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
    page: Option<Arc<Page>>,
    doc_epoch: u64,
    last_dialog: std::sync::Mutex<Option<String>>,
    url: String,
    viewport: (u32, u32),
    generation: u64,
    snapshot: PageSnapshot,
    graph: SemanticGraph,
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
        let client = if initial_storage.is_some() {
            client.isolated()
        } else {
            client
        };
        let page = if client.inspector.is_some() {
            let mut upstream = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_secs(30))
                .danger_accept_invalid_certs(ignore_https_errors);
            if let Some(proxy) = proxy {
                let url = if proxy.contains("://") {
                    proxy.to_string()
                } else {
                    format!("http://{proxy}")
                };
                upstream = upstream.proxy(
                    reqwest::Proxy::all(url).map_err(|e| WebKitError::Transport(e.to_string()))?,
                );
            }
            let settings = PageSettings {
                viewport,
                bootstrap: bootstrap_script(init_scripts),
                policy: http_policy.clone(),
                routes: farsite_net::RouteInterceptor::from_rules(mocks.clone()),
                headers: extra_headers.to_vec(),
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
                    .open_page(settings, ignore_https_errors, proxy)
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
            client,
            session_id,
            page,
            doc_epoch: 1,
            last_dialog: Default::default(),
            url: url.to_string(),
            viewport,
            generation: 1,
            snapshot: empty_snap,
            graph: empty_graph,
            dialog_policy: (DialogAction::Accept, None),
            http_policy,
            mocks,
            extra_headers: extra_headers.to_vec(),
            init_scripts: init_scripts.to_vec(),
        };

        let result = async {
            if let Some(st) = initial_storage {
                if tab.page.is_some() {
                    for cookie in &st.cookies {
                        tab.set_cookie_raw(cookie).await?;
                    }
                    tab.set_storage_bootstrap(st).await?;
                    tab.navigate(url).await?;
                    tab.page.as_ref().unwrap().finish_storage_restore().await?;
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
        self.refresh_snapshot(sem_opts).await
    }

    pub async fn restore_checkpoint(
        &mut self,
        cp: &WebKitCheckpoint,
        sem_opts: SemanticOptions,
    ) -> Result<&PageSnapshot, WebKitError> {
        if self.page.is_some() {
            for cookie in &cp.storage.cookies {
                self.set_cookie_raw(cookie).await?;
            }
            self.set_storage_bootstrap(&cp.storage).await?;
        } else {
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
        if let Some(page) = &self.page {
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
            self.wait_for_navigation(result["loaderId"].as_str())
                .await?;
            self.url = url.to_string();
            return Ok(());
        }
        self.doc_epoch += 1;
        let _ = self
            .client
            .post(&self.session_id, "/url", json!({ "url": url }))
            .await?;
        self.url = url.to_string();
        self.install_runtime().await;
        Ok(())
    }

    async fn install_runtime(&self) {
        if self.page.is_some() {
            return;
        }
        let _ = self.execute_sync(PRELOAD_SCRIPT).await;
        let _ = self.apply_network_shims().await;
        for script in &self.init_scripts {
            let _ = self.execute_sync(script).await;
        }
    }

    async fn apply_network_shims(&self) -> Result<(), WebKitError> {
        if let Some(page) = &self.page {
            let headers: serde_json::Map<String, Value> = self
                .extra_headers
                .iter()
                .filter(|(k, _)| !k.eq_ignore_ascii_case("authorization"))
                .map(|(k, v)| (k.clone(), json!(v)))
                .collect();
            {
                let mut state = page.state.lock().unwrap();
                state.settings.policy = self.http_policy.clone();
                state.settings.headers = self.extra_headers.clone();
            }
            page.target("Network.setExtraHTTPHeaders", json!({"headers":headers}))
                .await?;
            return Ok(());
        }
        let req_rules: Vec<Value> = self
            .mocks
            .iter()
            .filter(|m| m.stage == farsite_proto::InterceptStage::Request)
            .map(|m| {
                Ok::<_, WebKitError>(json!({
                    "url_pattern": m.url_pattern,
                    "action": m.action,
                    "status": m.status,
                    "content_type": m.content_type,
                    "body": std::str::from_utf8(&m.body).map_err(|_| crate::pipe::transport("binary routing requires the inspector backend"))?,
                    "delay_ms": m.delay_ms,
                }))
            })
            .collect::<Result<_, _>>()?;
        let resp_rules: Vec<Value> = self
            .mocks
            .iter()
            .filter(|m| m.stage == farsite_proto::InterceptStage::Response)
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
        let req_json = serde_json::to_string(&req_rules).unwrap_or_else(|_| "[]".into());
        let resp_json = serde_json::to_string(&resp_rules).unwrap_or_else(|_| "[]".into());
        let hdrs_json = serde_json::to_string(&self.extra_headers).unwrap_or_else(|_| "[]".into());
        let policy_json = if self.http_policy.is_empty() {
            "null".to_string()
        } else {
            serde_json::to_string(&self.http_policy).unwrap_or_else(|_| "null".into())
        };
        let shim = format!(
            "(() => {{ \
                if (globalThis.__farsiteSetHttpPolicy) globalThis.__farsiteSetHttpPolicy({policy_json}); \
                if (globalThis.__farsiteSetExtraHeaders) globalThis.__farsiteSetExtraHeaders({hdrs_json}); \
                if (globalThis.__farsiteSetRequestRules) globalThis.__farsiteSetRequestRules({req_json}); \
                if (globalThis.__farsiteSetResponseRules) globalThis.__farsiteSetResponseRules({resp_json}); \
                return true; \
            }})()"
        );
        let _ = self.execute_sync(&shim).await?;
        Ok(())
    }

    async fn execute_sync(&self, script: &str) -> Result<Value, WebKitError> {
        if let Some(page) = &self.page {
            return page
                .evaluate(&format!("(function(){{{script}\n}})()"), None, true)
                .await;
        }
        self.client
            .post(
                &self.session_id,
                "/execute/sync",
                json!({ "script": script, "args": [] }),
            )
            .await
    }

    async fn execute_async(&self, script: &str) -> Result<Value, WebKitError> {
        self.client
            .post(
                &self.session_id,
                "/execute/async",
                json!({ "script": script, "args": [] }),
            )
            .await
    }

    pub async fn eval(&mut self, expression: &str) -> Result<String, WebKitError> {
        if let Some(page) = &self.page {
            return Self::inspector_eval(page, expression, None).await;
        }
        let expr_json = serde_json::to_string(expression).unwrap_or_else(|_| "\"\"".into());
        let val = if expression.trim_start().starts_with("(async") || expression.contains(".then(")
        {
            let wrapped = format!(
                "const __done = arguments[arguments.length - 1]; \
                 Promise.resolve().then(() => (0, eval)({expr_json})).then((__r) => {{ \
                   if (__r === undefined) __done('undefined'); \
                   else if (typeof __r === 'string') __done(__r); \
                   else {{ try {{ __done(JSON.stringify(__r)); }} catch (_) {{ __done(String(__r)); }} }} \
                 }}, (e) => __done('Error: ' + String(e)));"
            );
            self.execute_async(&wrapped).await?
        } else {
            let wrapped = format!(
                "const __r = (0, eval)({expr_json}); if (__r === undefined) return 'undefined'; if (typeof __r === 'string') return __r; try {{ return JSON.stringify(__r); }} catch (_) {{ return String(__r); }}"
            );
            self.execute_sync(&wrapped).await?
        };
        Ok(match val {
            Value::String(s) => s,
            Value::Null => "null".into(),
            other => other.to_string(),
        })
    }

    pub async fn eval_in_frame(
        &mut self,
        frame_id: u64,
        expression: &str,
    ) -> Result<String, WebKitError> {
        if frame_id == 0 {
            return self.eval(expression).await;
        }
        if let Some(page) = &self.page {
            let (target, context) = self.frame_context(frame_id).await?;
            return Self::inspector_eval(page, expression, Some((&target, context))).await;
        }
        let url_hint = self
            .snapshot
            .frames
            .iter()
            .find(|f| f.frame_id == frame_id)
            .map(|f| f.url.clone())
            .unwrap_or_default();
        let hint_json = serde_json::to_string(&url_hint).unwrap_or_else(|_| "\"\"".into());
        let expr_json = serde_json::to_string(expression).unwrap_or_else(|_| "\"\"".into());
        let raw = self
            .eval(&format!(
                "globalThis.__farsiteEvalSameOriginFrame ? globalThis.__farsiteEvalSameOriginFrame({hint_json}, {expr_json}) : JSON.stringify({{ok:false,error:'frame not found'}})"
            ))
            .await?;
        let parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "ok": false }));
        if parsed["ok"].as_bool() == Some(true) {
            Ok(parsed["value"].as_str().unwrap_or("").to_string())
        } else {
            Err(WebKitError::Protocol {
                error: "no such frame".into(),
                message: parsed["error"]
                    .as_str()
                    .unwrap_or("frame not found")
                    .to_string(),
            })
        }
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
        let raw = if self.page.is_some() {
            self.eval_in_frame(fid,&format!("globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow})")).await?
        } else if fid > 0 {
            let url_hint = self
                .snapshot
                .frames
                .iter()
                .find(|f| f.frame_id == fid)
                .map(|f| f.url.clone())
                .unwrap_or_default();
            let hint_json = serde_json::to_string(&url_hint).unwrap_or_else(|_| "\"\"".into());
            self.eval(&format!(
                "globalThis.__farsiteFindSelectorInFrame ? globalThis.__farsiteFindSelectorInFrame({hint_json}, {sel_json}, {xpath}, {limit}, {pierce_shadow}) : JSON.stringify({{hits:[]}})"
            ))
            .await?
        } else {
            self.eval(&format!(
                "globalThis.__farsiteFindSelector ? globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow}) : JSON.stringify({{hits:[]}})"
            ))
            .await?
        };
        let mut parsed: Value = serde_json::from_str(&raw).map_err(|e| WebKitError::Protocol {
            error: "invalid_json".into(),
            message: e.to_string(),
        })?;
        if let Some(arr) = parsed.get_mut("hits").and_then(Value::as_array_mut) {
            let stride_base = fid.saturating_mul(farsite_runtime::FRAME_ID_STRIDE);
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
        if self.page.is_some() {
            return self.refresh_inspector_snapshot(sem_opts).await;
        }
        let _ = self.execute_sync(PRELOAD_SCRIPT).await;
        let next_gen = self.generation + 1;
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
        self.generation = next_gen;
        self.url = payload.url.clone();
        let mut snap = farsite_runtime::stitch_page_snapshot(
            EngineKind::Webkit,
            payload,
            Vec::new(),
            self.generation,
            None,
        );
        self.qualify_snapshot(&mut snap);
        self.graph = SemanticGraph::from_snapshot(&snap, sem_opts);
        self.snapshot = snap;
        Ok(&self.snapshot)
    }

    pub async fn settle(&self, _timeout: Duration) -> Result<(), ActionDiagnostic> {
        if self.page.is_some() {
            self.wait_for_navigation(None)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        } else {
            let _ = self.handle_pending_alert().await;
        }
        Ok(())
    }

    async fn handle_pending_alert(&self) -> Option<String> {
        if let Some(page) = &self.page {
            return page.state.lock().unwrap().last_dialog.clone();
        }
        let text = self
            .client
            .get(&self.session_id, "/alert/text")
            .await
            .ok()
            .and_then(|v| v.as_str().map(ToString::to_string))?;
        if let Some(ref p) = self.dialog_policy.1 {
            let _ = self
                .client
                .post(&self.session_id, "/alert/text", json!({ "text": p }))
                .await;
        }
        let ep = match self.dialog_policy.0 {
            DialogAction::Accept => "/alert/accept",
            DialogAction::Dismiss => "/alert/dismiss",
        };
        let _ = self.client.post(&self.session_id, ep, json!({})).await;
        *self.last_dialog.lock().unwrap() = Some(text.clone());
        Some(text)
    }

    pub async fn back(&mut self, sem_opts: SemanticOptions) -> Result<(), WebKitError> {
        if self.page.is_some() {
            self.history_navigation("Page.goBack").await?;
            self.refresh_snapshot(sem_opts).await?;
            return Ok(());
        }
        self.doc_epoch += 1;
        let _ = self
            .client
            .post(&self.session_id, "/back", json!({}))
            .await?;
        self.install_runtime().await;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn forward(&mut self, sem_opts: SemanticOptions) -> Result<(), WebKitError> {
        if self.page.is_some() {
            self.history_navigation("Page.goForward").await?;
            self.refresh_snapshot(sem_opts).await?;
            return Ok(());
        }
        self.doc_epoch += 1;
        let _ = self
            .client
            .post(&self.session_id, "/forward", json!({}))
            .await?;
        self.install_runtime().await;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn reload(&mut self, sem_opts: SemanticOptions) -> Result<(), WebKitError> {
        if self.page.is_some() {
            self.history_navigation("Page.reload").await?;
            self.refresh_snapshot(sem_opts).await?;
            return Ok(());
        }
        self.doc_epoch += 1;
        let _ = self
            .client
            .post(&self.session_id, "/refresh", json!({}))
            .await?;
        self.install_runtime().await;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn set_content(
        &mut self,
        html: &str,
        sem_opts: SemanticOptions,
    ) -> Result<(), WebKitError> {
        if self.page.is_some() {
            self.doc_epoch += 1;
        }
        let enc = serde_json::to_string(html).unwrap_or_else(|_| "\"\"".into());
        let _ = self
            .eval(&format!(
                "document.open(); document.write({enc}); document.close(); true"
            ))
            .await?;
        if let Some(page) = &self.page {
            page.evaluate(PRELOAD_SCRIPT, None, true).await?;
            page.state.lock().unwrap().epoch += 1;
        } else {
            self.install_runtime().await;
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
        } else {
            let _ = self.client.delete_session(&self.session_id).await;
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
