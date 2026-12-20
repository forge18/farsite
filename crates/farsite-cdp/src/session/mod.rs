//! Full Chromium Playwright parity over native Rust CDP (`ChromeTab`):
//! isolated `BrowserContext`s, OOPIF + closed Shadow DOM `PageSnapshot` IR,
//! trusted `Input` events, `Fetch` network interception + *ceLLMate* `HttpPolicy`,
//! native dialog handling, `Emulation`, `Page.printToPDF`, `storageState`,
//! event-driven settling, and checkpoint/fork context branching.

mod events;
mod input;
mod network;
mod storage;

use self::events::spawn_event_watcher;
use crate::snapshot::{
    ChildFrameSession, FrameRoute, PRELOAD_SCRIPT, collect_page_snapshot_with_routes,
    detached_frame, ensure_preload_installed,
};
use crate::transport::{CdpConnection, CdpError, DownloadDirectory};
use farsite_net::{MockRule, RouteInterceptor};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, EngineKind, HttpPolicy,
    PageSnapshot,
};
pub use farsite_runtime::KeyDispatchMode;
use farsite_runtime::state::OriginStorageState;
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use tokio::task::JoinHandle;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpNetworkEntry {
    pub id: u64,
    pub request_id: String,
    #[serde(skip)]
    pub(crate) session_id: String,
    #[serde(skip)]
    pub(crate) completed: bool,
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
    #[serde(default)]
    pub transport_failed: bool,
    #[serde(default)]
    pub redirected: bool,
    pub mocked: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpDownload {
    pub guid: String,
    pub url: String,
    pub suggested_filename: String,
    pub path: PathBuf,
    pub total_bytes: u64,
    pub received_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CdpWorker {
    pub worker_id: String,
    pub session_id: String,
    pub url: String,
    pub kind: String,
}

pub use network::redact_headers;

pub type ChromeStorageState = farsite_runtime::BrowserStorageState;
pub type ChromeCheckpoint = farsite_runtime::BrowserCheckpoint;

#[derive(Default)]
struct AuthAttempt {
    network_id: Option<String>,
    provided: bool,
}

struct SharedTabState {
    target_id: String,
    main_session_id: String,
    worker_context_id: String,
    worker_origin: Mutex<String>,
    default_context: bool,
    child_frames: Mutex<Vec<ChildFrameSession>>,
    frame_ids: Mutex<HashSet<String>>,
    download_dir: Mutex<Option<PathBuf>>,
    context_download_dir: Mutex<Option<PathBuf>>,
    downloads: Mutex<Vec<CdpDownload>>,
    pending_downloads: Mutex<BTreeMap<String, CdpDownload>>,
    download_guids: Mutex<HashSet<String>>,
    workers: Mutex<Vec<CdpWorker>>,
    worker_console: Mutex<Vec<Value>>,
    worker_errors: Mutex<Vec<Value>>,
    storage_scripts: Mutex<BTreeMap<String, storage::StorageRestore>>,
    next_frame_idx: AtomicU64,
    in_flight: SyncMutex<HashSet<(String, String)>>,
    next_net_id: AtomicU64,
    network_history: Mutex<Vec<CdpNetworkEntry>>,
    websocket_events: Mutex<Vec<Value>>,
    history_evicted: AtomicU64,
    events_lost: AtomicU64,
    network_errors: Mutex<Vec<Value>>,
    auth_attempts: Mutex<BTreeMap<(String, String), AuthAttempt>>,
    http_policy: Mutex<HttpPolicy>,
    interceptor: Mutex<RouteInterceptor>,
    dialog_policy: Mutex<(DialogAction, Option<String>)>,
    last_dialog: Mutex<Option<String>>,
    file_chooser_paths: Mutex<Option<Vec<String>>>,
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
    storage_origins: Mutex<BTreeMap<String, OriginStorageState>>,
    download_dir: Option<Arc<DownloadDirectory>>,
    context_download_dir: Option<Arc<DownloadDirectory>>,
    emulate_state: EmulateConfig,
    viewport: (u32, u32),
    generation: u64,
    last_mouse_x: f64,
    last_mouse_y: f64,
    mouse_buttons: u8,
    semantic_options: SemanticOptions,
    last_snapshot: PageSnapshot,
    frame_routes: Vec<FrameRoute>,
    next_snapshot_frame_idx: u64,
    cached_snapshot_key: Option<String>,
    cached_snapshot_generation: u64,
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

        let worker_context_id = if browser_context_id.is_empty() {
            cdp.send(None, "Target.getTargetInfo", json!({"targetId": target_id}))
                .await
                .ok()
                .and_then(|r| {
                    r["targetInfo"]["browserContextId"]
                        .as_str()
                        .map(str::to_owned)
                })
                .unwrap_or_default()
        } else {
            browser_context_id.clone()
        };
        let has_auth_header = extra_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let needs_fetch = !http_policy.is_empty()
            || !mocks.is_empty()
            || has_auth_header
            || cdp.proxy_credentials.is_some();
        let shared = Arc::new(SharedTabState {
            target_id: target_id.clone(),
            main_session_id: session_id.clone(),
            worker_context_id,
            worker_origin: Mutex::new(farsite_runtime::url_origin(url)),
            default_context: browser_context_id.is_empty(),
            child_frames: Mutex::new(Vec::new()),
            frame_ids: Mutex::new(HashSet::from([target_id.clone()])),
            download_dir: Mutex::new(None),
            context_download_dir: Mutex::new(None),
            downloads: Mutex::new(Vec::new()),
            pending_downloads: Mutex::new(BTreeMap::new()),
            download_guids: Mutex::new(HashSet::new()),
            workers: Mutex::new(Vec::new()),
            worker_console: Mutex::new(Vec::new()),
            worker_errors: Mutex::new(Vec::new()),
            storage_scripts: Mutex::new(BTreeMap::new()),
            next_frame_idx: AtomicU64::new(1),
            in_flight: SyncMutex::new(HashSet::new()),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            websocket_events: Mutex::new(Vec::new()),
            history_evicted: AtomicU64::new(0),
            events_lost: AtomicU64::new(0),
            network_errors: Mutex::new(Vec::new()),
            auth_attempts: Mutex::new(BTreeMap::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            file_chooser_paths: Mutex::new(None),
            fetch_enabled: Mutex::new(false),
            fetch_response_enabled: Mutex::new(false),
            pending_popups: Mutex::new(Vec::new()),
            authenticator_id: Mutex::new(None),
            auth_origin: Mutex::new(crate::transport::http_origin(url)),
            scoped_auth_header: Mutex::new(None),
        });

        let rx = cdp.subscribe();
        let watcher = spawn_event_watcher(cdp.clone(), Arc::clone(&shared), rx);

        let placeholder_snap = PageSnapshot {
            url: url.to_string(),
            title: String::new(),
            generation: 1,
            tab_id: id,
            doc_epoch: 0,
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
            storage_origins: Mutex::new(BTreeMap::new()),
            download_dir: None,
            context_download_dir: None,
            emulate_state: EmulateConfig::default(),
            viewport,
            generation: 1,
            last_mouse_x: 0.0,
            last_mouse_y: 0.0,
            mouse_buttons: 0,
            semantic_options: SemanticOptions::default(),
            last_snapshot: placeholder_snap,
            frame_routes: Vec::new(),
            next_snapshot_frame_idx: 1,
            cached_snapshot_key: None,
            cached_snapshot_generation: 0,
            graph: placeholder_graph,
            shared,
            watcher,
        };

        let initialized = async {
            let cdp = tab.cdp.clone();
            let sid = tab.session_id.clone();
            let (downloads, _discover, page_en, net_en, auto_attach, metrics, preload) = tokio::join!(
                tab.enable_downloads(),
                cdp.send(None, "Target.setDiscoverTargets", json!({ "discover": true })),
                cdp.send(Some(&sid), "Page.enable", json!({})),
                cdp.send(Some(&sid), "Network.enable", json!({})),
                cdp.send(
                    Some(&sid),
                    "Target.setAutoAttach",
                    json!({
                        "autoAttach": true,
                        "waitForDebuggerOnStart": true,
                        "flatten": true
                    }),
                ),
                cdp.send(
                    Some(&sid),
                    "Emulation.setDeviceMetricsOverride",
                    json!({
                        "width": viewport.0,
                        "height": viewport.1,
                        "deviceScaleFactor": 1.0,
                        "mobile": false
                    }),
                ),
                cdp.send(
                    Some(&sid),
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": PRELOAD_SCRIPT }),
                ),
            );
            downloads?;
            page_en?;
            net_en?;
            auto_attach?;
            metrics?;
            preload?;
            if needs_fetch {
                let has_response_mocks = tab.shared.interceptor.lock().await.has_response_rules();
                tab.ensure_fetch_enabled(has_response_mocks).await?;
            }

            if let Some(state) = initial_storage {
                tab.restore_storage_for_url(state, url).await?;
            }

            for script in init_scripts {
                let _ = tab.add_init_script(script).await;
            }
            if !extra_headers.is_empty() {
                tab.set_extra_headers(extra_headers).await?;
            }

            tab.navigate(url, Duration::from_secs(5), SemanticOptions::default())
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

    pub async fn extension_targets(&self) -> Result<Vec<Value>, CdpError> {
        let response = self.cdp.send(None, "Target.getTargets", json!({})).await?;
        Ok(response["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|target| {
                let url = target["url"].as_str().unwrap_or_default();
                let target_type = target["type"].as_str().unwrap_or_default();
                if !url.starts_with("chrome-extension://")
                    && !matches!(target_type, "service_worker" | "background_page")
                {
                    return None;
                }
                let target_id = target["targetId"].as_str()?;
                let extension_id = url
                    .strip_prefix("chrome-extension://")
                    .and_then(|url| url.split('/').next())
                    .filter(|id| !id.is_empty());
                Some(json!({
                    "target_id": target_id,
                    "type": target_type,
                    "url": url,
                    "title": target["title"].as_str().unwrap_or_default(),
                    "extension_id": extension_id,
                }))
            })
            .collect())
    }

    pub async fn eval_in_target(&self, target_id: &str, expr: &str) -> Result<String, CdpError> {
        let attached = self
            .cdp
            .send(
                None,
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
            )
            .await?;
        let session_id = attached["sessionId"]
            .as_str()
            .ok_or_else(|| CdpError::Protocol {
                code: -1,
                message: "missing sessionId from Target.attachToTarget".into(),
            })?;
        let result = async {
            let response = self
                .cdp
                .send(
                    Some(session_id),
                    "Runtime.evaluate",
                    json!({
                        "expression": expr,
                        "awaitPromise": true,
                        "returnByValue": true,
                    }),
                )
                .await?;
            if let Some(exception) = response.get("exceptionDetails") {
                return Err(CdpError::Protocol {
                    code: -32000,
                    message: exception["text"]
                        .as_str()
                        .or_else(|| exception["exception"]["description"].as_str())
                        .unwrap_or("extension evaluation failed")
                        .to_owned(),
                });
            }
            let result = &response["result"];
            let value = match result.get("value") {
                Some(value) => value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string()),
                None => result["unserializableValue"]
                    .as_str()
                    .unwrap_or("undefined")
                    .to_owned(),
            };
            Ok(value)
        }
        .await;
        let detached = self
            .cdp
            .send(
                None,
                "Target.detachFromTarget",
                json!({ "sessionId": session_id }),
            )
            .await;
        match result {
            Err(error) => {
                let _ = detached;
                Err(error)
            }
            Ok(value) => {
                detached?;
                Ok(value)
            }
        }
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
        let prev_origin = farsite_runtime::url_origin(&self.last_snapshot.url);
        let next_origin = farsite_runtime::url_origin(url);
        if !prev_origin.is_empty() && prev_origin != next_origin {
            let _ = self.capture_origins().await;
        }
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
        navigation?;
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
        let target_entry = &entries[(idx - 1) as usize];
        let prev_origin = farsite_runtime::url_origin(&self.last_snapshot.url);
        let next_origin = target_entry["url"]
            .as_str()
            .map(farsite_runtime::url_origin)
            .unwrap_or_default();
        if !prev_origin.is_empty() && prev_origin != next_origin {
            let _ = self.capture_origins().await;
        }
        let prev_id = target_entry["id"].as_i64().unwrap_or(0);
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
        let target_entry = &entries[(idx + 1) as usize];
        let prev_origin = farsite_runtime::url_origin(&self.last_snapshot.url);
        let next_origin = target_entry["url"]
            .as_str()
            .map(farsite_runtime::url_origin)
            .unwrap_or_default();
        if !prev_origin.is_empty() && prev_origin != next_origin {
            let _ = self.capture_origins().await;
        }
        let next_id = target_entry["id"].as_i64().unwrap_or(0);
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
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Event-driven settling: waits until Chrome's in-flight network count reaches zero
    /// AND the preload `MutationObserver` has been quiet for at least 25ms.
    pub async fn settle(&self, timeout: Duration) -> Result<(), ActionDiagnostic> {
        const QUIET_MS: u64 = 25;
        let deadline = Instant::now() + timeout;
        let mut preload_checked = false;
        loop {
            let in_flight = self.in_flight_count();
            if in_flight > 0 {
                if Instant::now() >= deadline {
                    return Err(ActionDiagnostic {
                        code: DiagnosticCode::SettleTimeout,
                        message: format!(
                            "Chrome tab did not settle within {}ms (in_flight={in_flight}, quiet_ms=0)",
                            timeout.as_millis()
                        ),
                        target: None,
                        blocking_ref: None,
                        suggested_ref: None,
                    });
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
                continue;
            }
            let remaining_ms = deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .clamp(10, 100) as u64;
            let expression = format!(
                "typeof globalThis.__farsiteWaitQuiet === 'function' ? globalThis.__farsiteWaitQuiet({QUIET_MS}, {remaining_ms}) : JSON.stringify({{ready: document.readyState === 'complete', installed: typeof globalThis.__farsiteLastMutationAgeMs === 'function', quiet: typeof globalThis.__farsiteLastMutationAgeMs === 'function' ? globalThis.__farsiteLastMutationAgeMs() : 100}})"
            );
            let eval_res = self
                .cdp
                .send_with_timeout(
                    Some(&self.session_id),
                    "Runtime.evaluate",
                    json!({
                        "expression": expression,
                        "awaitPromise": true,
                        "returnByValue": true
                    }),
                    Duration::from_secs(2),
                )
                .await
                .ok()
                .and_then(|v| v["result"]["value"].as_str().map(ToString::to_string))
                .and_then(|s| serde_json::from_str::<Value>(&s).ok());

            let (doc_ready, installed, quiet_ms) = match eval_res {
                Some(obj) => (
                    obj["ready"].as_bool().unwrap_or(false),
                    obj["installed"].as_bool().unwrap_or(true),
                    obj["quiet"].as_u64().unwrap_or(0),
                ),
                // Evaluation can fail transiently while Chrome swaps execution contexts mid-navigation.
                None => (false, true, 0),
            };

            if !installed && !preload_checked {
                preload_checked = true;
                let _ = ensure_preload_installed(&self.cdp, &self.session_id).await;
                continue;
            }

            let in_flight_after = self.in_flight_count();
            if in_flight_after == 0 && doc_ready && quiet_ms >= QUIET_MS {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ActionDiagnostic {
                    code: DiagnosticCode::SettleTimeout,
                    message: format!(
                        "Chrome tab did not settle within {}ms (in_flight={in_flight_after}, quiet_ms={quiet_ms})",
                        timeout.as_millis()
                    ),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                });
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Reuse the cached snapshot and [`SemanticGraph`] on read-only inspect calls when the
    /// single-frame document state (`docToken`, `domVersion`, viewport, scroll, dialog, options)
    /// is unchanged since the last collection.
    pub async fn refresh_snapshot_if_changed(
        &mut self,
        options: SemanticOptions,
    ) -> Result<&PageSnapshot, CdpError> {
        if self.semantic_options == options
            && self.cached_snapshot_generation == self.generation
            && self.frame_routes.len() <= 1
            && let Some(expected) = self.cached_snapshot_key.as_deref()
            && self.shared.child_frames.lock().await.is_empty()
            && self.shared.last_dialog.lock().await.as_deref()
                == self.last_snapshot.active_dialog.as_deref()
            && let Ok(res) = self
                .cdp
                .send_with_timeout(
                    Some(&self.session_id),
                    "Runtime.evaluate",
                    json!({
                        "expression": "typeof globalThis.__farsiteSnapshotState === 'function' ? globalThis.__farsiteSnapshotState() : ''",
                        "returnByValue": true
                    }),
                    Duration::from_secs(2),
                )
                .await
            && res["result"]["value"].as_str() == Some(expected)
        {
            return Ok(&self.last_snapshot);
        }
        self.refresh_snapshot(options).await
    }

    pub async fn refresh_snapshot(
        &mut self,
        options: SemanticOptions,
    ) -> Result<&PageSnapshot, CdpError> {
        let children = self.shared.child_frames.lock().await.clone();
        let active_dialog = self.shared.last_dialog.lock().await.clone();
        let (mut snap, routes, snapshot_key) = {
            let mut attempts = 0;
            loop {
                match Box::pin(collect_page_snapshot_with_routes(
                    &self.cdp,
                    &self.session_id,
                    &children,
                    self.generation,
                    active_dialog.clone(),
                    &self.frame_routes,
                    &mut self.next_snapshot_frame_idx,
                ))
                .await
                {
                    Ok(snapshot) => break snapshot,
                    Err(error) if attempts < 2 && transient_snapshot_error(&error) => {
                        attempts += 1;
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                    Err(error) => return Err(error),
                }
            }
        };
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
                                e.status >= 400
                                    && (e.url.starts_with("http://")
                                        || e.url.starts_with("https://"))
                            })
                            .or_else(|| {
                                hist.iter().rev().find(|e| {
                                    e.status > 0
                                        && (e.url.starts_with("http://")
                                            || e.url.starts_with("https://"))
                                })
                            })
                    } else {
                        None
                    }
                })
                .map(|e| e.status)
        };
        snap.tab_id = self.id;
        let changed_document =
            self.frame_routes.first().map(|r| &r.loader_id) != routes.first().map(|r| &r.loader_id);
        snap.doc_epoch = self.last_snapshot.doc_epoch + u64::from(changed_document);
        self.semantic_options = options;
        let mut graph = SemanticGraph::from_snapshot(&snap, options);
        if let Some(status) = main_status {
            graph.set_page_health(farsite_semantic::classify_page_health(&snap, Some(status)));
        }
        self.graph = graph;
        self.last_snapshot = snap;
        {
            let mut frame_ids = self.shared.frame_ids.lock().await;
            frame_ids.extend(
                routes
                    .iter()
                    .map(|r| r.protocol_id.clone())
                    .filter(|id| !id.is_empty()),
            );
        }
        self.cached_snapshot_key = if routes.len() <= 1 && children.is_empty() {
            snapshot_key
        } else {
            None
        };
        self.cached_snapshot_generation = self.generation;
        self.frame_routes = routes;
        self.finish_storage_restore().await?;
        Ok(&self.last_snapshot)
    }

    /// Event-driven wait until at least `min_frames` (root + attached child/OOPIF frames) are ready.
    pub async fn wait_for_frames(&mut self, min_frames: usize, timeout: Duration) {
        let mut events = self.cdp.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if self.refresh_snapshot(self.semantic_options).await.is_ok()
                && self.last_snapshot.frames.len() >= min_frames
            {
                return;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, events.recv()).await {
                Ok(Ok(_)) | Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {
                    tokio::task::yield_now().await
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
        let route = self.resolve_frame_session(frame_id).await?;
        let res = route.evaluate(&self.cdp, expression, true).await?;
        Ok(match &res["result"]["value"] {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        })
    }

    pub async fn find_by_selector(
        &mut self,
        selector: &str,
        xpath: bool,
        limit: usize,
        frame_id: Option<u64>,
        pierce_shadow: bool,
    ) -> Result<Value, CdpError> {
        let fid = frame_id.unwrap_or(0);
        let sel_json = json!(selector);
        let raw = self.eval_in_frame(fid, &format!(
            "globalThis.__farsiteFindSelector({sel_json}, {xpath}, {limit}, {pierce_shadow})"
        )).await?;
        let mut parsed: Value = serde_json::from_str(&raw).map_err(|e| CdpError::Protocol {
            code: -1,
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
                let global = fid * crate::snapshot::FRAME_ID_STRIDE + local;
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
        let target_info = cdp
            .send(None, "Target.getTargetInfo", json!({"targetId": target_id}))
            .await
            .unwrap_or_default();
        let worker_context_id = if browser_context_id.is_empty() {
            target_info["targetInfo"]["browserContextId"]
                .as_str()
                .unwrap_or("")
                .to_owned()
        } else {
            browser_context_id.clone()
        };
        let worker_origin =
            farsite_runtime::url_origin(target_info["targetInfo"]["url"].as_str().unwrap_or(""));
        let needs_fetch =
            !http_policy.is_empty() || !mocks.is_empty() || cdp.proxy_credentials.is_some();
        let shared = Arc::new(SharedTabState {
            target_id: target_id.clone(),
            main_session_id: session_id.clone(),
            worker_context_id,
            worker_origin: Mutex::new(worker_origin),
            default_context: browser_context_id.is_empty(),
            child_frames: Mutex::new(Vec::new()),
            frame_ids: Mutex::new(HashSet::from([target_id.clone()])),
            download_dir: Mutex::new(None),
            context_download_dir: Mutex::new(None),
            downloads: Mutex::new(Vec::new()),
            pending_downloads: Mutex::new(BTreeMap::new()),
            download_guids: Mutex::new(HashSet::new()),
            workers: Mutex::new(Vec::new()),
            worker_console: Mutex::new(Vec::new()),
            worker_errors: Mutex::new(Vec::new()),
            storage_scripts: Mutex::new(BTreeMap::new()),
            next_frame_idx: AtomicU64::new(1),
            in_flight: SyncMutex::new(HashSet::new()),
            next_net_id: AtomicU64::new(1),
            network_history: Mutex::new(Vec::new()),
            websocket_events: Mutex::new(Vec::new()),
            history_evicted: AtomicU64::new(0),
            events_lost: AtomicU64::new(0),
            network_errors: Mutex::new(Vec::new()),
            auth_attempts: Mutex::new(BTreeMap::new()),
            http_policy: Mutex::new(http_policy),
            interceptor: Mutex::new(RouteInterceptor::from_rules(mocks)),
            dialog_policy: Mutex::new((DialogAction::Dismiss, None)),
            last_dialog: Mutex::new(None),
            file_chooser_paths: Mutex::new(None),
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
            cdp,
            owned_target: !browser_context_id.is_empty(),
            owns_context: false,
            browser_context_id,
            target_id,
            session_id,
            attached,
            init_script_ids: Mutex::new(Vec::new()),
            storage_origins: Mutex::new(BTreeMap::new()),
            download_dir: None,
            context_download_dir: None,
            emulate_state: EmulateConfig::default(),
            viewport,
            generation: 1,
            last_mouse_x: 0.0,
            last_mouse_y: 0.0,
            mouse_buttons: 0,
            semantic_options: SemanticOptions::default(),
            last_snapshot: placeholder_snap,
            frame_routes: Vec::new(),
            next_snapshot_frame_idx: 1,
            cached_snapshot_key: None,
            cached_snapshot_generation: 0,
            graph: placeholder_graph,
            shared,
            watcher,
        };
        let initialized = async {
            tab.enable_downloads().await?;
            let _ = tab
                .cdp
                .send(None, "Target.setDiscoverTargets", json!({"discover": true}))
                .await;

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
                    json!({ "autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true }),
                )
                .await?;
            tab.cdp
                .send(
                    Some(&tab.session_id),
                    "Page.addScriptToEvaluateOnNewDocument",
                    json!({ "source": PRELOAD_SCRIPT }),
                )
                .await?;
            ensure_preload_installed(&tab.cdp, &tab.session_id).await?;
            Ok(())
        }
        .await;
        if let Err(err) = initialized {
            tab.close().await;
            return Err(err);
        }
        if let Err(err) = tab.settle(Duration::from_millis(1500)).await {
            tab.close().await;
            return Err(CdpError::Protocol { code: -1, message: err.message });
        }
        if let Err(err) = tab.refresh_snapshot(SemanticOptions::default()).await {
            tab.close().await;
            return Err(err);
        }
        Ok(tab)
    }

    async fn resolve_frame_session(&self, frame_id: u64) -> Result<FrameRoute, CdpError> {
        if frame_id == 0 {
            return Ok(FrameRoute::main(&self.session_id));
        }
        let route = self
            .frame_routes
            .iter()
            .find(|route| route.frame_idx == frame_id)
            .ok_or_else(|| detached_frame(frame_id))?;
        // Resolving the owner fails immediately for a detached in-process or remote frame.
        route
            .verify_document(&self.cdp)
            .await
            .map_err(|_| detached_frame(frame_id))?;
        route
            .transform(&self.cdp, &self.frame_routes)
            .await
            .map_err(|_| detached_frame(frame_id))?;
        Ok(route.clone())
    }

    pub async fn eval(&mut self, expression: &str) -> Result<String, CdpError> {
        self.eval_on_session(&self.session_id, expression).await
    }

    pub async fn raw_cdp(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.cdp.send(Some(&self.session_id), method, params).await
    }

    pub async fn list_workers(&self) -> Vec<CdpWorker> {
        self.shared.workers.lock().await.clone()
    }

    pub async fn eval_in_worker(
        &self,
        worker_id: &str,
        expression: &str,
    ) -> Result<String, CdpError> {
        let worker = self
            .list_workers()
            .await
            .into_iter()
            .find(|w| w.worker_id == worker_id)
            .ok_or_else(|| CdpError::Protocol {
                code: -1,
                message: format!("unknown worker {worker_id}"),
            })?;
        self.eval_on_session(&worker.session_id, expression).await
    }

    async fn eval_on_session(
        &self,
        session_id: &str,
        expression: &str,
    ) -> Result<String, CdpError> {
        let res = self
            .cdp
            .send(
                Some(session_id),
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

    pub async fn close(mut self) {
        if self
            .cdp
            .send_with_timeout(
                None,
                "Browser.getVersion",
                json!({}),
                Duration::from_secs(1),
            )
            .await
            .is_err()
        {
            self.watcher.abort();
            let _ = (&mut self.watcher).await;
            self.cleanup_download_files().await;
            return;
        }
        let _ = self.configure_file_chooser(None).await;
        self.watcher.abort();
        let _ = (&mut self.watcher).await;
        self.cancel_pending_downloads().await;
        for worker in self
            .list_workers()
            .await
            .into_iter()
            .filter(|w| w.kind == "shared_worker")
        {
            let _ = self
                .cdp
                .send_with_timeout(
                    None,
                    "Target.detachFromTarget",
                    json!({"sessionId": worker.session_id}),
                    Duration::from_secs(2),
                )
                .await;
        }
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
        self.cleanup_download_files().await;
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

fn transient_snapshot_error(error: &CdpError) -> bool {
    match error {
        CdpError::Timeout { method, .. } => method == "Runtime.evaluate",
        CdpError::Protocol { message, .. } => [
            "snapshot eval returned non-string",
            "Execution context was destroyed",
            "Cannot find context with specified id",
            "No frame with given id found",
        ]
        .iter()
        .any(|needle| message.contains(needle)),
        _ => false,
    }
}

impl Drop for ChromeTab {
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
