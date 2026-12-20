//! Multi-session local daemon (`DaemonConfig`, `DaemonState`), TTL/idle resource reaper,
//! inline capture/listen/trace middleware, and top-level engine routing.

use crate::capture::attach_capture_to_response;
use crate::chrome_bridge::{ChromeHost, handle_chrome_request};
use crate::crawl::run_polite_crawl_with_rps;
use crate::external_bridge::apply_session_policy_and_transport;
use crate::firefox_bridge::{FirefoxHost, handle_firefox_request};
use crate::listen::attach_listen_to_response;
use crate::middleware::{
    VaultDispatchAction, capture_active_annotated_frame, collect_active_listen, finalize_vault_fill_response,
    inspect_trace_op, prepare_vault_action, record_trace_step, run_inline_capture_on_tab, collect_listen_on_tab,
    start_active_listen, stop_trace_session,
};
use crate::resources::current_process_rss_bytes;
use crate::session_state::Session;
use crate::trace_bundle::TraceRecorder;
use crate::webkit_bridge::{WebKitHost, handle_webkit_request};
use farsite_proto::{
    ActionDiagnostic, ClientCertificate, DiagnosticCode, EngineKind, FilmstripStart, IpcCommand, IpcRequest,
    IpcResponse, TabOp, TraceOp,
};
use farsite_semantic::SemanticOptions;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex, RwLock};
use std::time::{Duration, Instant};
use tokio::sync::{Mutex, OwnedMutexGuard};

#[derive(Debug, Clone)]
pub struct DaemonConfig {
    pub session_ttl: Duration,
    pub max_sessions: usize,
    pub max_tabs_per_session: usize,
    pub max_session_mem_bytes: usize,
    pub default_viewport: (u32, u32),
    pub settle_timeout: Duration,
    pub reaper_interval: Duration,
    pub daemon_idle_timeout: Option<Duration>,
    /// Optional isolated runtime PID directory (defaults to `farsite_cache_dir()/runtime`).
    pub runtime_dir: Option<PathBuf>,
    /// Optional isolated Chrome disk cache directory (defaults to `farsite_cache_dir()/chrome-disk-cache`).
    pub chrome_disk_cache_dir: Option<PathBuf>,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            session_ttl: Duration::from_secs(600),
            max_sessions: 64,
            max_tabs_per_session: 8,
            max_session_mem_bytes: 256 * 1024 * 1024,
            default_viewport: (1280, 720),
            settle_timeout: Duration::from_millis(2000),
            reaper_interval: Duration::from_secs(30),
            daemon_idle_timeout: Some(Duration::from_secs(900)),
            runtime_dir: None,
            chrome_disk_cache_dir: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct LaunchConfig {
    pub headed: bool,
    pub proxy: Option<String>,
    pub proxy_bypass: Vec<String>,
    pub profile_dir: Option<PathBuf>,
    pub connect: Option<String>,
    pub extensions: Vec<String>,
    pub fake_audio: Option<String>,
    pub fake_video: Option<String>,
    pub ignore_https_errors: bool,
    pub client_certificates: Vec<ClientCertificate>,
}

impl std::hash::Hash for LaunchConfig {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.headed.hash(state);
        self.proxy.hash(state);
        self.proxy_bypass.hash(state);
        self.profile_dir.hash(state);
        self.connect.hash(state);
        self.extensions.hash(state);
        self.fake_audio.hash(state);
        self.fake_video.hash(state);
        self.ignore_https_errors.hash(state);
        for cert in &self.client_certificates {
            cert.origin.hash(state);
            cert.cert_path.hash(state);
            cert.key_path.hash(state);
            cert.pfx_path.hash(state);
            cert.passphrase.hash(state);
        }
        self.client_certificates.len().hash(state);
    }
}

impl LaunchConfig {
    fn from_request(req: &IpcRequest) -> Self {
        let options = &req.options;
        Self {
            headed: matches!(req.command, IpcCommand::Open { headed: true, .. }),
            proxy: options.proxy.clone(),
            proxy_bypass: options.proxy_bypass.clone(),
            profile_dir: options
                .profile_dir
                .as_deref()
                .map(farsite_proto::normalize_os_path),
            connect: options.connect.clone(),
            extensions: options.extensions.clone(),
            fake_audio: options.fake_audio.clone(),
            fake_video: options.fake_video.clone(),
            ignore_https_errors: options.ignore_https_errors,
            client_certificates: options.client_certificates.clone(),
        }
    }
}

type HostRegistry<H> = RwLock<HashMap<LaunchConfig, Arc<Mutex<H>>>>;
type SessionSlot = Arc<Mutex<Session>>;

#[derive(Default)]
struct SessionRegistry {
    sessions: HashMap<String, SessionSlot>,
    summaries: HashMap<String, serde_json::Value>,
}

impl SessionRegistry {
    fn update_summary(&mut self, session: &Session) {
        self.summaries.insert(
            session.id.clone(),
            serde_json::json!({
                "session": session.id,
                "owner": session.owner,
                "chrome_tabs": session.chrome_tabs.len(),
                "firefox_tabs": session.firefox_tabs.len(),
                "webkit_tabs": session.webkit_tabs.len(),
                "active_frame": session.active_frame_for_active_tab(),
            }),
        );
    }
}

pub struct DaemonState {
    config: DaemonConfig,
    sessions: RwLock<SessionRegistry>,
    chrome_hosts: HostRegistry<ChromeHost>,
    firefox_hosts: HostRegistry<FirefoxHost>,
    webkit_host: Arc<Mutex<WebKitHost>>,
    started_at: Instant,
    last_activity: SyncMutex<Instant>,
    vault_lock: SyncMutex<()>,
    draining: AtomicBool,
}

impl DaemonState {
    pub fn new(config: DaemonConfig) -> Self {
        let now = Instant::now();
        Self {
            config,
            sessions: RwLock::new(SessionRegistry::default()),
            chrome_hosts: RwLock::new(HashMap::new()),
            firefox_hosts: RwLock::new(HashMap::new()),
            webkit_host: Arc::new(Mutex::new(WebKitHost::default())),
            started_at: now,
            last_activity: SyncMutex::new(now),
            vault_lock: SyncMutex::new(()),
            draining: AtomicBool::new(false),
        }
    }

    pub fn config(&self) -> &DaemonConfig {
        &self.config
    }

    pub fn session_count(&self) -> usize {
        self.sessions.read().unwrap().sessions.len()
    }

    pub fn has_session(&self, id: &str) -> bool {
        self.sessions.read().unwrap().sessions.contains_key(id)
    }

    fn session_slots(&self) -> Vec<(String, SessionSlot)> {
        self.sessions
            .read()
            .unwrap()
            .sessions
            .iter()
            .map(|(id, slot)| (id.clone(), slot.clone()))
            .collect()
    }

    pub fn child_pids(&self) -> Vec<u32> {
        self.chrome_hosts
            .read()
            .unwrap()
            .values()
            .filter_map(|host| host.try_lock().ok()?.pid())
            .chain(
                self.firefox_hosts
                    .read()
                    .unwrap()
                    .values()
                    .filter_map(|host| host.try_lock().ok()?.pid()),
            )
            .collect()
    }

    pub fn child_temp_dirs(&self) -> Vec<String> {
        self.chrome_hosts
            .read()
            .unwrap()
            .values()
            .filter_map(|host| host.try_lock().ok()?.user_data_dir())
            .chain(
                self.firefox_hosts
                    .read()
                    .unwrap()
                    .values()
                    .filter_map(|host| host.try_lock().ok()?.profile_dir()),
            )
            .collect()
    }

    pub(crate) fn try_child_resources(&self) -> Option<(Vec<u32>, Vec<String>)> {
        let chrome = self.chrome_hosts.read().unwrap();
        let firefox = self.firefox_hosts.read().unwrap();
        let mut pids = Vec::new();
        let mut dirs = Vec::new();
        for host in chrome.values() {
            let host = host.try_lock().ok()?;
            pids.extend(host.pid());
            dirs.extend(host.user_data_dir());
        }
        for host in firefox.values() {
            let host = host.try_lock().ok()?;
            pids.extend(host.pid());
            dirs.extend(host.profile_dir());
        }
        pids.sort_unstable();
        dirs.sort_unstable();
        Some((pids, dirs))
    }

    pub fn is_idle_expired(&self) -> bool {
        self.config.daemon_idle_timeout.is_some_and(|timeout| {
            self.session_count() == 0 && self.last_activity.lock().unwrap().elapsed() >= timeout
        })
    }

