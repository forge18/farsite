//! Full Chromium Playwright parity over native Rust CDP (`ChromeTab`):
//! isolated `BrowserContext`s, OOPIF + closed Shadow DOM `PageSnapshot` IR,
//! trusted `Input` events, `Fetch` network interception + *ceLLMate* `HttpPolicy`,
//! native dialog handling, `Emulation`, `Page.printToPDF`, `storageState`,
//! event-driven settling, and checkpoint/fork context branching.

mod events;
mod input;
mod network;

use self::events::spawn_event_watcher;
use crate::snapshot::{
    ChildFrameSession, PRELOAD_SCRIPT, collect_page_snapshot, ensure_preload_installed,
};
use crate::transport::{CdpConnection, CdpError};
use farsite_net::{MockRule, RouteInterceptor};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, EngineKind, HttpPolicy,
    PageSnapshot, SnapshotRef,
};
pub use farsite_runtime::KeyDispatchMode;
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpNetworkEntry {
    pub id: u64,
    pub request_id: String,
    pub method: String,
    pub url: String,
    pub status: u16,
    pub http_version: String,
    pub mime_type: Option<String>,
    #[serde(serialize_with = "network::serialize_redacted_headers")]
    pub request_headers: Vec<(String, String)>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_body: Option<String>,
    #[serde(serialize_with = "network::serialize_redacted_headers")]
    pub response_headers: Vec<(String, String)>,
    pub failed: bool,
    pub mocked: bool,
}

pub use network::redact_headers;

pub type ChromeStorageState = farsite_runtime::BrowserStorageState;
pub type ChromeCheckpoint = farsite_runtime::BrowserCheckpoint;

struct SharedTabState {
    target_id: String,
    main_session_id: String,
    child_frames: Mutex<Vec<ChildFrameSession>>,
    next_frame_idx: AtomicU64,
    in_flight: SyncMutex<HashSet<(String, String)>>,
    next_net_id: AtomicU64,
    network_history: Mutex<Vec<CdpNetworkEntry>>,
    http_policy: Mutex<HttpPolicy>,
    interceptor: Mutex<RouteInterceptor>,
    dialog_policy: Mutex<(DialogAction, Option<String>)>,
    last_dialog: Mutex<Option<String>>,
    fetch_enabled: Mutex<bool>,
    fetch_response_enabled: Mutex<bool>,
    pending_popups: Mutex<Vec<String>>,
    authenticator_id: Mutex<Option<String>>,
    auth_origin: Mutex<String>,
    scoped_auth_header: Mutex<Option<String>>,
}

/// Live Chromium tab isolated inside its own CDP `BrowserContext`.
pub struct ChromeTab {
    pub id: u64,
    cdp: CdpConnection,
    browser_context_id: String,
    target_id: String,
    session_id: String,
    pub attached: bool,
    owned_target: bool,
    owns_context: bool,
    init_script_ids: Mutex<Vec<String>>,
    emulate_state: EmulateConfig,
    viewport: (u32, u32),
    generation: u64,
    last_snapshot: PageSnapshot,
    graph: SemanticGraph,
    shared: Arc<SharedTabState>,
    watcher: JoinHandle<()>,
}

