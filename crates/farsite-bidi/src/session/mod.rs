//! Full Gecko Playwright parity over official W3C WebDriver BiDi (`FirefoxTab`):
//! isolated `UserContext`s, multi-frame `PageSnapshot` IR, trusted `input.performActions`,
//! `network.addIntercept` + *ceLLMate* `HttpPolicy`, native dialogs, emulation, PDF/screenshot,
//! `storageState`, event-driven settling, and `UserContext` checkpoints/forks.

mod events;
mod input;
mod network;

use self::events::spawn_bidi_watcher;
use crate::snapshot::{
    BidiFrameRef, collect_bidi_snapshot, ensure_preload_in_context, install_preload_script,
};
use crate::transport::{BidiConnection, BidiError};
use farsite_net::{MockRule, RouteInterceptor};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, EngineKind, HttpPolicy,
    PageSnapshot, SnapshotRef,
};
use farsite_runtime::FRAME_ID_STRIDE;
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BidiNetworkEntry {
    pub id: u64,
    pub request_id: String,
    pub method: String,
    pub url: String,
    pub status: u16,
    pub http_version: String,
    pub mime_type: Option<String>,
    pub request_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,
    pub response_headers: Vec<(String, String)>,
    pub failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

pub type FirefoxStorageState = farsite_runtime::BrowserStorageState;
pub type FirefoxCheckpoint = farsite_runtime::BrowserCheckpoint;

struct SharedBidiState {
    context_id: String,
    child_contexts: Mutex<HashSet<String>>,
    in_flight: AtomicUsize,
    next_net_id: AtomicU64,
    network_history: Mutex<Vec<BidiNetworkEntry>>,
    http_policy: Mutex<HttpPolicy>,
    interceptor: Mutex<RouteInterceptor>,
    extra_headers: Mutex<Vec<(String, String)>>,
    dialog_policy: Mutex<(DialogAction, Option<String>)>,
    last_dialog: Mutex<Option<String>>,
    intercept_id: Mutex<Option<String>>,
    pending_popups: Mutex<Vec<String>>,
    offline: AtomicBool,
    throttle_latency_ms: AtomicU64,
    auth_origin: Mutex<String>,
}

/// Live Firefox tab in a W3C BiDi `UserContext`, shared with its attached popups.
pub struct FirefoxTab {
    pub id: u64,
    bidi: BidiConnection,
    user_context: String,
    context_id: String,
    owns_context: bool,
    init_script_ids: Vec<String>,
    emulate_state: EmulateConfig,
    pub attached: bool,
    viewport: (u32, u32),
    generation: u64,
    last_snapshot: PageSnapshot,
    child_frames: Vec<BidiFrameRef>,
    graph: SemanticGraph,
    shared: Arc<SharedBidiState>,
    watcher: JoinHandle<()>,
}

impl FirefoxTab {
    #[allow(clippy::too_many_arguments)]
    pub async fn open(
        bidi: BidiConnection,
        id: u64,
        url: &str,
        viewport: (u32, u32),
        headed: bool,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        initial_storage: Option<&FirefoxStorageState>,
    ) -> Result<Self, BidiError> {
        Self::open_with_options(
            bidi,
            id,
            url,
            viewport,
            headed,
            http_policy,
            mocks,
            initial_storage,
            false,
            &[],
            &[],
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn open_with_options(
        bidi: BidiConnection,
        id: u64,
        url: &str,
        viewport: (u32, u32),
        headed: bool,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        initial_storage: Option<&FirefoxStorageState>,
        use_default_context: bool,
        init_scripts: &[String],
        extra_headers: &[(String, String)],
    ) -> Result<Self, BidiError> {
        if let Err(reason) = http_policy.check("GET", url) {
            return Err(BidiError::Protocol {
                error: "policy_blocked".into(),
                message: reason,
            });
        }
        let user_context = if use_default_context {
            "default".to_string()
        } else {
            let uc_res = bidi.send("browser.createUserContext", json!({})).await?;
            uc_res["userContext"]
                .as_str()
                .unwrap_or("default")
                .to_string()
        };

        let ctx_res = bidi
            .send(
                "browsingContext.create",
                json!({
                    "type": "tab",
                    "userContext": user_context
                }),
            )
            .await?;
        let context_id = ctx_res["context"]
            .as_str()
            .ok_or_else(|| BidiError::Protocol {
                error: "missing_context".into(),
                message: "browsingContext.create returned no context id".into(),
            })?
            .to_string();

        let _ = bidi
            .send(
                "browsingContext.setViewport",
                json!({
                    "context": context_id,
                    "viewport": { "width": viewport.0, "height": viewport.1 },
                    "devicePixelRatio": 1.0
                }),
            )
            .await;

        let _ = install_preload_script(&bidi, &context_id).await;
        let shared = Arc::new(SharedBidiState {
            context_id: context_id.clone(),
            child_contexts: Mutex::new(HashSet::new()),
            in_flight: AtomicUsize::new(0),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            extra_headers: Mutex::new(extra_headers.to_vec()),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            intercept_id: Mutex::new(None),
            pending_popups: Mutex::new(Vec::new()),
            offline: AtomicBool::new(false),
            throttle_latency_ms: AtomicU64::new(0),
            auth_origin: Mutex::new(farsite_runtime::url_origin(url)),
        });

        let rx = bidi.subscribe();
        let watcher = spawn_bidi_watcher(bidi.clone(), Arc::clone(&shared), rx);
        let placeholder_snap = PageSnapshot {
            url: url.to_string(),
            title: String::new(),
            generation: 1,
            engine: EngineKind::Firefox,
            viewport,
            frames: Vec::new(),
            nodes: Vec::new(),
            dirty_ids: Vec::new(),
            removed_refs: Vec::new(),
            active_dialog: None,
        };
        let placeholder_graph =
            SemanticGraph::from_snapshot(&placeholder_snap, SemanticOptions::default());

        let mut tab = Self {
            id,
            bidi,
            user_context,
            context_id,
            owns_context: true,
            init_script_ids: Vec::new(),
            emulate_state: EmulateConfig {
                viewport: Some(viewport),
                dpr: Some(1.0),
                ..Default::default()
            },
            attached: headed,
            viewport,
            generation: 1,
            last_snapshot: placeholder_snap,
            child_frames: Vec::new(),
            graph: placeholder_graph,
            shared,
            watcher,
        };

        let result = async {
            tab.subscribe_and_intercept().await?;
            for script in init_scripts {
                let id = tab
                    .register_preload_script(&format!("function() {{ {script} }}"))
                    .await?;
                tab.init_script_ids.push(id);
            }
            let storage_script = if let Some(st) = initial_storage {
                for cookie in &st.cookies {
                    let _ = tab.set_cookie_raw(cookie).await;
                }
                tab.install_storage_preload(st).await?
            } else {
                None
            };

            let navigation = tab.navigate_document(url).await;
            if let Some(script) = storage_script {
                tab.bidi
                    .send("script.removePreloadScript", json!({ "script": script }))
                    .await?;
            }
            navigation?;
            tab.finish_navigation(Duration::from_secs(5), SemanticOptions::default())
                .await
        }
        .await;
        if let Err(err) = result {
            tab.close().await;
            return Err(err);
        }
        Ok(tab)
    }

    async fn subscribe_and_intercept(&self) -> Result<(), BidiError> {
        self.bidi
            .send(
                "session.subscribe",
                json!({ "events": [
                    "browsingContext.contextCreated",
                    "browsingContext.contextDestroyed",
                    "network.beforeRequestSent",
                    "network.responseCompleted",
                    "network.fetchError"
                ] }),
            )
            .await?;
        if !self.shared.http_policy.lock().await.is_empty()
            || !self.shared.interceptor.lock().await.is_empty()
            || !self.shared.extra_headers.lock().await.is_empty()
        {
            self.ensure_intercept().await?;
        }
        Ok(())
    }

    async fn install_storage_preload(
        &self,
        st: &FirefoxStorageState,
    ) -> Result<Option<String>, BidiError> {
        if (st.local_storage.is_empty() && st.session_storage.is_empty())
            || st.origin.is_empty()
            || st.origin == "null"
        {
            return Ok(None);
        }
        let origin = json!(st.origin);
        let ls = json!(st.local_storage);
        let ss = json!(st.session_storage);
        let init_fn = format!(
            "() => {{ if (location.origin === {origin} && !globalThis.__farsiteStorageRestored) {{ \
             globalThis.__farsiteStorageRestored = true; \
             try {{ const ls = {ls}; for (const [k,v] of Object.entries(ls)) localStorage.setItem(k,v); }} catch(_){{}} \
             try {{ const ss = {ss}; for (const [k,v] of Object.entries(ss)) sessionStorage.setItem(k,v); }} catch(_){{}} \
             }} }}"
        );
        self.register_preload_script(&init_fn).await.map(Some)
    }

    pub fn context_id(&self) -> &str {
        &self.context_id
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn url(&self) -> &str {
        &self.last_snapshot.url
    }

    pub fn title(&self) -> &str {
        &self.last_snapshot.title
    }

    pub fn snapshot(&self) -> &PageSnapshot {
        &self.last_snapshot
    }

    pub fn graph(&self) -> &SemanticGraph {
        &self.graph
    }

    pub async fn navigate(
        &mut self,
        url: &str,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), BidiError> {
        self.navigate_document(url).await?;
        self.finish_navigation(settle_timeout, options).await
    }

    async fn navigate_document(&self, url: &str) -> Result<(), BidiError> {
        if let Err(reason) = self.shared.http_policy.lock().await.check("GET", url) {
            return Err(BidiError::Protocol {
                error: "policy_blocked".into(),
                message: reason,
            });
        }
        self.bidi
            .send(
                "browsingContext.navigate",
                json!({
                    "context": self.context_id,
                    "url": url,
                    "wait": "complete"
                }),
            )
            .await?;
        Ok(())
    }

    async fn finish_navigation(
        &mut self,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), BidiError> {
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    pub async fn back(
        &mut self,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), BidiError> {
        self.bidi
            .send(
                "browsingContext.traverseHistory",
                json!({ "context": self.context_id, "delta": -1 }),
            )
            .await?;
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    pub async fn forward(
        &mut self,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), BidiError> {
        self.bidi
            .send(
                "browsingContext.traverseHistory",
                json!({ "context": self.context_id, "delta": 1 }),
            )
            .await?;
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    pub async fn reload(
        &mut self,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), BidiError> {
        self.bidi
            .send(
                "browsingContext.reload",
                json!({ "context": self.context_id, "wait": "complete" }),
            )
            .await?;
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    pub async fn settle(&self, timeout: Duration) -> Result<(), ActionDiagnostic> {
        let deadline = Instant::now() + timeout;
        let _ = ensure_preload_in_context(&self.bidi, &self.context_id).await;
        loop {
            let in_flight = self.shared.in_flight.load(Ordering::SeqCst);
            let quiet_ms = self
                .bidi
                .send_with_timeout(
                    "script.evaluate",
                    json!({
                        "expression": "typeof globalThis.__farsiteLastMutationAgeMs === 'function' ? globalThis.__farsiteLastMutationAgeMs() : 100",
                        "target": { "context": self.context_id },
                        "awaitPromise": false,
                        "resultOwnership": "none"
                    }),
                    Duration::from_secs(2),
                )
                .await
                .ok()
                .and_then(|v| v["result"]["value"].as_u64())
                .unwrap_or(100);

            if in_flight == 0 && quiet_ms >= 40 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ActionDiagnostic {
                    code: DiagnosticCode::SettleTimeout,
                    message: format!(
                        "Firefox tab did not settle within {}ms (in_flight={in_flight}, quiet_ms={quiet_ms})",
                        timeout.as_millis()
                    ),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                });
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    pub async fn refresh_snapshot(
        &mut self,
        options: SemanticOptions,
    ) -> Result<&PageSnapshot, BidiError> {
        let active_dialog = self.shared.last_dialog.lock().await.clone();
        let (snap, children) =
            collect_bidi_snapshot(&self.bidi, &self.context_id, self.generation, active_dialog)
                .await?;
        let main_status = {
            let hist = self.shared.network_history.lock().await;
            hist.iter()
                .rev()
                .find(|e| e.status > 0 && e.url == snap.url)
                .map(|e| e.status)
        };
        let mut graph = SemanticGraph::from_snapshot(&snap, options);
        if let Some(status) = main_status {
            graph.set_page_health(farsite_semantic::classify_page_health(&snap, Some(status)));
        }
        self.graph = graph;
        self.last_snapshot = snap;
        self.shared
            .child_contexts
            .lock()
            .await
            .extend(children.iter().map(|child| child.context_id.clone()));
        self.child_frames = children;
        Ok(&self.last_snapshot)
    }

    pub async fn eval_in_frame(
        &mut self,
        frame_id: u64,
        expression: &str,
    ) -> Result<String, BidiError> {
        if frame_id == 0 {
            return self.eval_in_context(&self.context_id, expression).await;
        }
        if let Some(c) = self.child_frames.iter().find(|c| c.frame_idx == frame_id) {
            return self.eval_in_context(&c.context_id, expression).await;
        }
        let url_hint = self
            .last_snapshot
            .frames
            .iter()
            .find(|f| f.frame_id == frame_id)
            .map(|f| f.url.clone())
            .unwrap_or_default();
        let u_json = serde_json::to_string(&url_hint).unwrap_or_else(|_| "\"\"".into());
        let e_json = serde_json::to_string(expression).unwrap_or_else(|_| "\"\"".into());
        self.eval_in_context(
            &self.context_id,
            &format!("globalThis.__farsiteEvalSameOriginFrame({u_json}, {e_json})"),
        )
        .await
    }

    pub async fn find_by_selector(
        &self,
        selector: &str,
        xpath: bool,
        limit: usize,
        frame_id: Option<u64>,
        pierce_shadow: bool,
    ) -> Result<Value, BidiError> {
        let fid = frame_id.unwrap_or(0);
        let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".into());
        let raw = if fid == 0 {
            self.eval_in_context(
                &self.context_id,
                &format!(
                    "globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow})"
                ),
            )
            .await?
        } else if let Some(c) = self.child_frames.iter().find(|c| c.frame_idx == fid) {
            self.eval_in_context(
                &c.context_id,
                &format!(
                    "globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow})"
                ),
            )
            .await?
        } else {
            let url_hint = self
                .last_snapshot
                .frames
                .iter()
                .find(|f| f.frame_id == fid)
                .map(|f| f.url.clone())
                .unwrap_or_default();
            let u_json = serde_json::to_string(&url_hint).unwrap_or_else(|_| "\"\"".into());
            self.eval_in_context(
                &self.context_id,
                &format!(
                    "globalThis.__farsiteFindSelectorInFrame({u_json}, {sel_json}, {xpath}, {limit}, {pierce_shadow})"
                ),
            )
            .await?
        };
        let mut parsed: Value = serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "hits": [] }));
        if let Some(arr) = parsed.get_mut("hits").and_then(Value::as_array_mut) {
            let gen_id = self.generation;
            let stride_base = fid.saturating_mul(FRAME_ID_STRIDE);
            for item in arr {
                let local_id = item["id"].as_u64().unwrap_or(0);
                item["ref"] =
                    Value::String(SnapshotRef::new(gen_id, stride_base + local_id).to_string());
                item["frame_id"] = json!(fid);
            }
        }
        Ok(parsed)
    }

    pub async fn drain_popups(&self) -> Vec<String> {
        let mut guard = self.shared.pending_popups.lock().await;
        std::mem::take(&mut *guard)
    }

    pub fn bidi_connection(&self) -> BidiConnection {
        self.bidi.clone()
    }

    pub fn user_context(&self) -> &str {
        &self.user_context
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn attach_existing_context(
        bidi: BidiConnection,
        id: u64,
        user_context: String,
        context_id: String,
        viewport: (u32, u32),
        attached: bool,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
    ) -> Result<Self, BidiError> {
        let shared = Arc::new(SharedBidiState {
            context_id: context_id.clone(),
            child_contexts: Mutex::new(HashSet::new()),
            in_flight: AtomicUsize::new(0),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            extra_headers: Mutex::new(Vec::new()),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            intercept_id: Mutex::new(None),
            pending_popups: Mutex::new(Vec::new()),
            offline: AtomicBool::new(false),
            throttle_latency_ms: AtomicU64::new(0),
            auth_origin: Mutex::new(String::new()),
        });
        let rx = bidi.subscribe();
        let watcher = spawn_bidi_watcher(bidi.clone(), Arc::clone(&shared), rx);
        let placeholder_snap = PageSnapshot {
            engine: EngineKind::Firefox,
            url: "about:blank".into(),
            title: String::new(),
            generation: 1,
            viewport,
            frames: Vec::new(),
            nodes: Vec::new(),
            dirty_ids: Vec::new(),
            removed_refs: Vec::new(),
            active_dialog: None,
        };
        let placeholder_graph =
            SemanticGraph::from_snapshot(&placeholder_snap, SemanticOptions::default());
        let mut tab = Self {
            id,
            bidi,
            user_context,
            context_id,
            owns_context: false,
            init_script_ids: Vec::new(),
            emulate_state: EmulateConfig {
                viewport: Some(viewport),
                ..Default::default()
            },
            attached,
            viewport,
            generation: 1,
            last_snapshot: placeholder_snap,
            child_frames: Vec::new(),
            graph: placeholder_graph,
            shared,
            watcher,
        };
        if let Err(err) = tab.subscribe_and_intercept().await {
            tab.close().await;
            return Err(err);
        }
        let _ = install_preload_script(&tab.bidi, &tab.context_id).await;
        let _ = ensure_preload_in_context(&tab.bidi, &tab.context_id).await;
        let _ = tab.settle(Duration::from_millis(1500)).await;
        let _ = tab.refresh_snapshot(SemanticOptions::default()).await;
        Ok(tab)
    }

    fn resolve_frame_context(&self, frame_id: u64) -> (String, f32, f32) {
        if frame_id == 0 {
            return (self.context_id.clone(), 0.0, 0.0);
        }
        let offset = self
            .last_snapshot
            .frames
            .iter()
            .find(|f| f.frame_id == frame_id)
            .map(|f| (f.offset_x, f.offset_y))
            .unwrap_or((0.0, 0.0));
        if let Some(c) = self.child_frames.iter().find(|c| c.frame_idx == frame_id) {
            return (c.context_id.clone(), offset.0, offset.1);
        }
        (self.context_id.clone(), 0.0, 0.0)
    }

    pub async fn eval(&mut self, expression: &str) -> Result<String, BidiError> {
        self.eval_in_context(&self.context_id.clone(), expression).await
    }

    async fn eval_in_context(&self, context: &str, expression: &str) -> Result<String, BidiError> {
        let res = self
            .bidi
            .send(
                "script.evaluate",
                json!({
                    "expression": expression,
                    "target": { "context": context },
                    "awaitPromise": true,
                    "resultOwnership": "none"
                }),
            )
            .await?;
        if res["type"].as_str() == Some("exception") {
            let msg = res["exceptionDetails"]["text"]
                .as_str()
                .unwrap_or("JS evaluation exception");
            return Err(BidiError::Protocol {
                error: "javascript_error".into(),
                message: msg.to_string(),
            });
        }
        let val = &res["result"];
        Ok(match val["type"].as_str() {
            Some("string") => val["value"].as_str().unwrap_or("").to_string(),
            Some("undefined") => "undefined".to_string(),
            Some("null") => "null".to_string(),
            Some("number" | "boolean") => val["value"].to_string(),
            _ => val["value"].to_string(),
        })
    }

    pub async fn set_content(
        &mut self,
        html: &str,
        sem_opts: SemanticOptions,
    ) -> Result<(), BidiError> {
        let enc = serde_json::to_string(html).unwrap_or_else(|_| "\"\"".into());
        let _ = self
            .eval_in_context(
                &self.context_id,
                &format!("document.open(); document.write({enc}); document.close(); true"),
            )
            .await?;
        let _ = ensure_preload_in_context(&self.bidi, &self.context_id).await;
        self.generation += 1;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn capture_checkpoint(&self, name: String) -> Result<FirefoxCheckpoint, BidiError> {
        let storage = self.export_storage_state().await?;
        Ok(FirefoxCheckpoint {
            name,
            url: self.last_snapshot.url.clone(),
            viewport: self.viewport,
            storage,
        })
    }

    pub async fn fork_from_checkpoint(
        bidi: BidiConnection,
        new_tab_id: u64,
        cp: &FirefoxCheckpoint,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
    ) -> Result<Self, BidiError> {
        Self::fork_from_checkpoint_with_options(
            bidi,
            new_tab_id,
            cp,
            http_policy,
            mocks,
            false,
            &[],
            &[],
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn fork_from_checkpoint_with_options(
        bidi: BidiConnection,
        new_tab_id: u64,
        cp: &FirefoxCheckpoint,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        use_default_context: bool,
        init_scripts: &[String],
        extra_headers: &[(String, String)],
    ) -> Result<Self, BidiError> {
        Self::open_with_options(
            bidi,
            new_tab_id,
            &cp.url,
            cp.viewport,
            false,
            http_policy,
            mocks,
            Some(&cp.storage),
            use_default_context,
            init_scripts,
            extra_headers,
        )
        .await
    }

    pub async fn close(self) {
        self.watcher.abort();
        let _ = self
            .bidi
            .send_with_timeout(
                "browsingContext.close",
                json!({ "context": self.context_id }),
                Duration::from_secs(2),
            )
            .await;
        if self.owns_context && !self.user_context.is_empty() && self.user_context != "default" {
            let _ = self
                .bidi
                .send_with_timeout(
                    "browser.removeUserContext",
                    json!({ "userContext": self.user_context }),
                    Duration::from_secs(2),
                )
                .await;
        }
    }
}

impl Drop for FirefoxTab {
    fn drop(&mut self) {
        self.watcher.abort();
    }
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