    fn get_session(
        &self,
        id: &str,
        create: bool,
        owner: Option<String>,
    ) -> Result<Option<SessionSlot>, ActionDiagnostic> {
        let mut registry = self.sessions.write().unwrap();
        if let Some(slot) = registry.sessions.get(id) {
            return Ok(Some(slot.clone()));
        }
        if !create {
            return Ok(None);
        }
        if self.draining.load(Ordering::Acquire) {
            return Err(diag_err(
                DiagnosticCode::Detached,
                "daemon is draining; refusing new sessions",
            ));
        }
        if registry.sessions.len() >= self.config.max_sessions {
            return Err(diag_err(
                DiagnosticCode::BlockedByGuardrail,
                format!("max_sessions limit ({}) reached", self.config.max_sessions),
            ));
        }
        let mut session = Session::new(id.to_owned()).map_err(|msg| {
            crate::daemon_log::log_event("ERROR", &format!("session create failed: {msg}"));
            diag_err(DiagnosticCode::Detached, msg)
        })?;
        session.owner = owner;
        crate::daemon_log::log_event("INFO", &format!("session created: {}", session.id));
        registry.update_summary(&session);
        let slot = Arc::new(Mutex::new(session));
        registry.sessions.insert(id.to_owned(), slot.clone());
        Ok(Some(slot))
    }