impl ChromeTab {
    #[allow(clippy::too_many_arguments)]
    pub async fn open(
        cdp: CdpConnection,
        id: u64,
        url: &str,
        viewport: (u32, u32),
        headed: bool,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        initial_storage: Option<&ChromeStorageState>,
    ) -> Result<Self, CdpError> {
        Self::open_with_options(
            cdp,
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
        cdp: CdpConnection,
        id: u64,
        url: &str,
        viewport: (u32, u32),
        headed: bool,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        initial_storage: Option<&ChromeStorageState>,
        use_default_context: bool,
        init_scripts: &[String],
        extra_headers: &[(String, String)],
    ) -> Result<Self, CdpError> {
        if let Err(reason) = http_policy.check("GET", url) {
            return Err(CdpError::Protocol {
                code: -32001,
                message: reason,
            });
        }
        let browser_context_id = if use_default_context {
            String::new()
        } else {
            let ctx = cdp
                .send(None, "Target.createBrowserContext", json!({}))
                .await?;
            ctx["browserContextId"]
                .as_str()
                .ok_or_else(|| CdpError::Protocol {
                    code: -1,
                    message: "missing browserContextId".into(),
                })?
                .to_string()
        };

        let mut create_params = json!({
            "url": "about:blank",
        });
        if !browser_context_id.is_empty() {
            create_params["browserContextId"] = Value::String(browser_context_id.clone());
            create_params["width"] = json!(viewport.0);
            create_params["height"] = json!(viewport.1);
        }
        let target = cdp
            .send(None, "Target.createTarget", create_params)
            .await?;
        let target_id = target["targetId"]
            .as_str()
            .ok_or_else(|| CdpError::Protocol {
                code: -1,
                message: "missing targetId".into(),
            })?
            .to_string();

        let attached_res = cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        let session_id = attached_res["sessionId"]
            .as_str()
            .ok_or_else(|| CdpError::Protocol {
                code: -1,
                message: "missing sessionId".into(),
            })?
            .to_string();

        let has_auth_header = extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let needs_fetch = !http_policy.is_empty() || !mocks.is_empty() || has_auth_header;
        let shared = Arc::new(SharedTabState {
            target_id: target_id.clone(),
            main_session_id: session_id.clone(),
            child_frames: Mutex::new(Vec::new()),
            next_frame_idx: AtomicU64::new(1),
            in_flight: SyncMutex::new(HashSet::new()),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            fetch_enabled: Mutex::new(false),
            fetch_response_enabled: Mutex::new(false),
            pending_popups: Mutex::new(Vec::new()),
            authenticator_id: Mutex::new(None),
            auth_origin: Mutex::new(farsite_runtime::url_origin(url)),
            scoped_auth_header: Mutex::new(None),
        });

        let rx = cdp.subscribe();
        let watcher = spawn_event_watcher(cdp.clone(), Arc::clone(&shared), rx);

        let placeholder_snap = PageSnapshot {
            url: url.to_string(),
            title: String::new(),
            generation: 1,
            engine: EngineKind::Chrome,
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
            cdp,
            owns_context: !browser_context_id.is_empty(),
            owned_target: true,
            browser_context_id,
            target_id,
            session_id,
            attached: headed,
            init_script_ids: Mutex::new(Vec::new()),
            emulate_state: EmulateConfig::default(),
            viewport,
            generation: 1,
            last_snapshot: placeholder_snap,
            graph: placeholder_graph,
            shared,
            watcher,
        };

        let initialized = async {
            // Enable target discovery so popups opened via window.open / target="_blank" are captured.
            let _ = tab
                .cdp
                .send(
                    None,
                    "Target.setDiscoverTargets",
                    json!({ "discover": true }),
                )
                .await;

            // Enable Page, Network, and auto-attach to OOPIFs WITHOUT calling Runtime.enable!
            tab.cdp
                .send(Some(&tab.session_id), "Page.enable", json!({}))
                .await?;
            tab.cdp
                .send(Some(&tab.session_id), "Network.enable", json!({}))
                .await?;
            if needs_fetch {
                let has_response_mocks = tab.shared.interceptor.lock().await.has_response_rules();
                tab.ensure_fetch_enabled(has_response_mocks).await?;
            }
            tab.cdp
                .send(
                    Some(&tab.session_id),
                    "Target.setAutoAttach",
                    json!({
                        "autoAttach": true,
                        "waitForDebuggerOnStart": false,
                        "flatten": true
                    }),
                )
                .await?;
            tab.cdp
                .send(
                    Some(&tab.session_id),
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": viewport.0,
                        "height": viewport.1,
                        "deviceScaleFactor": 1.0,
                        "mobile": false
                    }),
                )
                .await?;
            tab.cdp
                .send(
                    Some(&tab.session_id),
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": PRELOAD_SCRIPT }),
                )
                .await?;

            let storage_script_id = if let Some(st) = initial_storage {
                if !st.cookies.is_empty() {
                    let _ = tab
                        .cdp
                        .send(
                            Some(&tab.session_id),
                            "Network.setCookies",
                            json!({ "cookies": st.cookies }),
                        )
                        .await;
                }
                if let Some(source) = storage_restore_script(st, url) {
                    Some(tab.register_document_script(&source).await?)
                } else {
                    None
                }
            } else {
                None
            };

            for script in init_scripts {
                let _ = tab.add_init_script(script).await;
            }
            if !extra_headers.is_empty() {
                let _ = tab.set_extra_headers(extra_headers).await;
            }

            tab.navigate_with_storage_script(
                url,
                Duration::from_secs(5),
                SemanticOptions::default(),
                storage_script_id.as_deref(),
            )
            .await
        }
        .await;
        if let Err(err) = initialized {
            tab.close().await;
            return Err(err);
        }
        Ok(tab)
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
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
    ) -> Result<(), CdpError> {
        self.navigate_with_storage_script(url, settle_timeout, options, None)
            .await
    }

    async fn navigate_with_storage_script(
        &mut self,
        url: &str,
        settle_timeout: Duration,
        options: SemanticOptions,
        storage_script_id: Option<&str>,
    ) -> Result<(), CdpError> {
        let navigation = async {
            if let Err(reason) = self.shared.http_policy.lock().await.check("GET", url) {
                return Err(CdpError::Protocol {
                    code: -32001,
                    message: reason,
                });
            }
            let nav = self
                .cdp
                .send(
                    Some(&self.session_id),
                    "Page.navigate",
                    json!({ "url": url }),
                )
                .await?;
            if let Some(err_text) = nav.get("errorText").and_then(Value::as_str)
                && !err_text.is_empty()
                && err_text != "net::ERR_HTTP_RESPONSE_CODE_FAILURE"
            {
                return Err(CdpError::Protocol {
                    code: -2,
                    message: format!("navigation failed: {err_text}"),
                });
            }
            Ok(())
        }
        .await;
        // Page.navigate completes at commit; disarm the one-shot restore before settling.
        if let Some(identifier) = storage_script_id {
            self.remove_document_script(identifier).await?;
        }
        navigation?;
        self.wait_for_document_ready(settle_timeout).await;
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    pub async fn back(
        &mut self,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), CdpError> {
        let hist = self
            .cdp
            .send(Some(&self.session_id), "Page.getNavigationHistory", json!({}))
            .await?;
        let idx = hist["currentIndex"].as_i64().unwrap_or(0);
        let entries = hist["entries"].as_array().ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "missing navigation history".into(),
        })?;
        if idx <= 0 {
            return Err(CdpError::Protocol {
                code: -1,
                message: "no previous history entry".into(),
            });
        }
        let prev_id = entries[(idx - 1) as usize]["id"].as_i64().unwrap_or(0);
        self.cdp
            .send(
                Some(&self.session_id),
                "Page.navigateToHistoryEntry",
                json!({ "entryId": prev_id }),
            )
            .await?;
        self.wait_for_document_ready(settle_timeout).await;
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    pub async fn forward(
        &mut self,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), CdpError> {
        let hist = self
            .cdp
            .send(Some(&self.session_id), "Page.getNavigationHistory", json!({}))
            .await?;
        let idx = hist["currentIndex"].as_i64().unwrap_or(0);
        let entries = hist["entries"].as_array().ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "missing navigation history".into(),
        })?;
        if (idx + 1) as usize >= entries.len() {
            return Err(CdpError::Protocol {
                code: -1,
                message: "no forward history entry".into(),
            });
        }
        let next_id = entries[(idx + 1) as usize]["id"].as_i64().unwrap_or(0);
        self.cdp
            .send(
                Some(&self.session_id),
                "Page.navigateToHistoryEntry",
                json!({ "entryId": next_id }),
            )
            .await?;
        self.wait_for_document_ready(settle_timeout).await;
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    pub async fn reload(
        &mut self,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<(), CdpError> {
        self.cdp
            .send(Some(&self.session_id), "Page.reload", json!({}))
            .await?;
        self.wait_for_document_ready(settle_timeout).await;
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options).await?;
        Ok(())
    }

    async fn wait_for_document_ready(&self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if let Ok(res) = self
                .cdp
                .send_with_timeout(
                    Some(&self.session_id),
                    "Runtime.evaluate",
                    json!({ "expression": "document.readyState", "returnByValue": true }),
                    Duration::from_secs(2),
                )
                .await
                && matches!(
                    res["result"]["value"].as_str(),
                    Some("interactive" | "complete")
                )
            {
                return;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }

    /// Event-driven settling: waits until Chrome's in-flight network count reaches zero
    /// AND the preload `MutationObserver` has been quiet for at least 40ms.
    pub async fn settle(&self, timeout: Duration) -> Result<(), ActionDiagnostic> {
        let deadline = Instant::now() + timeout;
        let _ = ensure_preload_installed(&self.cdp, &self.session_id).await;
        loop {
            let in_flight = self.in_flight_count();
            let eval_res = self
                .cdp
                .send_with_timeout(
                    Some(&self.session_id),
                    "Runtime.evaluate",
                    json!({
                        "expression": "JSON.stringify({ready: document.readyState === 'complete', quiet: typeof globalThis.__farsiteLastMutationAgeMs === 'function' ? globalThis.__farsiteLastMutationAgeMs() : 100})",
                        "returnByValue": true
                    }),
                    Duration::from_secs(2),
                )
                .await
                .ok()
                .and_then(|v| v["result"]["value"].as_str().map(ToString::to_string))
                .and_then(|s| serde_json::from_str::<Value>(&s).ok());

            let (doc_ready, quiet_ms) = match eval_res {
                Some(obj) => (
                    obj["ready"].as_bool().unwrap_or(false),
                    obj["quiet"].as_u64().unwrap_or(0),
                ),
                // Evaluation can fail transiently while Chrome swaps execution contexts mid-navigation.
                None => (false, 0),
            };

            if in_flight == 0 && doc_ready && quiet_ms >= 40 {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ActionDiagnostic {
                    code: DiagnosticCode::SettleTimeout,
                    message: format!(
                        "Chrome tab did not settle within {}ms (in_flight={in_flight}, quiet_ms={quiet_ms})",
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
    ) -> Result<&PageSnapshot, CdpError> {
        let children = self.shared.child_frames.lock().await.clone();
        let active_dialog = self.shared.last_dialog.lock().await.clone();
        let snap = collect_page_snapshot(
            &self.cdp,
            &self.session_id,
            &children,
            self.generation,
            active_dialog,
        )
        .await?;
        let main_status = {
            let hist = self.shared.network_history.lock().await;
            hist.iter()
                .rev()
                .find(|e| e.status > 0 && e.url == snap.url)
                .or_else(|| {
                    if snap.url.starts_with("chrome-error://") {
                        hist.iter()
                            .rev()
                            .find(|e| {
                                e.status > 0
                                    && (e.url.starts_with("http://")
                                        || e.url.starts_with("https://"))
                            })
                    } else {
                        None
                    }
                })
                .map(|e| e.status)
        };
        let mut graph = SemanticGraph::from_snapshot(&snap, options);
        if let Some(status) = main_status {
            graph.set_page_health(farsite_semantic::classify_page_health(&snap, Some(status)));
        }
        self.graph = graph;
        self.last_snapshot = snap;
        Ok(&self.last_snapshot)
    }

    /// Event-driven wait until at least `min_frames` (root + attached child/OOPIF frames) are ready.
    pub async fn wait_for_frames(&mut self, min_frames: usize, timeout: Duration) {
        let mut events = self.cdp.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        while self.shared.child_frames.lock().await.len() + 1 < min_frames {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, events.recv()).await {
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    tokio::task::yield_now().await;
                }
                _ => break,
            }
        }
    }

    pub fn browser_context_id(&self) -> &str {
        &self.browser_context_id
    }

    pub fn cdp_connection(&self) -> CdpConnection {
        self.cdp.clone()
    }

    pub async fn eval_in_frame(&mut self, frame_id: u64, expression: &str) -> Result<String, CdpError> {
        let oopif_sid = if frame_id == 0 {
            Some(self.session_id.clone())
        } else {
            let children = self.shared.child_frames.lock().await;
            children
                .iter()
                .find(|c| c.frame_idx == frame_id)
                .map(|c| c.session_id.clone())
        };
        let (target_sid, eval_expr) = if let Some(sid) = oopif_sid {
            (sid, expression.to_string())
        } else {
            let url_hint = self
                .last_snapshot
                .frames
                .iter()
                .find(|f| f.frame_id == frame_id)
                .map(|f| f.url.clone())
                .unwrap_or_default();
            let u_json = serde_json::to_string(&url_hint).unwrap_or_else(|_| "\"\"".into());
            let e_json = serde_json::to_string(expression).unwrap_or_else(|_| "\"\"".into());
            (
                self.session_id.clone(),
                format!("globalThis.__farsiteEvalSameOriginFrame({u_json}, {e_json})"),
            )
        };
        let res = self
            .cdp
            .send(
                Some(&target_sid),
                "Runtime.evaluate",
                json!({
                    "expression": eval_expr,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            return Err(CdpError::Protocol {
                code: -1,
                message: exc["text"].as_str().unwrap_or("JS exception").to_string(),
            });
        }
        let val = &res["result"]["value"];
        Ok(match val {
            Value::String(s) => s.clone(),
            Value::Null => "null".to_string(),
            other => other.to_string(),
        })
    }

    pub async fn find_by_selector(
        &self,
        selector: &str,
        xpath: bool,
        limit: usize,
        frame_id: Option<u64>,
        pierce_shadow: bool,
    ) -> Result<Value, CdpError> {
        let fid = frame_id.unwrap_or(0);
        let oopif_sid = if fid == 0 {
            Some(self.session_id.clone())
        } else {
            let children = self.shared.child_frames.lock().await;
            children
                .iter()
                .find(|c| c.frame_idx == fid)
                .map(|c| c.session_id.clone())
        };
        let sel_json = serde_json::to_string(selector).unwrap_or_else(|_| "\"\"".into());
        let (target_sid, eval_expr) = if let Some(sid) = oopif_sid {
            (
                sid,
                format!(
                    "globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow})"
                ),
            )
        } else {
            let url_hint = self
                .last_snapshot
                .frames
                .iter()
                .find(|f| f.frame_id == fid)
                .map(|f| f.url.clone())
                .unwrap_or_default();
            let u_json = serde_json::to_string(&url_hint).unwrap_or_else(|_| "\"\"".into());
            (
                self.session_id.clone(),
                format!(
                    "globalThis.__farsiteFindSelectorInFrame({u_json}, {sel_json}, {xpath}, {limit}, {pierce_shadow})"
                ),
            )
        };
        let res = self
            .cdp
            .send(
                Some(&target_sid),
                "Runtime.evaluate",
                json!({
                    "expression": eval_expr,
                    "returnByValue": true
                }),
            )
            .await?;
        let raw = res["result"]["value"].as_str().unwrap_or("{\"hits\":[]}");
        let mut parsed: Value = serde_json::from_str(raw).unwrap_or_else(|_| json!({ "hits": [] }));
        if let Some(arr) = parsed.get_mut("hits").and_then(Value::as_array_mut) {
            let gen_id = self.generation;
            let stride_base = fid.saturating_mul(crate::snapshot::FRAME_ID_STRIDE);
            for item in arr {
                let local_id = item["id"].as_u64().unwrap_or(0);
                let global_id = stride_base + local_id;
                item["ref"] = Value::String(SnapshotRef::new(gen_id, global_id).to_string());
                item["frame_id"] = json!(fid);
            }
        }
        Ok(parsed)
    }

    pub async fn drain_popups(&self) -> Vec<String> {
        let mut guard = self.shared.pending_popups.lock().await;
        std::mem::take(&mut *guard)
    }

    /// Attach to a popup in an owned context, or borrow an external target in the default context.
    #[allow(clippy::too_many_arguments)]
    pub async fn attach_existing_target(
        cdp: CdpConnection,
        id: u64,
        browser_context_id: String,
        target_id: String,
        viewport: (u32, u32),
        attached: bool,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
    ) -> Result<Self, CdpError> {
        let attached_res = cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        let session_id = attached_res["sessionId"]
            .as_str()
            .ok_or_else(|| CdpError::Protocol {
                code: -1,
                message: "missing sessionId for popup".into(),
            })?
            .to_string();
        let needs_fetch = !http_policy.is_empty() || !mocks.is_empty();
        let shared = Arc::new(SharedTabState {
            target_id: target_id.clone(),
            main_session_id: session_id.clone(),
            child_frames: Mutex::new(Vec::new()),
            next_frame_idx: AtomicU64::new(1),
            in_flight: SyncMutex::new(HashSet::new()),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            fetch_enabled: Mutex::new(false),
            fetch_response_enabled: Mutex::new(false),
            pending_popups: Mutex::new(Vec::new()),
            authenticator_id: Mutex::new(None),
            auth_origin: Mutex::new(String::new()),
            scoped_auth_header: Mutex::new(None),
        });
        let rx = cdp.subscribe();
        let watcher = spawn_event_watcher(cdp.clone(), Arc::clone(&shared), rx);
        let placeholder_snap = PageSnapshot {
            engine: EngineKind::Chrome,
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
            cdp,
            owned_target: !browser_context_id.is_empty(),
            owns_context: false,
            browser_context_id,
            target_id,
            session_id,
            attached,
            init_script_ids: Mutex::new(Vec::new()),
            emulate_state: EmulateConfig::default(),
            viewport,
            generation: 1,
            last_snapshot: placeholder_snap,
            graph: placeholder_graph,
            shared,
            watcher,
        };
        let initialized = async {
            tab.cdp
                .send(Some(&tab.session_id), "Page.enable", json!({}))
                .await?;
            tab.cdp
                .send(Some(&tab.session_id), "Network.enable", json!({}))
                .await?;
            if needs_fetch {
                let has_response_mocks = tab.shared.interceptor.lock().await.has_response_rules();
                tab.ensure_fetch_enabled(has_response_mocks).await?;
            }
            tab.cdp
                .send(
                    Some(&tab.session_id),
                    "Target.setAutoAttach",
                    json!({ "autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true }),
                )
                .await?;
            let _ = tab
                .cdp
                .send(
                    Some(&tab.session_id),
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": PRELOAD_SCRIPT }),
                )
                .await;
            let _ = ensure_preload_installed(&tab.cdp, &tab.session_id).await;
            Ok(())
        }
        .await;
        if let Err(err) = initialized {
            tab.close().await;
            return Err(err);
        }
        let _ = tab.settle(Duration::from_millis(1500)).await;
        let _ = tab.refresh_snapshot(SemanticOptions::default()).await;
        Ok(tab)
    }

    async fn resolve_frame_session(&self, frame_id: u64) -> (String, f32, f32) {
        if frame_id == 0 {
            return (self.session_id.clone(), 0.0, 0.0);
        }
        let offset = self
            .last_snapshot
            .frames
            .iter()
            .find(|f| f.frame_id == frame_id)
            .map(|f| (f.offset_x, f.offset_y))
            .unwrap_or((0.0, 0.0));
        let children = self.shared.child_frames.lock().await;
        if let Some(c) = children.iter().find(|c| c.frame_idx == frame_id) {
            return (c.session_id.clone(), offset.0, offset.1);
        }
        (self.session_id.clone(), 0.0, 0.0)
    }

    pub async fn eval(&mut self, expression: &str) -> Result<String, CdpError> {
        let res = self
            .cdp
            .send(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": true
                }),
            )
            .await?;
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc["exception"]["description"]
                .as_str()
                .or_else(|| exc["text"].as_str())
                .unwrap_or("JS evaluation error");
            return Err(CdpError::Protocol {
                code: -3,
                message: msg.to_string(),
            });
        }
        let val = &res["result"]["value"];
        Ok(match val {
            Value::Null => "undefined".to_string(),
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    }

    pub async fn set_content(
        &mut self,
        html: &str,
        sem_opts: SemanticOptions,
    ) -> Result<(), CdpError> {
        let enc = serde_json::to_string(html).unwrap_or_else(|_| "\"\"".into());
        let _ = self
            .eval(&format!(
                "document.open(); document.write({enc}); document.close(); true"
            ))
            .await?;
        let _ = ensure_preload_installed(&self.cdp, &self.session_id).await;
        self.generation += 1;
        self.refresh_snapshot(sem_opts).await?;
        Ok(())
    }

    pub async fn capture_checkpoint(&self, name: String) -> Result<ChromeCheckpoint, CdpError> {
        let storage = self.export_storage_state().await?;
        Ok(ChromeCheckpoint {
            name,
            url: self.last_snapshot.url.clone(),
            viewport: self.viewport,
            storage,
        })
    }

    pub async fn fork_from_checkpoint(
        cdp: CdpConnection,
        new_tab_id: u64,
        cp: &ChromeCheckpoint,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
    ) -> Result<Self, CdpError> {
        Self::fork_from_checkpoint_with_options(
            cdp,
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
        cdp: CdpConnection,
        new_tab_id: u64,
        cp: &ChromeCheckpoint,
        http_policy: HttpPolicy,
        mocks: Vec<MockRule>,
        use_default_context: bool,
        init_scripts: &[String],
        extra_headers: &[(String, String)],
    ) -> Result<Self, CdpError> {
        Self::open_with_options(
            cdp,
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
        let (method, params) = if self.owned_target {
            ("Target.closeTarget", json!({ "targetId": self.target_id }))
        } else {
            (
                "Target.detachFromTarget",
                json!({ "sessionId": self.session_id }),
            )
        };
        let _ = self
            .cdp
            .send_with_timeout(None, method, params, Duration::from_secs(2))
            .await;
        if self.owns_context && !self.browser_context_id.is_empty() {
            let _ = self
                .cdp
                .send_with_timeout(
                    None,
                    "Target.disposeBrowserContext",
                    json!({ "browserContextId": self.browser_context_id }),
                    Duration::from_secs(2),
                )
                .await;
        }
    }
}

impl Drop for ChromeTab {
    fn drop(&mut self) {
        self.watcher.abort();
    }
}

fn storage_restore_script(state: &ChromeStorageState, initial_url: &str) -> Option<String> {
    if state.local_storage.is_empty() && state.session_storage.is_empty() {
        return None;
    }
    // Legacy state files omit the origin; bind them to the explicitly requested URL.
    let raw_origin = if state.origin.is_empty() {
        initial_url
    } else {
        &state.origin
    };
    let origin = url::Url::parse(raw_origin).ok()?.origin();
    if !matches!(origin, url::Origin::Tuple(..)) {
        return None;
    }
    let expected_origin = json!(origin.ascii_serialization());
    let ls = json!(state.local_storage);
    let ss = json!(state.session_storage);
    Some(format!(
        "(function(){{\
           if (window === window.top && location.origin === {expected_origin} && !globalThis.__farsiteStorageRestored) {{\
             globalThis.__farsiteStorageRestored = true;\
             try {{ const ls = {ls}; for (const [k,v] of Object.entries(ls)) localStorage.setItem(k,v); }} catch(_){{}}\
             try {{ const ss = {ss}; for (const [k,v] of Object.entries(ss)) sessionStorage.setItem(k,v); }} catch(_){{}}\
           }}\
         }})();"
    ))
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
