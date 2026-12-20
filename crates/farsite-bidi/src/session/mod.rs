//! Full Gecko Playwright parity over official W3C WebDriver BiDi (`FirefoxTab`):
//! isolated `UserContext`s, multi-frame `PageSnapshot` IR, trusted `input.performActions`,
//! `network.addIntercept` + *ceLLMate* `HttpPolicy`, native dialogs, emulation, PDF/screenshot,
//! `storageState`, event-driven settling, and `UserContext` checkpoints/forks.

mod downloads;
mod events;
mod input;
mod network;
mod storage;

use self::events::spawn_bidi_watcher;
use crate::snapshot::{
    BidiFrameRef, collect_bidi_snapshot_with_routes, ensure_preload_in_context,
    install_preload_script,
};
use crate::transport::{BidiConnection, BidiError};
use farsite_net::{MockRule, RouteInterceptor};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, EngineKind, HttpPolicy,
    PageSnapshot,
};
use farsite_runtime::FRAME_ID_STRIDE;
use farsite_runtime::state::OriginStorageState;
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body_error: Option<String>,
    #[serde(skip)]
    request_bytes: Option<Vec<u8>>,
    pub response_headers: Vec<(String, String)>,
    pub failed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_base64: Option<String>,
    #[serde(default)]
    pub context: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realm: Option<String>,
}

pub type FirefoxStorageState = farsite_runtime::BrowserStorageState;
pub type FirefoxCheckpoint = farsite_runtime::BrowserCheckpoint;

struct SharedBidiState {
    context_id: String,
    child_contexts: Mutex<HashSet<String>>,
    in_flight: AtomicUsize,
    active_requests: Mutex<HashSet<String>>,
    next_net_id: AtomicU64,
    network_history: Mutex<Vec<BidiNetworkEntry>>,
    history_evicted: AtomicU64,
    events_lost: AtomicU64,
    network_errors: Mutex<Vec<Value>>,
    auth_attempts: Mutex<HashSet<String>>,
    http_policy: Mutex<HttpPolicy>,
    interceptor: Mutex<RouteInterceptor>,
    extra_headers: Mutex<Vec<(String, String)>>,
    dialog_policy: Mutex<(DialogAction, Option<String>)>,
    last_dialog: Mutex<Option<String>>,
    file_chooser_paths: Mutex<Option<Vec<String>>>,
    intercept_id: Mutex<Option<String>>,
    response_intercept_id: Mutex<Option<String>>,
    auth_intercept_id: Mutex<Option<String>>,
    request_collector: Mutex<Option<String>>,
    response_collector: Mutex<Option<String>>,
    console: Mutex<Vec<Value>>,
    js_errors: Mutex<Vec<String>>,
    realms: Mutex<BTreeMap<String, Value>>,
    origins: Mutex<BTreeMap<String, OriginStorageState>>,
    storage_scripts: Mutex<BTreeMap<String, storage::StoragePreload>>,
    downloads: Mutex<downloads::DownloadState>,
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
    granted_permissions: BTreeMap<String, HashSet<String>>,
    pub attached: bool,
    viewport: (u32, u32),
    generation: u64,
    last_mouse_x: f64,
    last_mouse_y: f64,
    semantic_options: SemanticOptions,
    last_snapshot: PageSnapshot,
    child_frames: Vec<BidiFrameRef>,
    next_snapshot_frame_idx: u64,
    document_realm: String,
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
        let mut last_err = None;
        for attempt in 0..2 {
            match Self::open_with_options_once(
                bidi.clone(),
                id,
                url,
                viewport,
                headed,
                http_policy.clone(),
                mocks.clone(),
                initial_storage,
                use_default_context,
                init_scripts,
                extra_headers,
            )
            .await
            {
                Ok(tab) => return Ok(tab),
                Err(err) if err.is_transient_context_error() && attempt == 0 => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.unwrap_or(BidiError::Closed))
    }