    fn is_current_session(&self, id: &str, slot: &SessionSlot) -> bool {
        self.sessions
            .read()
            .unwrap()
            .sessions
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, slot))
    }

    fn remove_session(&self, id: &str, slot: &SessionSlot) -> bool {
        let mut registry = self.sessions.write().unwrap();
        if registry
            .sessions
            .get(id)
            .is_some_and(|current| Arc::ptr_eq(current, slot))
        {
            registry.sessions.remove(id);
            registry.summaries.remove(id);
            true
        } else {
            false
        }
    }

    /// Reap expired sessions without waiting on a session running a request.
    pub async fn reap_expired_at(&self, now: Instant) -> usize {
        let reaped = self.reap_expired_sessions(now).await;
        self.reap_unused_hosts().await;
        reaped
    }

    async fn reap_expired_sessions(&self, now: Instant) -> usize {
        let mut reaped = 0;
        for (id, slot) in self.session_slots() {
            let Ok(mut session) = slot.try_lock() else {
                continue;
            };
            if now.saturating_duration_since(session.last_active) >= self.config.session_ttl
                && self.remove_session(&id, &slot)
            {
                crate::daemon_log::log_event("INFO", &format!("session reaped: {id}"));
                close_tabs(&mut session).await;
                reaped += 1;
            }
        }
        reaped
    }

    pub async fn reap_expired_and_idle(&self) -> (usize, bool) {
        let reaped = self.reap_expired_sessions(Instant::now()).await;
        for (_, slot) in self.session_slots() {
            if let Ok(mut session) = slot.try_lock() {
                if session.trace_recording.is_some() {
                    crate::trace::TraceEvents::sample(&mut session).await;
                }
                session.prune_dead_tabs().await;
                let mut registry = self.sessions.write().unwrap();
                if registry
                    .sessions
                    .get(&session.id)
                    .is_some_and(|current| Arc::ptr_eq(current, &slot))
                {
                    registry.update_summary(&session);
                }
            }
        }
        (reaped, self.reap_unused_hosts().await)
    }

    async fn reap_unused_hosts(&self) -> bool {
        let mut closed = false;
        for mut host in idle_hosts(&self.chrome_hosts) {
            closed |= host.shutdown().await;
        }
        self.chrome_hosts.write().unwrap().retain(|_, host| {
            Arc::strong_count(host) > 1 || host.try_lock().is_ok_and(|h| h.is_running())
        });
        for mut host in idle_hosts(&self.firefox_hosts) {
            closed |= host.shutdown().await;
        }
        self.firefox_hosts.write().unwrap().retain(|_, host| {
            Arc::strong_count(host) > 1 || host.try_lock().is_ok_and(|h| h.is_running())
        });
        if Arc::strong_count(&self.webkit_host) == 1
            && let Ok(mut host) = self.webkit_host.try_lock()
            && host.is_running()
        {
            host.shutdown();
            closed = true;
        }
        closed
    }

    async fn end_session(&self, id: &str, detach: bool) -> (bool, bool) {
        let Some(slot) = self.get_session(id, false, None).ok().flatten() else {
            return (false, false);
        };
        let mut session = slot.lock().await;
        if !self.remove_session(id, &slot) {
            return (false, false);
        }
        let external = session.chrome_external.is_some()
            || session.firefox_external.is_some()
            || session.webkit_external.is_some()
            || session.chrome_hosts.values().any(|host| {
                host.try_lock()
                    .is_ok_and(|host| host.config.connect.is_some())
            })
            || session.firefox_hosts.values().any(|host| {
                host.try_lock()
                    .is_ok_and(|host| host.config.connect.is_some())
            });
        if detach && external {
            session.chrome_tabs.clear();
            session.firefox_tabs.clear();
            session.webkit_tabs.clear();
            session.chrome_external = None;
            session.firefox_external = None;
            session.webkit_external = None;
        } else {
            close_tabs(&mut session).await;
            if detach {
                session.chrome_external = None;
                session.firefox_external = None;
                session.webkit_external = None;
            }
        }
        self.reap_unused_hosts().await;
        crate::daemon_log::log_event("INFO", &format!("session closed: {id}"));
        (true, external)
    }

    pub async fn close_session(&self, session_id: &str) -> bool {
        self.end_session(session_id, false).await.0
    }

    pub async fn shutdown(&self) {
        crate::daemon_log::log_event("INFO", "daemon shutdown starting");
        for (id, _) in self.session_slots() {
            self.close_session(&id).await;
        }
        self.reap_unused_hosts().await;
    }

    fn session_list(&self) -> Vec<serde_json::Value> {
        self.sessions
            .read()
            .unwrap()
            .summaries
            .values()
            .cloned()
            .collect()
    }

    pub(crate) fn begin_drain(&self) {
        let _registry = self.sessions.write().unwrap();
        if !self.draining.swap(true, Ordering::AcqRel) {
            crate::daemon_log::log_event("INFO", "daemon drain started");
        }
    }

    pub fn status_json(&self) -> serde_json::Value {
        let sessions = self.session_list();
        let count_tabs = |key: &str| sessions.iter().filter_map(|s| s[key].as_u64()).sum::<u64>();
        let chrome_pids: Vec<_> = self
            .chrome_hosts
            .read()
            .unwrap()
            .values()
            .filter_map(|h| h.try_lock().ok()?.pid())
            .collect();
        let firefox_pids: Vec<_> = self
            .firefox_hosts
            .read()
            .unwrap()
            .values()
            .filter_map(|h| h.try_lock().ok()?.pid())
            .collect();
        serde_json::json!({
            "daemon_version": env!("CARGO_PKG_VERSION"),
            "protocol_version": farsite_proto::IPC_PROTOCOL_VERSION,
            "daemon_pid": std::process::id(),
            "uptime_secs": self.started_at.elapsed().as_secs(),
            "rss_bytes": current_process_rss_bytes(),
            "active_sessions": sessions.len(),
            "sessions": sessions.iter().map(|s| &s["session"]).collect::<Vec<_>>(),
            "chrome_tabs": count_tabs("chrome_tabs"),
            "firefox_tabs": count_tabs("firefox_tabs"),
            "webkit_tabs": count_tabs("webkit_tabs"),
            "chrome_pid": chrome_pids.first(),
            "firefox_pid": firefox_pids.first(),
            "chrome_pids": chrome_pids,
            "firefox_pids": firefox_pids,
            "webkit_running": self.webkit_host.try_lock().is_ok_and(|h| h.is_running()),
            "max_sessions": self.config.max_sessions,
            "draining": self.draining.load(Ordering::Acquire),
            "max_tabs_per_session": self.config.max_tabs_per_session,
            "session_ttl_secs": self.config.session_ttl.as_secs(),
            "daemon_idle_timeout_secs": self.config.daemon_idle_timeout.map(|d| d.as_secs()),
        })
    }

    pub async fn handle_request(&mut self, req: IpcRequest) -> IpcResponse {
        self.dispatch_request(req).await
    }

    pub(crate) async fn dispatch_request(&self, req: IpcRequest) -> IpcResponse {
        let timeout_ms = req.options.timeout_ms.filter(|ms| *ms > 0);
        if let Some(ms) = timeout_ms.filter(|_| !matches!(&req.command, IpcCommand::Assert { .. })) {
            return match run_with_request_deadline(ms, self.dispatch_request_inner(req)).await {
                Ok(response) => response,
                Err(()) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::SettleTimeout, format!("request timed out after {ms}ms")),
                },
            };
        }
        self.dispatch_request_inner(req).await
    }

    async fn dispatch_request_inner(&self, req: IpcRequest) -> IpcResponse {
        if let Some(diagnostic) = crate::guardrails::check_request_guardrail(&req) {
            return IpcResponse::Error { diagnostic };
        }
        *self.last_activity.lock().unwrap() = Instant::now();
        let session_id = req
            .options
            .session
            .clone()
            .unwrap_or_else(|| "default".to_owned());
        if let Some(response) = self.handle_global_request(&req, &session_id).await {
            return response;
        }

        // A batch containing registry-wide commands cannot hold a session lock while
        // closing that very session. Ordinary session-local batches keep one lock.
        if let IpcCommand::Batch {
            commands,
            continue_on_error,
        } = &req.command
            && commands
                .iter()
                .any(|command| batch_has_global_command(command, &req.options))
        {
            return Box::pin(self.run_batch(
                None,
                req.options,
                commands.clone(),
                *continue_on_error,
            ))
            .await;
        }
        let create = !matches!(
            req.command,
            IpcCommand::Listen(_)
                | IpcCommand::Trace {
                    op: TraceOp::Stop { .. }
                }
                | IpcCommand::Vault { .. }
        );
        loop {
            let slot = match self.get_session(&session_id, create, req.options.owner.clone()) {
                Ok(Some(slot)) => slot,
                Ok(None) => {
                    if let IpcCommand::Vault { ref op } = req.command {
                        let _guard = self.vault_lock.lock().unwrap();
                        if let VaultDispatchAction::Immediate(resp) =
                            prepare_vault_action(None, &req, op)
                        {
                            return *resp;
                        }
                    }
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("no active session '{session_id}'"),
                        ),
                    };
                }
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let guard = slot.lock().await;
            if !self.is_current_session(&session_id, &slot) {
                continue;
            }
            let mut session = ActiveSession {
                session: guard,
                registry: &self.sessions,
            };
            session.last_active = Instant::now();
            if session.trace_recording.is_some() {
                crate::trace::TraceEvents::sample(&mut session).await;
            }
            session.prune_dead_tabs().await;
            let response = self.handle_session_request(&mut session, req).await;
            *self.last_activity.lock().unwrap() = Instant::now();
            return response;
        }
    }

    async fn handle_global_request(
        &self,
        req: &IpcRequest,
        session_id: &str,
    ) -> Option<IpcResponse> {
        match &req.command {
            IpcCommand::DaemonStatus => {
                self.reap_expired_and_idle().await;
                return Some(IpcResponse::Json {
                    value: self.status_json(),
                });
            }
            IpcCommand::DaemonStop => {
                crate::daemon_log::log_event("INFO", "daemon stop requested");
                self.shutdown().await;
                return Some(IpcResponse::Text {
                    content: "farsite daemon stopped cleanly".into(),
                });
            }
            IpcCommand::DaemonLogs { lines } => {
                return Some(IpcResponse::Json {
                    value: crate::daemon_log::tail_logs_json(lines.unwrap_or(100)),
                });
            }
            IpcCommand::DaemonDrain { .. } => {
                self.begin_drain();
                let active_sessions = self.session_count();
                return Some(IpcResponse::Json {
                    value: serde_json::json!({
                        "draining": true,
                        "drained": active_sessions == 0,
                        "active_sessions": active_sessions,
                    }),
                });
            }
            IpcCommand::Doctor => {
                return Some(IpcResponse::Json {
                    value: crate::doctor::run_doctor(Some(self.status_json())),
                });
            }
            IpcCommand::SessionList { owner } => {
                let sessions = self
                    .session_list()
                    .into_iter()
                    .filter(|session| {
                        owner
                            .as_ref()
                            .is_none_or(|owner| session["owner"].as_str() == Some(owner.as_str()))
                    })
                    .collect::<Vec<_>>();
                return Some(IpcResponse::Json {
                    value: serde_json::json!({"count": sessions.len(), "sessions": sessions}),
                });
            }
            IpcCommand::SessionClose { name } => {
                let target = name.as_deref().unwrap_or(session_id);
                let closed = self.close_session(target).await;
                let status = self.status_json();
                return Some(IpcResponse::Json {
                    value: serde_json::json!({
                        "session": target,
                        "closed": closed,
                        "active_sessions": self.session_count(),
                        "chrome_running": status["chrome_pid"].is_number(),
                        "firefox_running": status["firefox_pid"].is_number(),
                    }),
                });
            }
            IpcCommand::SessionCloseAll => {
                let mut closed = 0;
                for (id, _) in self.session_slots() {
                    closed += usize::from(self.close_session(&id).await);
                }
                return Some(IpcResponse::Json {
                    value: serde_json::json!({"closed": closed, "active_sessions": self.session_count()}),
                });
            }
            IpcCommand::SessionDetach { name } => {
                let target = name.as_deref().unwrap_or(session_id);
                let (removed, external) = self.end_session(target, true).await;
                return Some(IpcResponse::Json {
                    value: serde_json::json!({
                        "session": target,
                        "detached": removed,
                        "external_browser_kept_alive": external,
                        "active_sessions": self.session_count(),
                    }),
                });
            }
            IpcCommand::Trace { op } => return inspect_trace_op(op),
            IpcCommand::InstallList => {
                let chrome_sys = farsite_cdp::find_chrome_binary();
                let chrome_cached = farsite_cdp::find_installed_chrome();
                let ff_sys = farsite_bidi::find_firefox_binary();
                let ff_cached = farsite_bidi::find_installed_firefox();
                let wk_bin = farsite_webkit::find_webkit_binary(false);
                let wk_driver = farsite_webkit::find_webkit_driver();
                let wk_webdriver_opt_in = std::env::var("FARSITE_WEBKIT_WEBDRIVER").as_deref()
                    == Ok("1")
                    || std::env::var_os("FARSITE_TAURI_APP").is_some();
                return Some(IpcResponse::Json {
                    value: serde_json::json!({
                        "browsers": [
                            {
                                "engine": "chrome",
                                "installed": chrome_sys.is_some() || chrome_cached.is_some(),
                                "source": if chrome_cached.is_some() { "farsite_cache" } else if chrome_sys.is_some() { "system" } else { "missing" },
                                "path": chrome_cached.as_ref().or(chrome_sys.as_ref()).map(|p| p.display().to_string()),
                            },
                            {
                                "engine": "firefox",
                                "installed": ff_sys.is_some() || ff_cached.is_some(),
                                "source": if ff_cached.is_some() { "farsite_cache" } else if ff_sys.is_some() { "system" } else { "missing" },
                                "path": ff_cached.as_ref().or(ff_sys.as_ref()).map(|p| p.display().to_string()),
                            },
                            {
                                "engine": "webkit",
                                "installed": wk_bin.is_some() || (wk_webdriver_opt_in && wk_driver.is_some()),
                                "source": if wk_bin.is_some() { "inspector_pipe" } else if wk_driver.is_some() { "system_webdriver" } else { "missing" },
                                "path": wk_bin.as_ref().or(wk_driver.as_ref()).map(|p| p.display().to_string()),
                            }
                        ]
                    }),
                });
            }
            IpcCommand::InstallUpdate { browser } => {
                return Some(match browser {
                    EngineKind::Chrome => match farsite_cdp::update_chrome().await {
                        Ok(info) => IpcResponse::Json {
                            value: serde_json::to_value(info).unwrap_or_default(),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                        },
                    },
                    EngineKind::Firefox => match farsite_bidi::update_firefox().await {
                        Ok(info) => IpcResponse::Json {
                            value: serde_json::to_value(info).unwrap_or_default(),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                        },
                    },
                    EngineKind::Webkit => match farsite_webkit::update_webkit_binary().await {
                        Ok(path) => IpcResponse::Json {
                            value: serde_json::json!({
                                "browser": "webkit",
                                "status": "updated",
                                "path": path.display().to_string(),
                            }),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                        },
                    },
                });
            }
            IpcCommand::InstallClean { browser } => {
                let mut removed = Vec::new();
                let clean_chrome = browser.is_none() || *browser == Some(EngineKind::Chrome);
                let clean_firefox = browser.is_none() || *browser == Some(EngineKind::Firefox);
                let clean_webkit = browser.is_none() || *browser == Some(EngineKind::Webkit);
                if clean_chrome {
                    match farsite_cdp::clean_chrome_cache() {
                        Ok(paths) => removed.extend(paths),
                        Err(e) => return Some(IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) }),
                    }
                }
                if clean_firefox {
                    match farsite_bidi::clean_firefox_cache() {
                        Ok(paths) => removed.extend(paths),
                        Err(e) => return Some(IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) }),
                    }
                }
                if clean_webkit {
                    match farsite_webkit::clean_webkit_cache() {
                        Ok(paths) => removed.extend(paths),
                        Err(e) => return Some(IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) }),
                    }
                }
                return Some(IpcResponse::Json {
                    value: serde_json::json!({"removed": removed, "count": removed.len()}),
                });
            }
            IpcCommand::Install { browser } => {
                return Some(match browser {
                    EngineKind::Chrome => match farsite_cdp::ensure_chrome(false).await {
                        Ok(info) => IpcResponse::Json {
                            value: serde_json::to_value(info).unwrap_or_default(),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                        },
                    },
                    EngineKind::Firefox => match farsite_bidi::ensure_firefox(false).await {
                        Ok(info) => IpcResponse::Json {
                            value: serde_json::to_value(info).unwrap_or_default(),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                        },
                    },
                    EngineKind::Webkit => match farsite_webkit::install_webkit_binary().await {
                        Ok(path) => IpcResponse::Json {
                            value: serde_json::json!({
                                "browser": "webkit",
                                "status": "installed",
                                "path": path.display().to_string(),
                            }),
                        },
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                        },
                    },
                });
            }
            _ => {}
        }
        None
    }

    async fn run_batch(
        &self,
        mut session: Option<&mut Session>,
        base_opts: farsite_proto::RequestOptions,
        commands: Vec<IpcCommand>,
        continue_on_error: bool,
    ) -> IpcResponse {
        let mut results = Vec::with_capacity(commands.len());
        let mut failed_at_step: Option<usize> = None;
        let mut error_detail: Option<serde_json::Value> = None;
        let mut last_ref = None;
        let mut last_url = None;
        let mut last_text = None;
        let mut step_values: Vec<Option<String>> = Vec::with_capacity(commands.len());
        let mut named_vars = HashMap::new();
        for (idx, cmd) in commands.into_iter().enumerate() {
            let cmd = match substitute_batch_variables(
                cmd,
                &last_ref,
                &last_url,
                &last_text,
                &step_values,
                &named_vars,
                &results,
            ) {
                Ok(command) => command,
                Err(diagnostic) => {
                    let val =
                        serde_json::to_value(IpcResponse::Error { diagnostic }).unwrap_or_default();
                    results.push(serde_json::json!({"step": idx, "ok": false, "failed": true, "response": val}));
                    step_values.push(None);
                    if failed_at_step.is_none() {
                        failed_at_step = Some(idx);
                        error_detail = Some(val);
                    }
                    if !continue_on_error {
                        break;
                    }
                    continue;
                }
            };
            let save_as = match &cmd {
                IpcCommand::BatchStep(step) => step.options.save_as.clone(),
                _ => None,
            };
            let sub_req = match crate::dispatch::prepare_batch_step(cmd, &base_opts)
                .and_then(|prepared| crate::dispatch::resolve_batch_step(prepared, &results))
            {
                Ok(req) => req,
                Err(diagnostic) => {
                    let resp = IpcResponse::Error { diagnostic };
                    let val = serde_json::to_value(&resp).unwrap_or_default();
                    results.push(serde_json::json!({
                        "step": idx,
                        "ok": false,
                        "failed": true,
                        "response": val,
                    }));
                    step_values.push(None);
                    if failed_at_step.is_none() {
                        failed_at_step = Some(idx);
                        error_detail = Some(val);
                    }
                    if !continue_on_error {
                        break;
                    }
                    continue;
                }
            };
            let step_timeout = sub_req
                .options
                .timeout_ms
                .filter(|ms| *ms > 0)
                .filter(|_| !matches!(&sub_req.command, IpcCommand::Assert { .. }));
            let resp = if let Some(session) = session.as_deref_mut() {
                if let Some(ms) = step_timeout {
                    run_with_request_deadline(ms, self.handle_session_request(session, sub_req))
                        .await
                        .unwrap_or_else(|_| IpcResponse::Error {
                            diagnostic: diag_err(
                                DiagnosticCode::SettleTimeout,
                                format!("request timed out after {ms}ms"),
                            ),
                        })
                } else {
                    Box::pin(self.handle_session_request(session, sub_req)).await
                }
            } else {
                Box::pin(self.dispatch_request(sub_req)).await
            };
            let is_err = resp.is_failure();
            let val = serde_json::to_value(&resp).unwrap_or_default();
            results.push(serde_json::json!({
                "step": idx,
                "ok": !is_err,
                "failed": is_err,
                "response": val,
            }));
            let extracted_ref = extract_batch_ref(&val);
            let extracted_url = find_batch_string(&val, &["url"]);
            let extracted_text = if let IpcResponse::Text { content } = &resp {
                Some(content.clone())
            } else {
                find_batch_string(&val, &["value", "text", "content"])
            };
            let primary = extracted_ref
                .clone()
                .or_else(|| extracted_text.clone())
                .or_else(|| extracted_url.clone());
            step_values.push(primary.clone());
            if extracted_ref.is_some() {
                last_ref = extracted_ref;
            }
            if extracted_url.is_some() {
                last_url = extracted_url;
            }
            if extracted_text.is_some() {
                last_text = extracted_text;
            }
            if let (Some(name), Some(value)) = (save_as, primary) {
                named_vars.insert(name, value);
            }
            if is_err {
                if failed_at_step.is_none() {
                    failed_at_step = Some(idx);
                    error_detail = Some(val);
                }
                if !continue_on_error {
                    break;
                }
            }
        }
        let failed_count = results
            .iter()
            .filter(|result| result["failed"] == true)
            .count();
        IpcResponse::Json {
            value: serde_json::json!({
                "ok": failed_count == 0,
                "completed_steps": results.len(),
                "failed_count": failed_count,
                "failed_at_step": failed_at_step,
                "error": error_detail,
                "results": results,
            }),
        }
    }

    async fn handle_session_request(&self, session: &mut Session, req: IpcRequest) -> IpcResponse {
        if let Some(diagnostic) = crate::guardrails::check_request_guardrail(&req) {
            return IpcResponse::Error { diagnostic };
        }
        let session_id = session.id.clone();
        let preferred_engine = req.options.engine;
        if let IpcCommand::Trace { ref op } = req.command {
            return match op {
                TraceOp::Start => {
                    crate::trace::TraceEvents::start(session).await;
                    session.trace_recording = Some(TraceRecorder::default());
                    IpcResponse::Json {
                        value: serde_json::json!({"tracing": true, "session": session_id}),
                    }
                }
                TraceOp::Stop { out } => stop_trace_session(session, &session_id, out).await,
                TraceOp::Inspect { .. } | TraceOp::View { .. } => {
                    inspect_trace_op(op).expect("trace inspection or viewer response")
                }
            };
        }
        if let IpcCommand::Batch {
            commands,
            continue_on_error,
        } = req.command
        {
            return Box::pin(self.run_batch(
                Some(session),
                req.options,
                commands,
                continue_on_error,
            ))
            .await;
        }

        let clock_command = matches!(req.command, IpcCommand::Clock { .. });
        if !clock_command
            && let Err(diagnostic) = session.restore_clock_frames(preferred_engine, self.config.settle_timeout).await
        {
            return IpcResponse::Error { diagnostic };
        }

        let trace_cmd_label = format!("{:?}", req.command)
            .split([' ', '{', '('])
            .next()
            .unwrap_or("cmd")
            .to_string();
        let trace_started = Instant::now();
        let tracing = session.trace_recording.is_some();
        let parameters = tracing.then(|| crate::trace::trace_parameters(&req.command));
        let capture_evidence = tracing && !matches!(req.command, IpcCommand::Vault { .. });
        if tracing {
            crate::trace::TraceEvents::sample(session).await;
        }
        let trace_before = if capture_evidence {
            crate::trace::TraceEvents::capture(session, preferred_engine).await
        } else {
            None
        };

        let skip_inline = matches!(
            req.command,
            IpcCommand::Shot(_) | IpcCommand::Listen(_) | IpcCommand::Video { .. }
                | IpcCommand::DaemonStatus
                | IpcCommand::DaemonStop
                | IpcCommand::DaemonLogs { .. }
                | IpcCommand::DaemonDrain { .. }
                | IpcCommand::Doctor
                | IpcCommand::SessionList { .. }
                | IpcCommand::SessionClose { .. }
                | IpcCommand::SessionCloseAll
                | IpcCommand::SessionDetach { .. }
                | IpcCommand::Vault { .. }
                | IpcCommand::Install { .. }
                | IpcCommand::InstallUpdate { .. }
                | IpcCommand::InstallClean { .. }
                | IpcCommand::InstallList
        );
        let capture_opts = if skip_inline {
            None
        } else {
            req.options.capture.clone().filter(|c| c.is_active())
        };
        let listen_opts = if skip_inline {
            None
        } else {
            req.options.listen.clone()
        };

        // A lifecycle command chooses its new active tab. Other inline operations
        // retain the source tab even when the action adopts a popup.
        let inline_tab_id = if matches!(req.command,
            IpcCommand::Open { .. } | IpcCommand::Tab { .. } | IpcCommand::AttachTarget { .. }
            | IpcCommand::Fork { .. } | IpcCommand::Rewind { .. } | IpcCommand::StorageStateLoad { .. }
            | IpcCommand::Handoff { .. })
        {
            None
        } else {
            crate::engine_tab::EngineTab::from_session(session, preferred_engine).ok().map(|tab| tab.tab_id())
        };
        let pre_frame = if let Some(ref cap) = capture_opts
            && inline_tab_id.is_some()
            && cap.filmstrip
            && matches!(cap.start, FilmstripStart::Before)
        {
            capture_active_annotated_frame(session, preferred_engine, cap.annotate).await
        } else {
            None
        };

        if listen_opts.is_some() && inline_tab_id.is_some() {
            start_active_listen(session, preferred_engine, false).await;
        }

        let vault_command = matches!(req.command, IpcCommand::Vault { .. });
        let expressions = req.options.expect.clone();
        let expectations = if expressions.is_empty() {
            None
        } else {
            Some(crate::dispatch::CommandExpectations::capture(session, &req.options).await)
        };
        let mut resp = Box::pin(self.handle_request_inner(session, req)).await;
        if !clock_command && !matches!(resp, IpcResponse::Error { .. })
            && let Err(diagnostic) = session.restore_clock_frames(preferred_engine, self.config.settle_timeout).await
        {
            resp = IpcResponse::Error { diagnostic };
        }
        if let Some(expectations) = expectations {
            resp = expectations.attach(session, preferred_engine, &expressions, resp).await;
            if vault_command && !matches!(resp, IpcResponse::Error { .. }) && resp.is_failure() {
                resp = IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::BlockedByGuardrail, "--expect failed"),
                };
            }
        }
        if let Some(mut recorder) = session.video_recorder.take() {
            let _ = crate::dispatch::sample_video(session, &mut recorder).await;
            session.video_recorder = Some(recorder);
        }
        if !matches!(resp, IpcResponse::Error { .. }) {
            if let Some(ref lo) = listen_opts {
                if inline_tab_id.is_none() {
                    start_active_listen(session, preferred_engine, true).await;
                }
                resp = match collect_listen_on_tab(session, preferred_engine, inline_tab_id, lo).await {
                    Ok(listen_json) => attach_listen_to_response(resp, listen_json),
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, format!("inline listen failed: {e}")),
                    },
                };
            }
            if !matches!(resp, IpcResponse::Error { .. }) && let Some(ref cap) = capture_opts {
                resp = match run_inline_capture_on_tab(session, preferred_engine, inline_tab_id, pre_frame, cap).await {
                    Ok(capture_json) => attach_capture_to_response(resp, capture_json),
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, format!("inline capture failed: {e}")),
                    },
                };
            }
        }
        if tracing {
            crate::trace::TraceEvents::sample(session).await;
            let trace_after = if capture_evidence {
                crate::trace::TraceEvents::capture(session, preferred_engine).await
            } else {
                None
            };
            record_trace_step(
                session, preferred_engine, trace_cmd_label,
                trace_started.elapsed().as_millis() as u64, &resp,
            );
            if let (Some(rec), Some(parameters)) = (session.trace_recording.as_mut(), parameters) {
                rec.attach_evidence(parameters, trace_before, trace_after);
            }
        }
        resp
    }

    async fn handle_handoff(&self, session: &mut Session, req: &IpcRequest) -> IpcResponse {
        let IpcCommand::Handoff { until_url, wait_ready, timeout_ms, return_headless, save_state } = &req.command else {
            unreachable!()
        };
        if let Err(diagnostic) = crate::handoff::validate_handoff_args(until_url.as_deref(), *wait_ready, *timeout_ms) {
            return IpcResponse::Error { diagnostic };
        }
        if let Err(diagnostic) = apply_session_policy_and_transport(session, req).await {
            return IpcResponse::Error { diagnostic };
        }
        let engine = req.options.engine;
        let (old_tab_id, url, initial_state) = {
            let mut tab = match crate::engine_tab::EngineTab::from_session(session, engine) {
                Ok(tab) => tab,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            let url = tab.url();
            let state = match tab.export_storage_state_json().await {
                Ok(state) => state,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            (tab.tab_id(), url, state)
        };
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temp_path = std::env::temp_dir().join(format!("farsite-handoff-{}-{nonce}.json", std::process::id()));
        let state_bytes = match serde_json::to_vec(&initial_state) {
            Ok(bytes) => bytes,
            Err(error) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, error.to_string()) },
        };
        if let Err(error) = crate::crypto::write_owner_only_file(&temp_path, &state_bytes, true) {
            return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, format!("write handoff state: {error}")) };
        }
        let result = self.run_handoff(
            session, req, old_tab_id, url, &temp_path, until_url.as_deref(), *wait_ready,
            *timeout_ms, *return_headless, save_state.clone(),
        ).await;
        let _ = std::fs::remove_file(temp_path);
        result
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_handoff(
        &self,
        session: &mut Session,
        req: &IpcRequest,
        old_tab_id: u64,
        url: String,
        state_path: &std::path::Path,
        until_url: Option<&str>,
        wait_ready: bool,
        timeout_ms: u64,
        return_headless: bool,
        save_state: Option<String>,
    ) -> IpcResponse {
        let handoff_started = Instant::now();
        let engine = req.options.engine;
        if let Err(diagnostic) = session.close_tab(engine, Some(old_tab_id)).await {
            return IpcResponse::Error { diagnostic };
        }
        let mut options = req.options.clone();
        options.state_path = Some(state_path.to_string_lossy().into_owned());
        options.frame = None;
        let opened = Box::pin(self.handle_request_inner(session, IpcRequest {
            command: IpcCommand::Open { url: url.clone(), headed: true },
            options: options.clone(),
        })).await;
        if let IpcResponse::Error { diagnostic } = opened {
            return IpcResponse::Error { diagnostic };
        }
        let sem_opts = SemanticOptions {
            mask_untrusted: options.mask_untrusted,
            scope_active_modal: false,
            collapse_repeating: true,
        };
        let deadline = Instant::now() + Duration::from_millis(timeout_ms);
        let (final_url, health, updated_state) = loop {
            let (current_url, current_health) = {
                let mut tab = match crate::engine_tab::EngineTab::from_session(session, engine) {
                    Ok(tab) => tab,
                    Err(_) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, "handoff window closed before completion") },
                };
                if tab.refresh_snapshot_checked(sem_opts).await.is_err() {
                    return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, "handoff window closed before completion") };
                }
                (tab.url(), tab.graph().page_health().clone())
            };
            if crate::handoff::handoff_satisfied(&current_url, &current_health, until_url, wait_ready) {
                let state = match crate::engine_tab::EngineTab::from_session(session, engine) {
                    Ok(mut tab) => match tab.export_storage_state_json().await {
                        Ok(state) => state,
                        Err(diagnostic) => return IpcResponse::Error { diagnostic },
                    },
                    Err(diagnostic) => return IpcResponse::Error { diagnostic },
                };
                break (current_url, current_health, state);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::SettleTimeout, format!("handoff timed out at {current_url} with health {}", current_health.status)) };
            }
            tokio::time::sleep(Duration::from_millis(150).min(remaining)).await;
        };
        if let Some(path) = &save_state {
            let path = farsite_proto::normalize_os_path(path);
            let bytes = match serde_json::to_vec_pretty(&updated_state) {
                Ok(bytes) => bytes,
                Err(error) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, error.to_string()) },
            };
            if let Err(error) = crate::crypto::write_owner_only_file(&path, &bytes, false) {
                return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, format!("save handoff state: {error}")) };
            }
        }
        if return_headless {
            let bytes = match serde_json::to_vec(&updated_state) {
                Ok(bytes) => bytes,
                Err(error) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, error.to_string()) },
            };
            if let Err(error) = crate::crypto::write_owner_only_file(state_path, &bytes, false) {
                return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, format!("stage returned storage state: {error}")) };
            }
            let headed_id = match crate::engine_tab::EngineTab::from_session(session, engine) {
                Ok(tab) => tab.tab_id(),
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            if let Err(diagnostic) = session.close_tab(engine, Some(headed_id)).await {
                return IpcResponse::Error { diagnostic };
            }
            let opened = Box::pin(self.handle_request_inner(session, IpcRequest {
                command: IpcCommand::Open { url: final_url.clone(), headed: false },
                options,
            })).await;
            if let IpcResponse::Error { diagnostic } = opened {
                return IpcResponse::Error { diagnostic };
            }
        }
        IpcResponse::Json { value: serde_json::json!({
            "handed_off": true,
            "url": final_url,
            "health": health,
            "elapsed_ms": handoff_started.elapsed().as_millis() as u64,
            "returned_headless": return_headless,
            "saved_state": save_state,
        }) }
    }

    async fn handle_request_inner(&self, session: &mut Session, req: IpcRequest) -> IpcResponse {
        let (vp_w, vp_h) = self.config.default_viewport;
        let max_tabs = self.config.max_tabs_per_session;
        let settle_timeout = self.config.settle_timeout;

        match &req.command {
            IpcCommand::Handoff { .. } => return self.handle_handoff(session, &req).await,
            IpcCommand::Tab { op: TabOp::Close { tab } } => {
                return match session.close_tab(req.options.engine, *tab).await {
                    Ok(value) => IpcResponse::Json { value },
                    Err(diagnostic) => IpcResponse::Error { diagnostic },
                };
            }
            IpcCommand::Listen(opts) => {
                start_active_listen(session, req.options.engine, true).await;
                return match collect_active_listen(session, req.options.engine, opts).await {
                    Ok(value) => IpcResponse::Json { value },
                    Err(e) => IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e) },
                };
            }
            IpcCommand::Video { op } => {
                let mut recorder = session.video_recorder.take();
                let resp = crate::dispatch::dispatch_video(session, req.options.engine, op, &mut recorder).await;
                session.video_recorder = recorder;
                return resp;
            }
            IpcCommand::Vault { op } => {
                let mut vault_req = req.clone();
                let live_url = if matches!(op, farsite_proto::VaultOp::Fill { .. } | farsite_proto::VaultOp::FillTotp { .. }) {
                    if let Err(diagnostic) = apply_session_policy_and_transport(session, &req).await {
                        return IpcResponse::Error { diagnostic };
                    }
                    match crate::middleware::verify_live_vault_target(session, &mut vault_req).await {
                        Ok(url) => Some(url),
                        Err(diagnostic) => return IpcResponse::Error { diagnostic },
                    }
                } else {
                    None
                };
                let IpcCommand::Vault { op } = &vault_req.command else { unreachable!() };
                let action = {
                    let _guard = self.vault_lock.lock().unwrap();
                    crate::middleware::prepare_vault_action_verified(&vault_req, op, live_url.as_deref())
                };
                match action {
                    VaultDispatchAction::Immediate(resp) => return *resp,
                    VaultDispatchAction::ExecuteFill { fill_req, success_payload } => {
                        let inner = crate::middleware::execute_verified_vault_fill(
                            session, &fill_req, settle_timeout,
                        ).await;
                        return finalize_vault_fill_response(inner, success_payload);
                    }
                }
            }
            IpcCommand::Crawl {
                url,
                max_pages,
                max_depth,
                same_origin,
                respect_robots,
                format,
                rps,
            } => {
                if let Err(d) = apply_session_policy_and_transport(session, &req).await {
                    return IpcResponse::Error { diagnostic: d };
                }
                let value = run_polite_crawl_with_rps(
                    &session.net.clone(),
                    url,
                    *max_pages,
                    *max_depth,
                    *same_origin,
                    *respect_robots,
                    *format,
                    *rps,
                )
                .await;
                return IpcResponse::Json { value };
            }
            _ => {}
        }
        let mut req = req;
        if req.options.frame.is_none()
            && let Some((tab_id, epoch)) = crate::engine_tab::EngineTab::from_session(session, req.options.engine)
                .ok().map(|tab| (tab.tab_id(), tab.snapshot().doc_epoch))
        {
            req.options.frame = session.active_frame_for_tab(tab_id, epoch);
        }
        let resolved_engine = req.options.engine;

        if let Err(d) = apply_session_policy_and_transport(session, &req).await {
            return IpcResponse::Error { diagnostic: d };
        }

        if matches!(req.command, IpcCommand::Open { .. }) {
            if let Some(path) = &req.options.state_path {
                let path = farsite_proto::normalize_os_path(path);
                if let Err(err) = std::fs::read_to_string(&path).and_then(|raw| {
                    serde_json::from_str::<farsite_runtime::BrowserStorageState>(&raw)
                        .map(|_| ())
                        .map_err(std::io::Error::other)
                }) {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!(
                                "cannot load storage state '{}': {err}",
                                farsite_proto::format_display_path(&path)
                            ),
                        ),
                    };
                }
            }
            if session
                .estimated_mem_bytes()
                .saturating_add(24 * 1024 * 1024)
                > self.config.max_session_mem_bytes
            {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        "session memory cap exceeded",
                    ),
                };
            }
        }

        if matches!(req.command, IpcCommand::SetContent { .. }) {
            let has_tab = match resolved_engine {
                EngineKind::Chrome => session.active_chrome_tab.is_some(),
                EngineKind::Firefox => session.active_firefox_tab.is_some(),
                EngineKind::Webkit => session.active_webkit_tab.is_some(),
            };
            if !has_tab {
                let opened = Box::pin(self.handle_request_inner(
                    session,
                    IpcRequest {
                        command: IpcCommand::Open {
                            url: "about:blank".into(),
                            headed: false,
                        },
                        options: req.options.clone(),
                    },
                ))
                .await;
                if matches!(opened, IpcResponse::Error { .. }) {
                    return opened;
                }
            }
        }
        // Live inspection must preserve the masking selected when the active tab was opened.
        let retain_mask = matches!(
            req.command,
            IpcCommand::Map
                | IpcCommand::Zoom { .. }
                | IpcCommand::Find(_)
                | IpcCommand::FindSelector { .. }
                | IpcCommand::Get { .. }
                | IpcCommand::Query { .. }
                | IpcCommand::Read { .. }
                | IpcCommand::Extract { .. }
                | IpcCommand::DomInspect { .. }
        );
        let active_id = match resolved_engine {
            EngineKind::Chrome => session.active_chrome_tab,
            EngineKind::Firefox => session.active_firefox_tab,
            EngineKind::Webkit => session.active_webkit_tab,
        };
        if retain_mask
            && req.options.mask_untrusted
            && let Some(id) = active_id
        {
            session.masked_tabs.insert(id);
        }
        let unified_sem_opts = SemanticOptions {
            mask_untrusted: req.options.mask_untrusted
                || (retain_mask && active_id.is_some_and(|id| session.masked_tabs.contains(&id))),
            scope_active_modal: false,
            collapse_repeating: true,
        };
        if let Some(resp) = Box::pin(crate::dispatch::try_dispatch_unified(
            session,
            resolved_engine,
            &req,
            unified_sem_opts,
            settle_timeout,
            max_tabs,
            (vp_w, vp_h),
        ))
        .await
        {
            return resp;
        }

        let mut config = LaunchConfig::from_request(&req);
        if config.connect.is_none() && matches!(req.command, IpcCommand::Open { .. }) {
            config.connect = match resolved_engine {
                EngineKind::Chrome => session
                    .chrome_external
                    .as_ref()
                    .map(|(endpoint, _)| endpoint.clone()),
                EngineKind::Firefox => session
                    .firefox_external
                    .as_ref()
                    .map(|(endpoint, _)| endpoint.clone()),
                EngineKind::Webkit => None,
            };
        }
        let explicit_launch =
            config != LaunchConfig::default() || matches!(req.command, IpcCommand::Open { .. });
        match resolved_engine {
            EngineKind::Webkit => {
                let host = self.webkit_host.clone();
                let response = handle_webkit_request(
                    &mut *host.lock().await,
                    session,
                    req,
                    (vp_w, vp_h),
                    settle_timeout,
                    max_tabs,
                )
                .await;
                if !session.webkit_tabs.is_empty() {
                    session.webkit_host = Some(host);
                }
                response
            }
            EngineKind::Firefox => {
                let active_host = session
                    .active_firefox_tab
                    .and_then(|id| session.firefox_tabs.get(&id))
                    .and_then(|tab| session.firefox_hosts.get(tab.bidi_connection().ws_url()))
                    .cloned();
                let host = if let Some(host) = active_host.filter(|_| !explicit_launch) {
                    host
                } else {
                    self.firefox_hosts
                        .write()
                        .unwrap()
                        .entry(config.clone())
                        .or_insert_with(|| Arc::new(Mutex::new(FirefoxHost::new(config))))
                        .clone()
                };
                let response = handle_firefox_request(
                    &host,
                    session,
                    req,
                    (vp_w, vp_h),
                    settle_timeout,
                    max_tabs,
                )
                .await;
                for tab in session.firefox_tabs.values() {
                    session
                        .firefox_hosts
                        .entry(tab.bidi_connection().ws_url().to_owned())
                        .or_insert_with(|| host.clone());
                }
                response
            }
            EngineKind::Chrome => {
                let active_host = session
                    .active_chrome_tab
                    .and_then(|id| session.chrome_tabs.get(&id))
                    .and_then(|tab| session.chrome_hosts.get(tab.cdp_connection().ws_url()))
                    .cloned();
                let host = if let Some(host) = active_host.filter(|_| !explicit_launch) {
                    host
                } else {
                    self.chrome_hosts
                        .write()
                        .unwrap()
                        .entry(config.clone())
                        .or_insert_with(|| {
                            Arc::new(Mutex::new(ChromeHost::new(
                                config,
                                self.config.chrome_disk_cache_dir.clone(),
                            )))
                        })
                        .clone()
                };
                let response = handle_chrome_request(
                    &host,
                    session,
                    req,
                    (vp_w, vp_h),
                    settle_timeout,
                    max_tabs,
                )
                .await;
                for tab in session.chrome_tabs.values() {
                    session
                        .chrome_hosts
                        .entry(tab.cdp_connection().ws_url().to_owned())
                        .or_insert_with(|| host.clone());
                }
                response
            }
        }
    }
}

fn batch_has_global_command(command: &IpcCommand, options: &farsite_proto::RequestOptions) -> bool {
    let Ok(prepared) = crate::dispatch::prepare_batch_step(command.clone(), options) else {
        return false;
    };
    let command = &prepared.command;
    match command {
        IpcCommand::Batch { commands, .. } => commands.iter()
            .any(|command| batch_has_global_command(command, &prepared.options)),
        IpcCommand::DaemonStatus
        | IpcCommand::DaemonStop
        | IpcCommand::DaemonLogs { .. }
        | IpcCommand::DaemonDrain { .. }
        | IpcCommand::Doctor
        | IpcCommand::SessionList { .. }
        | IpcCommand::SessionClose { .. }
        | IpcCommand::SessionCloseAll
        | IpcCommand::SessionDetach { .. }
        | IpcCommand::Install { .. }
        | IpcCommand::InstallUpdate { .. }
        | IpcCommand::InstallClean { .. }
        | IpcCommand::InstallList => true,
        _ => false,
    }
}

async fn run_with_request_deadline<F>(timeout_ms: u64, future: F) -> Result<IpcResponse, ()>
where
    F: std::future::Future<Output = IpcResponse>,
{
    tokio::time::timeout(std::time::Duration::from_millis(timeout_ms), future)
        .await.map_err(|_| ())
}