    #[allow(clippy::too_many_arguments)]
    async fn open_with_options_once(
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
            active_requests: Mutex::new(HashSet::new()),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            history_evicted: AtomicU64::new(0),
            events_lost: AtomicU64::new(0),
            network_errors: Mutex::new(Vec::new()),
            auth_attempts: Mutex::new(HashSet::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            extra_headers: Mutex::new(extra_headers.to_vec()),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            file_chooser_paths: Mutex::new(None),
            intercept_id: Mutex::new(None),
            response_intercept_id: Mutex::new(None),
            auth_intercept_id: Mutex::new(None),
            request_collector: Mutex::new(None),
            response_collector: Mutex::new(None),
            console: Mutex::new(Vec::new()),
            js_errors: Mutex::new(Vec::new()),
            realms: Mutex::new(BTreeMap::new()),
            origins: Mutex::new(BTreeMap::new()),
            storage_scripts: Mutex::new(BTreeMap::new()),
            downloads: Mutex::new(downloads::DownloadState::new(bidi.download_dir())),
            pending_popups: Mutex::new(Vec::new()),
            offline: AtomicBool::new(false),
            throttle_latency_ms: AtomicU64::new(0),
            auth_origin: Mutex::new(crate::transport::http_origin(url)),
        });

        let rx = bidi.subscribe();
        let watcher = spawn_bidi_watcher(bidi.clone(), Arc::clone(&shared), rx);
        let placeholder_snap = PageSnapshot {
            url: url.to_string(),
            title: String::new(),
            generation: 1,
            tab_id: id,
            doc_epoch: 0,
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
            granted_permissions: BTreeMap::new(),
            emulate_state: EmulateConfig {
                viewport: Some(viewport),
                dpr: Some(1.0),
                ..Default::default()
            },
            attached: headed,
            viewport,
            generation: 1,
            last_mouse_x: 0.0,
            last_mouse_y: 0.0,
            semantic_options: SemanticOptions::default(),
            last_snapshot: placeholder_snap,
            child_frames: Vec::new(),
            next_snapshot_frame_idx: 1,
            document_realm: String::new(),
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
            if let Some(st) = initial_storage {
                for cookie in &st.cookies {
                    tab.set_cookie_raw(cookie).await?;
                }
                tab.install_storage_preload(st).await?;
            }

            tab.navigate_document(url).await?;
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
                    "network.responseStarted",
                    "network.responseCompleted",
                    "network.fetchError",
                    "log.entryAdded",
                    "script.realmCreated",
                    "script.realmDestroyed",
                    "script.message"
                ] }),
            )
            .await?;
        // Download events were introduced after the core BiDi events.
        for event in [
            "browsingContext.downloadWillBegin",
            "browsingContext.downloadEnd",
        ] {
            let _ = self
                .bidi
                .send("session.subscribe", json!({"events": [event]}))
                .await;
        }
        self.install_storage_observer().await;
        self.configure_downloads().await;
        self.install_collectors().await;
        self.ensure_auth_intercept().await?;
        if !self.shared.http_policy.lock().await.is_empty()
            || !self.shared.interceptor.lock().await.is_empty()
            || !self.shared.extra_headers.lock().await.is_empty()
        {
            self.ensure_intercept().await?;
        }
        if self.shared.interceptor.lock().await.has_response_rules() {
            self.ensure_response_intercept().await?;
        }
        Ok(())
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
        self.capture_before_navigation().await;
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
            .send_context_retry(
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
        self.capture_before_navigation().await;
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
        self.capture_before_navigation().await;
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
        self.capture_before_navigation().await;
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
        let mut missing_ctx_streak: usize = 0;
        loop {
            let in_flight = self.shared.in_flight.load(Ordering::SeqCst);
            let eval_res = self
                .bidi
                .send_with_timeout(
                    "script.evaluate",
                    json!({
                        "expression": "JSON.stringify({ready: document.readyState === 'complete', quiet: typeof globalThis.__farsiteLastMutationAgeMs === 'function' ? globalThis.__farsiteLastMutationAgeMs() : 100})",
                        "target": { "context": self.context_id },
                        "awaitPromise": false,
                        "resultOwnership": "none"
                    }),
                    Duration::from_secs(2),
                )
                .await;
            let (doc_ready, quiet_ms) = match eval_res {
                Ok(v) => {
                    missing_ctx_streak = 0;
                    if let Some(raw) = v["result"]["value"].as_str()
                        && let Ok(parsed) = serde_json::from_str::<Value>(raw)
                    {
                        (
                            parsed["ready"].as_bool().unwrap_or(false),
                            parsed["quiet"].as_u64().unwrap_or(0),
                        )
                    } else if let Some(n) = v["result"]["value"].as_u64() {
                        (true, n)
                    } else {
                        (false, 0)
                    }
                }
                Err(ref err) if err.is_transient_context_error() => {
                    missing_ctx_streak += 1;
                    if missing_ctx_streak >= 8 {
                        let still_alive = self
                            .bidi
                            .send_with_timeout(
                                "browsingContext.getTree",
                                json!({ "root": self.context_id, "maxDepth": 0 }),
                                Duration::from_secs(2),
                            )
                            .await
                            .is_ok();
                        if !still_alive {
                            return Err(diag_err(DiagnosticCode::Detached, err.to_string()));
                        }
                        missing_ctx_streak = 0;
                    }
                    (false, 0)
                }
                Err(_) => (false, 0),
            };

            if doc_ready && in_flight == 0 && quiet_ms >= 40 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ActionDiagnostic {
                    code: DiagnosticCode::SettleTimeout,
                    message: format!(
                        "Firefox tab did not settle within {}ms (ready={doc_ready}, in_flight={in_flight}, quiet_ms={quiet_ms})",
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
        let (mut snap, children, realm) = collect_bidi_snapshot_with_routes(
            &self.bidi,
            &self.context_id,
            self.generation,
            active_dialog,
            &self.child_frames,
            &mut self.next_snapshot_frame_idx,
        )
        .await?;
        let main_status = {
            let hist = self.shared.network_history.lock().await;
            hist.iter()
                .rev()
                .find(|e| e.status > 0 && e.url == snap.url)
                .map(|e| e.status)
        };
        snap.tab_id = self.id;
        snap.doc_epoch = self.last_snapshot.doc_epoch + u64::from(realm != self.document_realm);
        self.document_realm = realm;
        self.semantic_options = options;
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
        self.finish_storage_restore().await?;
        Ok(&self.last_snapshot)
    }

    pub async fn eval_in_frame(
        &mut self,
        frame_id: u64,
        expression: &str,
    ) -> Result<String, BidiError> {
        let ctx = self.resolve_frame_context(frame_id).await?;
        self.eval_in_context(&ctx, expression).await
    }

    pub async fn find_by_selector(
        &mut self,
        selector: &str,
        xpath: bool,
        limit: usize,
        frame_id: Option<u64>,
        pierce_shadow: bool,
    ) -> Result<Value, BidiError> {
        let fid = frame_id.unwrap_or(0);
        let sel_json = json!(selector);
        let raw = self.eval_in_frame(fid, &format!(
            "globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow})"
        )).await?;
        let mut parsed: Value = serde_json::from_str(&raw).map_err(|e| BidiError::Protocol {
            error: "invalid_result".into(),
            message: e.to_string(),
        })?;
        let previous_epoch = self.last_snapshot.doc_epoch;
        self.refresh_snapshot(self.semantic_options).await?;
        if let Some(hits) = parsed["hits"].as_array_mut() {
            hits.retain_mut(|item| {
                if previous_epoch != self.last_snapshot.doc_epoch {
                    return false;
                }
                let Some(local) = item["id"].as_u64() else {
                    return false;
                };
                let global = fid * FRAME_ID_STRIDE + local;
                if !self
                    .last_snapshot
                    .nodes
                    .iter()
                    .any(|node| node.id == global)
                {
                    return false;
                }
                item["ref"] = json!(self.last_snapshot.node_ref(global).to_string());
                item["frame_id"] = json!(fid);
                true
            });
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
            active_requests: Mutex::new(HashSet::new()),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            history_evicted: AtomicU64::new(0),
            events_lost: AtomicU64::new(0),
            network_errors: Mutex::new(Vec::new()),
            auth_attempts: Mutex::new(HashSet::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            extra_headers: Mutex::new(Vec::new()),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            file_chooser_paths: Mutex::new(None),
            intercept_id: Mutex::new(None),
            response_intercept_id: Mutex::new(None),
            auth_intercept_id: Mutex::new(None),
            request_collector: Mutex::new(None),
            response_collector: Mutex::new(None),
            console: Mutex::new(Vec::new()),
            js_errors: Mutex::new(Vec::new()),
            realms: Mutex::new(BTreeMap::new()),
            origins: Mutex::new(BTreeMap::new()),
            storage_scripts: Mutex::new(BTreeMap::new()),
            downloads: Mutex::new(downloads::DownloadState::new(bidi.download_dir())),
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
            tab_id: id,
            doc_epoch: 0,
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
            granted_permissions: BTreeMap::new(),
            emulate_state: EmulateConfig {
                viewport: Some(viewport),
                ..Default::default()
            },
            attached,
            viewport,
            generation: 1,
            last_mouse_x: 0.0,
            last_mouse_y: 0.0,
            semantic_options: SemanticOptions::default(),
            last_snapshot: placeholder_snap,
            child_frames: Vec::new(),
            next_snapshot_frame_idx: 1,
            document_realm: String::new(),
            graph: placeholder_graph,
            shared,
            watcher,
        };
        if let Err(err) = tab.subscribe_and_intercept().await {
            tab.close().await;
            return Err(err);
        }
        if let Err(err) = install_preload_script(&tab.bidi, &tab.context_id).await {
            tab.close().await;
            return Err(err);
        }
        if let Err(err) = ensure_preload_in_context(&tab.bidi, &tab.context_id).await {
            tab.close().await;
            return Err(err);
        }
        if let Err(err) = tab.settle(Duration::from_millis(1500)).await {
            tab.close().await;
            return Err(BidiError::Protocol { error: "settle timeout".into(), message: err.message });
        }
        if let Err(err) = tab.refresh_snapshot(SemanticOptions::default()).await {
            tab.close().await;
            return Err(err);
        }
        Ok(tab)
    }

    async fn resolve_frame_context(&self, frame_id: u64) -> Result<String, BidiError> {
        if frame_id == 0 {
            return Ok(self.context_id.clone());
        }
        let child = self
            .child_frames
            .iter()
            .find(|c| c.frame_idx == frame_id)
            .ok_or_else(|| detached_frame(frame_id))?;
        // Check the live context: snapshots can outlive a removed iframe.
        let tree = self
            .bidi
            .send(
                "browsingContext.getTree",
                json!({"root":child.context_id, "maxDepth":0}),
            )
            .await
            .map_err(|_| detached_frame(frame_id))?;
        if !tree["contexts"]
            .as_array()
            .is_some_and(|contexts| contexts.iter().any(|c| c["context"] == child.context_id))
        {
            return Err(detached_frame(frame_id));
        }
        Ok(child.context_id.clone())
    }

    async fn frame_transform(&self, frame_id: u64) -> Result<[f64; 4], BidiError> {
        let mut transform = [0.0, 0.0, 1.0, 1.0];
        let mut id = frame_id;
        while id != 0 {
            let frame = self
                .child_frames
                .iter()
                .find(|frame| frame.frame_idx == id)
                .ok_or_else(|| detached_frame(id))?;
            let parent = if frame.parent_idx == 0 {
                &self.context_id
            } else {
                &self
                    .child_frames
                    .iter()
                    .find(|parent| parent.frame_idx == frame.parent_idx)
                    .ok_or_else(|| detached_frame(id))?
                    .context_id
            };
            let index = self.eval_in_context(&frame.context_id, "(() => { for (let i=0;i<parent.length;i++) if (parent.frames[i]===window) return i; return -1; })()").await?
                .parse::<usize>().map_err(|_| detached_frame(id))?;
            let resolve = if let Some(owner) = frame.owner_node_id {
                format!(
                    "globalThis.__farsiteResolveElement({})",
                    owner % FRAME_ID_STRIDE
                )
            } else {
                format!(
                    "Array.from(document.querySelectorAll('iframe,frame')).find(el => el.contentWindow === window.frames[{index}])"
                )
            };
            let expr = format!(
                r#"(() => {{
                const el = {resolve};
                if (!el || !el.isConnected || el.contentWindow !== window.frames[{index}]) return "null";
                const r = el.getBoundingClientRect(), cs = getComputedStyle(el);
                const n = p => parseFloat(cs[p]) || 0;
                const sx = r.width / (el.clientWidth + n("borderLeftWidth") + n("borderRightWidth") || 1);
                const sy = r.height / (el.clientHeight + n("borderTopWidth") + n("borderBottomWidth") || 1);
                return JSON.stringify([r.left + (n("borderLeftWidth") + n("paddingLeft"))*sx,
                    r.top + (n("borderTopWidth") + n("paddingTop"))*sy, sx, sy]);
            }})()"#
            );
            let raw = self.eval_in_context(parent, &expr).await?;
            let local: [f64; 4] = serde_json::from_str(&raw).map_err(|_| detached_frame(id))?;
            transform = [
                local[0] + local[2] * transform[0],
                local[1] + local[3] * transform[1],
                local[2] * transform[2],
                local[3] * transform[3],
            ];
            id = frame.parent_idx;
        }
        Ok(transform)
    }

    pub async fn eval(&mut self, expression: &str) -> Result<String, BidiError> {
        self.eval_in_context(&self.context_id.clone(), expression)
            .await
    }

    async fn eval_in_context(&self, context: &str, expression: &str) -> Result<String, BidiError> {
        self.eval_in_target(json!({"context": context}), expression)
            .await
    }

    async fn eval_in_target(&self, target: Value, expression: &str) -> Result<String, BidiError> {
        let res = self
            .bidi
            .send_context_retry(
                "script.evaluate",
                json!({
                    "expression": expression,
                    "target": target,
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

    pub async fn raw_bidi(&self, method: &str, params: Value) -> Result<Value, BidiError> {
        self.bidi.send(method, params).await
    }

    pub async fn list_workers(&self) -> Vec<Value> {
        let _ = events::discover_shared_workers(&self.bidi, &self.shared).await;
        self.shared
            .realms
            .lock()
            .await
            .values()
            .filter(|realm| {
                matches!(
                    realm["type"].as_str(),
                    Some("dedicated-worker" | "shared-worker")
                )
            })
            .cloned()
            .collect()
    }

    pub async fn eval_in_worker(
        &self,
        worker_id: &str,
        expression: &str,
    ) -> Result<String, BidiError> {
        if !self
            .list_workers()
            .await
            .iter()
            .any(|realm| realm["realm"] == worker_id)
        {
            return Err(BidiError::Protocol {
                error: "no such realm".into(),
                message: format!("Unknown worker realm {worker_id}"),
            });
        }
        self.eval_in_target(json!({"realm": worker_id}), expression)
            .await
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
        for slot in [
            &self.shared.intercept_id,
            &self.shared.response_intercept_id,
        ] {
            if let Some(id) = slot.lock().await.take() {
                let _ = self
                    .bidi
                    .send_with_timeout(
                        "network.removeIntercept",
                        json!({"intercept": id}),
                        Duration::from_secs(2),
                    )
                    .await;
            }
        }
        for slot in [
            &self.shared.request_collector,
            &self.shared.response_collector,
        ] {
            if let Some(id) = slot.lock().await.take() {
                let _ = self
                    .bidi
                    .send_with_timeout(
                        "network.removeDataCollector",
                        json!({"collector": id}),
                        Duration::from_secs(2),
                    )
                    .await;
            }
        }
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

fn detached_frame(frame_id: u64) -> BidiError {
    BidiError::Protocol {
        error: "no such frame".into(),
        message: format!("Detached frame {frame_id}"),
    }
}