#[cfg(test)]
mod request_deadline_tests {
    use super::*;

    #[tokio::test]
    async fn request_deadline_stops_a_pending_lifecycle_future() {
        assert!(run_with_request_deadline(1, std::future::pending()).await.is_err());
    }
}

pub(crate) fn resolve_request_paths(req: &mut IpcRequest, caller_cwd: &str) {
    let cwd = farsite_proto::normalize_os_path(caller_cwd);
    if !cwd.is_absolute() {
        return;
    }
    let resolve = |value: &mut String| {
        let mut path = farsite_proto::normalize_os_path(value);
        if !path.is_absolute() {
            path = farsite_proto::normalize_os_path(&farsite_proto::format_display_path(
                &cwd.join(path),
            ));
        }
        *value = farsite_proto::format_display_path(&path);
    };
    let optional = |path: &mut Option<String>| {
        if let Some(path) = path {
            resolve(path);
        }
    };
    optional(&mut req.options.profile_dir);
    optional(&mut req.options.state_path);
    optional(&mut req.options.fake_audio);
    optional(&mut req.options.fake_video);
    req.options.extensions.iter_mut().for_each(resolve);
    for cert in &mut req.options.client_certificates {
        optional(&mut cert.cert_path);
        optional(&mut cert.key_path);
        optional(&mut cert.pfx_path);
    }
    if let Some(capture) = &mut req.options.capture {
        optional(&mut capture.out);
    }
    if let Some(listen) = &mut req.options.listen {
        optional(&mut listen.out);
    }
    resolve_command_paths(&mut req.command, &resolve);
}

fn resolve_command_paths(command: &mut IpcCommand, resolve: &impl Fn(&mut String)) {
    use farsite_proto::{ActionOp, AssertOp, DownloadOp, EnvOp, FileChooserOp, NetOp, ProbeOp};
    let optional = |path: &mut Option<String>| {
        if let Some(path) = path {
            resolve(path);
        }
    };
    match command {
        IpcCommand::Batch { commands, .. } => {
            for cmd in commands {
                resolve_command_paths(cmd, resolve);
            }
        }
        IpcCommand::BatchStep(step) => {
            if let Some(path) = &mut step.options.state_path { resolve(path); }
            resolve_batch_json_paths(&mut step.command, resolve);
        }
        IpcCommand::Assert { op, .. } => {
            let mut op = op;
            while let AssertOp::Not { inner } = op {
                op = inner;
            }
            if let AssertOp::Snapshot { baseline, .. } = op {
                resolve(baseline);
            }
        }
        IpcCommand::Shot(opts) => optional(&mut opts.out),
        IpcCommand::Listen(opts) => optional(&mut opts.out),
        IpcCommand::Pdf(opts) => resolve(&mut opts.path),
        IpcCommand::DiffShot { baseline, out, .. } => {
            resolve(baseline);
            optional(out);
        }
        IpcCommand::StorageStateSave { path, .. }
        | IpcCommand::StorageStateLoad { path }
        | IpcCommand::Har { path, .. }
        | IpcCommand::ExportRecipe { path, .. }
        | IpcCommand::Replay { path }
        | IpcCommand::Env {
            op: EnvOp::Load { path },
        }
        | IpcCommand::Net {
            op: NetOp::ReplayHar { path, .. },
        }
        | IpcCommand::Trace {
            op: TraceOp::Inspect { path, .. },
        }
        | IpcCommand::Trace {
            op: TraceOp::Stop { out: path },
        }
        | IpcCommand::Act {
            action: ActionOp::Upload { path },
            ..
        }
        | IpcCommand::Video {
            op: farsite_proto::VideoOp::Start { path, .. },
        } => resolve(path),
        IpcCommand::Trace {
            op: TraceOp::View { path, out },
        } => {
            resolve(path);
            resolve(out);
        }
        IpcCommand::Act {
            action: ActionOp::UploadFiles { paths },
            ..
        }
        | IpcCommand::FileChooser {
            op: FileChooserOp::Set { paths },
        } => paths.iter_mut().for_each(resolve),
        IpcCommand::Download {
            op: DownloadOp::Trigger { out, .. } | DownloadOp::Wait { out, .. },
        }
        | IpcCommand::Probe(ProbeOp::Refs { out, .. })
        | IpcCommand::Speech { wav_out: out, .. }
        | IpcCommand::AddStyleTag { path: out, .. }
        | IpcCommand::AddScriptTag { path: out, .. }
        | IpcCommand::Extract { out, .. }
        | IpcCommand::Collect { out, .. }
        | IpcCommand::Handoff { save_state: out, .. }
        | IpcCommand::Net {
            op: NetOp::Intercept { body_file: out, .. },
        } => optional(out),
        IpcCommand::Cassette {
            op: farsite_proto::CassetteOp::Record { path } | farsite_proto::CassetteOp::Replay { path, .. },
        } => resolve(path),
        _ => {}
    }
}

/// Declarative steps may contain unresolved refs; handle their path-bearing fields
/// without deserializing the target or changing placeholder strings.
fn resolve_batch_json_paths(value: &mut serde_json::Value, resolve: &impl Fn(&mut String)) {
    let kind = value["type"].as_str().unwrap_or_default().to_owned();
    if kind == "batch" {
        if let Some(commands) = value["commands"].as_array_mut() {
            for command in commands {
                resolve_batch_json_paths(command, resolve);
            }
        }
        return;
    }
    if kind == "batch_step" {
        resolve_batch_json_paths(&mut value["command"], resolve);
        return;
    }
    let (container, field) = match kind.as_str() {
        "storage_state_save" | "storage_state_load" | "har" | "export_recipe" | "replay"
        | "pdf" | "add_style_tag" | "add_script_tag" => (value, "path"),
        "shot" | "listen" | "diff_shot" | "probe" => {
            if kind == "diff_shot" && let Some(path) = value["baseline"].as_str() {
                let mut path = path.to_owned();
                resolve(&mut path);
                value["baseline"] = path.into();
            }
            (value, "out")
        }
        "speech" => (value, "wav_out"),
        "extract" | "collect" => (value, "out"),
        "handoff" => (value, "save_state"),
        "env" | "video" | "cassette" => (&mut value["op"], "path"),
        "trace" => {
            let op = &mut value["op"];
            let field = if op["op"] == "stop" { "out" } else { "path" };
            (op, field)
        }
        "net" => {
            let op = &mut value["op"];
            let field = if op["cmd"] == "intercept" { "body_file" } else { "path" };
            (op, field)
        }
        "download" => (&mut value["op"], "out"),
        "assert" => {
            let mut op = &mut value["op"];
            while op["op"] == "not" {
                op = &mut op["inner"];
            }
            (op, "baseline")
        },
        "act" => (&mut value["action"], "path"),
        "file_chooser" => (&mut value["op"], "paths"),
        _ => return,
    };
    if let Some(path) = container.get_mut(field).and_then(|field| field.as_str().map(ToOwned::to_owned)) {
        let mut path = path;
        resolve(&mut path);
        container[field] = path.into();
    }
    if matches!(kind.as_str(), "act" | "file_chooser")
        && let Some(paths) = container.get_mut("paths").and_then(serde_json::Value::as_array_mut)
    {
        for path in paths {
            if let Some(raw) = path.as_str() {
                let mut raw = raw.to_owned();
                resolve(&mut raw);
                *path = raw.into();
            }
        }
    }
}

fn idle_hosts<H>(hosts: &HostRegistry<H>) -> Vec<OwnedMutexGuard<H>> {
    hosts
        .write()
        .unwrap()
        .values()
        .filter(|host| Arc::strong_count(host) == 1)
        .filter_map(|host| host.clone().try_lock_owned().ok())
        .collect()
}

async fn close_tabs(session: &mut Session) {
    for (_, tab) in std::mem::take(&mut session.chrome_tabs) {
        tab.close().await;
    }
    for (_, tab) in std::mem::take(&mut session.firefox_tabs) {
        tab.close().await;
    }
    for (_, tab) in std::mem::take(&mut session.webkit_tabs) {
        tab.close().await;
    }
    session.release_unused_hosts();
}

struct ActiveSession<'a> {
    session: tokio::sync::MutexGuard<'a, Session>,
    registry: &'a RwLock<SessionRegistry>,
}

impl std::ops::Deref for ActiveSession<'_> {
    type Target = Session;
    fn deref(&self) -> &Session {
        &self.session
    }
}
impl std::ops::DerefMut for ActiveSession<'_> {
    fn deref_mut(&mut self) -> &mut Session {
        &mut self.session
    }
}
impl Drop for ActiveSession<'_> {
    fn drop(&mut self) {
        self.session.last_active = Instant::now();
        self.session.release_unused_hosts();
        self.registry.write().unwrap().update_summary(&self.session);
    }
}

fn substitute_batch_variables(
    command: IpcCommand,
    last_ref: &Option<String>,
    last_url: &Option<String>,
    last_text: &Option<String>,
    step_values: &[Option<String>],
    named_vars: &HashMap<String, String>,
    results: &[serde_json::Value],
) -> Result<IpcCommand, ActionDiagnostic> {
    let IpcCommand::BatchStep(mut step) = command else {
        return Ok(command);
    };
    fn replace(
        value: &mut serde_json::Value,
        last_ref: &Option<String>,
        last_url: &Option<String>,
        last_text: &Option<String>,
        step_values: &[Option<String>],
        named_vars: &HashMap<String, String>,
        results: &[serde_json::Value],
    ) -> Result<(), ActionDiagnostic> {
        match value {
            serde_json::Value::String(raw) => {
                let bytes = raw.as_bytes();
                let mut output = String::new();
                let mut cursor = 0;
                let mut index = 0;
                while index < bytes.len() {
                    if bytes[index] != b'$' {
                        index += 1;
                        continue;
                    }
                    let start = index;
                    index += 1;
                    while index < bytes.len()
                        && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                    {
                        index += 1;
                    }
                    if index == start + 1 {
                        continue;
                    }
                    let name = &raw[start + 1..index];
                    if name.strip_prefix("step").is_some_and(|tail| {
                        !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
                    }) && raw[index..].starts_with(".ref")
                    {
                        index += 4;
                    }
                    output.push_str(&raw[cursor..start]);
                    let variable = &raw[start..index];
                    let value = match name {
                        "last_ref" => last_ref.clone(),
                        "last_url" => last_url.clone(),
                        "last_text" => last_text.clone(),
                        _ if variable.ends_with(".ref") && name.strip_prefix("step").is_some_and(|tail| {
                            !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
                        }) => name.strip_prefix("step")
                            .and_then(|number| number.parse::<usize>().ok())
                            .and_then(|number| number.checked_sub(1))
                            .and_then(|number| results.get(number))
                                .and_then(extract_batch_ref),
                        _ if name.strip_prefix("step").is_some_and(|tail| {
                            !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
                        }) =>
                        {
                            name.strip_prefix("step")
                                .and_then(|number| number.parse::<usize>().ok())
                                .and_then(|number| number.checked_sub(1))
                                .and_then(|number| step_values.get(number))
                                .and_then(Clone::clone)
                        }
                        _ => named_vars.get(name).cloned(),
                    }
                    .ok_or_else(|| {
                        diag_err(
                            DiagnosticCode::InvalidQuery,
                            format!("unresolved batch variable {variable}"),
                        )
                    })?;
                    output.push_str(&value);
                    cursor = index;
                }
                output.push_str(&raw[cursor..]);
                *raw = output;
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    replace(
                        value,
                        last_ref,
                        last_url,
                        last_text,
                        step_values,
                        named_vars,
                        results,
                    )?;
                }
            }
            serde_json::Value::Object(values) => {
                for value in values.values_mut() {
                    replace(
                        value,
                        last_ref,
                        last_url,
                        last_text,
                        step_values,
                        named_vars,
                        results,
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    replace(
        &mut step.command,
        last_ref,
        last_url,
        last_text,
        step_values,
        named_vars,
        results,
    )?;
    Ok(IpcCommand::BatchStep(step))
}

fn extract_batch_ref(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(fields) => fields
            .get("ref")
            .or_else(|| fields.get("target"))
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| raw.parse::<farsite_proto::SnapshotRef>().ok())
            .map(|reference| reference.to_string())
            .or_else(|| fields.values().find_map(extract_batch_ref)),
        serde_json::Value::Array(values) => values.iter().find_map(extract_batch_ref),
        _ => None,
    }
}

fn find_batch_string(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    match value {
        serde_json::Value::Object(fields) => keys
            .iter()
            .find_map(|key| {
                fields
                    .get(*key)
                    .and_then(serde_json::Value::as_str)
                    .map(ToString::to_string)
            })
            .or_else(|| {
                fields
                    .values()
                    .find_map(|value| find_batch_string(value, keys))
            }),
        serde_json::Value::Array(values) => values
            .iter()
            .find_map(|value| find_batch_string(value, keys)),
        _ => None,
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn requests_for_different_sessions_do_not_wait_on_one_session_lock() {
        tokio::task::LocalSet::new().run_until(async {
            let state = Arc::new(DaemonState::new(DaemonConfig::default()));
            let held = state.get_session("slow", true, None).unwrap().unwrap().lock_owned().await;
            let request = |id: &str| IpcRequest {
                options: farsite_proto::RequestOptions { session: Some(id.into()), ..Default::default() },
                command: IpcCommand::Net { op: farsite_proto::NetOp::RouteList },
            };
            let first_state = Arc::clone(&state);
            let first = tokio::task::spawn_local(async move {
                first_state.dispatch_request(request("slow")).await
            });
            tokio::task::yield_now().await;
            let second = tokio::time::timeout(
                Duration::from_secs(1),
                state.dispatch_request(request("fast")),
            ).await.unwrap();
            assert!(matches!(second, IpcResponse::Json { .. }));
            drop(held);
            assert!(matches!(first.await.unwrap(), IpcResponse::Json { .. }));
        }).await;
    }

    #[test]
    fn declarative_upload_paths_resolve_without_consuming_reference_placeholders() {
        let sandbox = farsite_testkit::TestSandbox::new("batch-path");
        let cwd = farsite_proto::format_display_path(sandbox.path());
        let mut req = IpcRequest {
            command: IpcCommand::BatchStep(farsite_proto::BatchStep {
                command: json!({
                    "type": "act", "target": "$last_ref",
                    "action": {"op": "upload_files", "paths": ["a.txt", "b.txt"]}
                }),
                options: Default::default(),
            }),
            options: Default::default(),
        };
        resolve_request_paths(&mut req, &cwd);
        let IpcCommand::BatchStep(step) = req.command else { panic!("batch step changed type") };
        assert_eq!(step.command["target"], "$last_ref");
        assert_eq!(step.command["action"]["paths"], json!([
            farsite_proto::format_display_path(&sandbox.path().join("a.txt")),
            farsite_proto::format_display_path(&sandbox.path().join("b.txt")),
        ]));
    }
}
