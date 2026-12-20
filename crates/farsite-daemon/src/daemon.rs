//! Multi-session local daemon (`DaemonConfig`, `DaemonState`), TTL/idle resource reaper,
//! inline capture/listen/trace middleware, and top-level engine routing.

use crate::capture::attach_capture_to_response;
use crate::chrome_bridge::{ChromeHost, handle_chrome_request};
use crate::crawl::run_polite_crawl;
use crate::external_bridge::apply_session_policy_and_transport;
use crate::firefox_bridge::{FirefoxHost, handle_firefox_request};
use crate::listen::attach_listen_to_response;
use crate::middleware::{
    VaultDispatchAction, capture_active_frame, collect_active_listen, finalize_vault_fill_response,
    inspect_trace_op, prepare_vault_action, record_trace_step, run_inline_capture,
    start_active_listen, stop_trace_session,
};
use crate::resources::current_process_rss_bytes;
use crate::session_state::Session;
use crate::trace_bundle::TraceRecorder;
use crate::webkit_bridge::{WebKitHost, handle_webkit_request};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, FilmstripStart, IpcCommand, IpcRequest,
    IpcResponse, TraceOp,
};
use farsite_semantic::SemanticOptions;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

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

pub struct DaemonState {
    config: DaemonConfig,
    sessions: HashMap<String, Session>,
    chrome_host: ChromeHost,
    firefox_host: FirefoxHost,
    webkit_host: WebKitHost,
    started_at: Instant,
    last_activity: Instant,
}

impl DaemonState {
    pub fn new(config: DaemonConfig) -> Self {
        let now = Instant::now();
        let mut chrome_host = ChromeHost::default();
        chrome_host.disk_cache_dir = config.chrome_disk_cache_dir.clone();
        Self {
            config,
            sessions: HashMap::new(),
            chrome_host,
            firefox_host: FirefoxHost::default(),
            webkit_host: WebKitHost::default(),
            started_at: now,
            last_activity: now,
        }
    }

    pub fn config(&self) -> &DaemonConfig {
        &self.config
    }

    pub fn session_count(&self) -> usize {
        self.sessions.len()
    }

    pub fn has_session(&self, id: &str) -> bool {
        self.sessions.contains_key(id)
    }

    pub fn child_pids(&self) -> Vec<u32> {
        let mut pids = Vec::new();
        if let Some(p) = self.chrome_host.pid() {
            pids.push(p);
        }
        if let Some(p) = self.firefox_host.pid() {
            pids.push(p);
        }
        pids
    }

    pub fn child_temp_dirs(&self) -> Vec<String> {
        let mut dirs = Vec::new();
        if let Some(d) = self.chrome_host.user_data_dir() {
            dirs.push(d);
        }
        if let Some(d) = self.firefox_host.profile_dir() {
            dirs.push(d);
        }
        dirs
    }

    pub fn is_idle_expired(&self) -> bool {
        let Some(timeout) = self.config.daemon_idle_timeout else {
            return false;
        };
        self.sessions.is_empty() && self.last_activity.elapsed() >= timeout
    }

    /// Reap all sessions whose idle time exceeds `config.session_ttl`.
    pub async fn reap_expired_at(&mut self, now: Instant) -> usize {
        let ttl = self.config.session_ttl;
        let expired: Vec<_> = self
            .sessions
            .iter()
            .filter(|(_, session)| now.saturating_duration_since(session.last_active) >= ttl)
            .map(|(id, _)| id.clone())
            .collect();
        for id in &expired {
            self.close_session(id).await;
        }
        expired.len()
    }

    /// Cleanly dispose expired sessions and shut down idle browser processes.
    pub async fn reap_expired_and_idle(&mut self) -> (usize, bool) {
        let reaped = self.reap_expired_at(Instant::now()).await;
        let chrome_tabs: usize = self.sessions.values().map(|s| s.chrome_tabs.len()).sum();
        let chrome_closed = if chrome_tabs == 0 && self.chrome_host.is_running() {
            self.chrome_host.shutdown().await
        } else {
            false
        };
        let firefox_tabs: usize = self.sessions.values().map(|s| s.firefox_tabs.len()).sum();
        let firefox_closed = if firefox_tabs == 0 && self.firefox_host.is_running() {
            self.firefox_host.shutdown().await
        } else {
            false
        };
        let webkit_tabs: usize = self.sessions.values().map(|s| s.webkit_tabs.len()).sum();
        let webkit_closed = if webkit_tabs == 0 && self.webkit_host.is_running() {
            self.webkit_host.shutdown();
            true
        } else {
            false
        };
        (reaped, chrome_closed || firefox_closed || webkit_closed)
    }

    /// Explicitly close a single session and release its browser resources immediately.
    pub async fn close_session(&mut self, session_id: &str) -> bool {
        let Some(sess) = self.sessions.remove(session_id) else {
            return false;
        };
        for (id, tab) in sess.chrome_tabs {
            if !sess.borrowed_chrome_tabs.contains(&id) {
                tab.close().await;
            }
        }
        for (_, tab) in sess.firefox_tabs {
            tab.close().await;
        }
        for (_, tab) in sess.webkit_tabs {
            tab.close().await;
        }
        let chrome_tabs: usize = self.sessions.values().map(|s| s.chrome_tabs.len()).sum();
        if chrome_tabs == 0 && self.chrome_host.is_running() {
            let _ = self.chrome_host.shutdown().await;
        }
        let firefox_tabs: usize = self.sessions.values().map(|s| s.firefox_tabs.len()).sum();
        if firefox_tabs == 0 && self.firefox_host.is_running() {
            let _ = self.firefox_host.shutdown().await;
        }
        let webkit_tabs: usize = self.sessions.values().map(|s| s.webkit_tabs.len()).sum();
        if webkit_tabs == 0 && self.webkit_host.is_running() {
            self.webkit_host.shutdown();
        }
        true
    }

    /// Clean full teardown of every session and spawned browser child process.
    pub async fn shutdown(&mut self) {
        let sessions: Vec<Session> = self.sessions.drain().map(|(_, s)| s).collect();
        for sess in sessions {
            for (id, tab) in sess.chrome_tabs {
                if !sess.borrowed_chrome_tabs.contains(&id) {
                    tab.close().await;
                }
            }
            for (_, tab) in sess.firefox_tabs {
                tab.close().await;
            }
            for (_, tab) in sess.webkit_tabs {
                tab.close().await;
            }
        }
        let _ = self.chrome_host.shutdown().await;
        let _ = self.firefox_host.shutdown().await;
        self.webkit_host.shutdown();
    }

    pub fn status_json(&self) -> serde_json::Value {
        let chrome_tabs: usize = self.sessions.values().map(|s| s.chrome_tabs.len()).sum();
        let firefox_tabs: usize = self.sessions.values().map(|s| s.firefox_tabs.len()).sum();
        let webkit_tabs: usize = self.sessions.values().map(|s| s.webkit_tabs.len()).sum();
        let session_ids: Vec<&String> = self.sessions.keys().collect();
        serde_json::json!({
            "daemon_pid": std::process::id(),
            "uptime_secs": self.started_at.elapsed().as_secs(),
            "rss_bytes": current_process_rss_bytes(),
            "active_sessions": self.sessions.len(),
            "sessions": session_ids,
            "chrome_tabs": chrome_tabs,
            "firefox_tabs": firefox_tabs,
            "webkit_tabs": webkit_tabs,
            "chrome_pid": self.chrome_host.pid(),
            "firefox_pid": self.firefox_host.pid(),
            "webkit_running": self.webkit_host.is_running(),
            "max_sessions": self.config.max_sessions,
            "max_tabs_per_session": self.config.max_tabs_per_session,
            "session_ttl_secs": self.config.session_ttl.as_secs(),
            "daemon_idle_timeout_secs": self.config.daemon_idle_timeout.map(|d| d.as_secs()),
        })
    }

    fn get_or_create_session(
        &mut self,
        session_id: &str,
    ) -> Result<&mut Session, ActionDiagnostic> {
        if !self.sessions.contains_key(session_id) {
            if self.sessions.len() >= self.config.max_sessions {
                return Err(diag_err(
                    DiagnosticCode::BlockedByGuardrail,
                    format!("max_sessions limit ({}) reached", self.config.max_sessions),
                ));
            }
            let session = Session::new(session_id.to_string())
                .map_err(|msg| diag_err(DiagnosticCode::Detached, msg))?;
            self.sessions.insert(session_id.to_string(), session);
        }

        let session = self.sessions.get_mut(session_id).expect("session exists");
        session.last_active = Instant::now();
        Ok(session)
    }

    async fn handle_trace_command(&mut self, session_id: &str, op: &TraceOp) -> IpcResponse {
        if let Some(resp) = inspect_trace_op(op) {
            return resp;
        }
        match op {
            TraceOp::Start => match self.get_or_create_session(session_id) {
                Ok(s) => {
                    s.trace_recording = Some(TraceRecorder::default());
                    IpcResponse::Json {
                        value: serde_json::json!({
                            "tracing": true,
                            "session": session_id,
                        }),
                    }
                }
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
            TraceOp::Stop { out } => {
                let Some(s) = self.sessions.get_mut(session_id) else {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("session '{session_id}' has no active trace recording"),
                        ),
                    };
                };
                stop_trace_session(s, session_id, out).await
            }
            TraceOp::Inspect { .. } => unreachable!(),
        }
    }

    pub async fn handle_request(&mut self, req: IpcRequest) -> IpcResponse {
        let session_id = req
            .options
            .session
            .clone()
            .unwrap_or_else(|| "default".to_string());

        let preferred_engine = req.options.engine;

        if let IpcCommand::Listen(ref opts) = req.command {
            self.last_activity = Instant::now();
            if let Some(session) = self.sessions.get_mut(&session_id) {
                start_active_listen(session, preferred_engine, true).await;
                return match collect_active_listen(session, preferred_engine, opts).await {
                    Ok(value) => IpcResponse::Json { value },
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e),
                    },
                };
            }
            return IpcResponse::Error {
                diagnostic: diag_err(DiagnosticCode::Detached, "no active session to listen to"),
            };
        }

        if let IpcCommand::Trace { ref op } = req.command {
            self.last_activity = Instant::now();
            return self.handle_trace_command(&session_id, op).await;
        }

        if let IpcCommand::Batch { commands } = req.command {
            self.last_activity = Instant::now();
            let base_opts = req.options.clone();
            let mut results = Vec::with_capacity(commands.len());
            let mut failed_at_step: Option<usize> = None;
            let mut error_detail: Option<serde_json::Value> = None;
            for (idx, cmd) in commands.into_iter().enumerate() {
                let sub_req = IpcRequest {
                    command: cmd,
                    options: base_opts.clone(),
                };
                let resp = Box::pin(self.handle_request(sub_req)).await;
                let is_err = match &resp {
                    IpcResponse::Error { .. } => true,
                    IpcResponse::Diff { diff, diagnostic } => {
                        diagnostic.is_some() || diff.expectations.iter().any(|e| !e.passed)
                    }
                    IpcResponse::Json { value } => {
                        let result = value.get("result").unwrap_or(value);
                        result["ok"] == false
                            || result["replayed"] == false
                            || result["expectations"].as_array().is_some_and(|items| {
                                items.iter().any(|item| item["passed"] == false)
                            })
                    }
                    _ => false,
                };
                let val = serde_json::to_value(&resp).unwrap_or_default();
                results.push(serde_json::json!({
                    "step": idx,
                    "ok": !is_err,
                    "response": val,
                }));
                if is_err {
                    failed_at_step = Some(idx);
                    error_detail = Some(val);
                    break;
                }
            }
            return IpcResponse::Json {
                value: serde_json::json!({
                    "ok": failed_at_step.is_none(),
                    "completed_steps": results.len(),
                    "failed_at_step": failed_at_step,
                    "error": error_detail,
                    "results": results,
                }),
            };
        }

        let trace_cmd_label = format!("{:?}", req.command)
            .split([' ', '{', '('])
            .next()
            .unwrap_or("cmd")
            .to_string();
        let trace_started = Instant::now();

        let skip_inline = matches!(
            req.command,
            IpcCommand::Shot(_)
                | IpcCommand::DaemonStatus
                | IpcCommand::DaemonStop
                | IpcCommand::SessionList
                | IpcCommand::SessionClose { .. }
                | IpcCommand::SessionCloseAll
                | IpcCommand::SessionDetach { .. }
                | IpcCommand::Vault { .. }
                | IpcCommand::Install { .. }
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

        let pre_frame = if let Some(ref cap) = capture_opts
            && cap.filmstrip
            && matches!(cap.start, FilmstripStart::Before)
            && let Some(session) = self.sessions.get_mut(&session_id)
        {
            capture_active_frame(session, preferred_engine).await
        } else {
            None
        };

        if listen_opts.is_some()
            && let Some(session) = self.sessions.get_mut(&session_id)
        {
            start_active_listen(session, preferred_engine, false).await;
        }

        let mut resp = Box::pin(self.handle_request_inner(req)).await;
        if let Some(session) = self.sessions.get_mut(&session_id) {
            record_trace_step(
                session,
                preferred_engine,
                trace_cmd_label,
                trace_started.elapsed().as_millis() as u64,
                &resp,
            );
        }
        if matches!(resp, IpcResponse::Error { .. }) {
            return resp;
        }
        if let Some(ref lo) = listen_opts {
            let listen_res = match self.sessions.get_mut(&session_id) {
                Some(session) => collect_active_listen(session, preferred_engine, lo).await,
                None => Err("no active session to listen to".to_string()),
            };
            match listen_res {
                Ok(listen_json) => {
                    resp = attach_listen_to_response(resp, listen_json);
                }
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("inline listen failed: {e}"),
                        ),
                    };
                }
            }
        }
        if let Some(ref cap) = capture_opts {
            let cap_res = match self.sessions.get_mut(&session_id) {
                Some(session) => {
                    run_inline_capture(session, preferred_engine, pre_frame, cap).await
                }
                None => Err("no active session for inline capture".to_string()),
            };
            match cap_res {
                Ok(capture_json) => attach_capture_to_response(resp, capture_json),
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("inline capture failed: {e}"),
                    ),
                },
            }
        } else {
            resp
        }
    }

    async fn handle_request_inner(&mut self, req: IpcRequest) -> IpcResponse {
        self.last_activity = Instant::now();
        self.reap_expired_at(self.last_activity).await;
        let session_id = req
            .options
            .session
            .clone()
            .unwrap_or_else(|| "default".to_string());
        let (vp_w, vp_h) = self.config.default_viewport;
        let max_tabs = self.config.max_tabs_per_session;
        let settle_timeout = self.config.settle_timeout;

        match &req.command {
            IpcCommand::DaemonStatus => {
                let _ = self.reap_expired_and_idle().await;
                return IpcResponse::Json {
                    value: self.status_json(),
                };
            }
            IpcCommand::DaemonStop => {
                self.shutdown().await;
                return IpcResponse::Text {
                    content: "farsite daemon stopped cleanly".into(),
                };
            }
            IpcCommand::SessionList => {
                let sessions: Vec<serde_json::Value> = self
                    .sessions
                    .iter()
                    .map(|(id, s)| {
                        serde_json::json!({
                            "session": id,
                            "chrome_tabs": s.chrome_tabs.len(),
                            "firefox_tabs": s.firefox_tabs.len(),
                            "webkit_tabs": s.webkit_tabs.len(),
                            "active_frame": s.active_frame,
                        })
                    })
                    .collect();
                return IpcResponse::Json {
                    value: serde_json::json!({
                        "count": sessions.len(),
                        "sessions": sessions,
                    }),
                };
            }
            IpcCommand::SessionClose { name } => {
                let target = name.clone().unwrap_or(session_id);
                let closed = self.close_session(&target).await;
                return IpcResponse::Json {
                    value: serde_json::json!({
                        "session": target,
                        "closed": closed,
                        "active_sessions": self.sessions.len(),
                        "chrome_running": self.chrome_host.is_running(),
                        "firefox_running": self.firefox_host.is_running(),
                    }),
                };
            }
            IpcCommand::SessionCloseAll => {
                let ids: Vec<String> = self.sessions.keys().cloned().collect();
                let mut closed = 0usize;
                for id in ids {
                    if self.close_session(&id).await {
                        closed += 1;
                    }
                }
                return IpcResponse::Json {
                    value: serde_json::json!({
                        "closed": closed,
                        "active_sessions": self.sessions.len(),
                    }),
                };
            }
            IpcCommand::Vault { op } => {
                match prepare_vault_action(self.sessions.get_mut(&session_id), &req, op) {
                    VaultDispatchAction::Immediate(resp) => return *resp,
                    VaultDispatchAction::ExecuteFill {
                        fill_req,
                        success_payload,
                    } => {
                        let inner = Box::pin(self.handle_request(*fill_req)).await;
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
            } => {
                let net = match self.get_or_create_session(&session_id) {
                    Ok(s) => {
                        if let Err(d) = apply_session_policy_and_transport(s, &req).await {
                            return IpcResponse::Error { diagnostic: d };
                        }
                        s.net.clone()
                    }
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                };
                let value = run_polite_crawl(
                    &net,
                    url,
                    *max_pages,
                    *max_depth,
                    *same_origin,
                    *respect_robots,
                    *format,
                )
                .await;
                return IpcResponse::Json { value };
            }
            IpcCommand::SessionDetach { name } => {
                let target = name.clone().unwrap_or(session_id);
                let detached = self.sessions.remove(&target);
                let detached_external = detached.as_ref().is_some_and(|s| {
                    s.chrome_external.is_some()
                        || s.firefox_external.is_some()
                        || s.webkit_external.is_some()
                });
                let removed = detached.is_some();
                // Detach drops the session's handles while leaving its browser targets alive.
                drop(detached);
                return IpcResponse::Json {
                    value: serde_json::json!({
                        "session": target,
                        "detached": removed,
                        "external_browser_kept_alive": detached_external,
                        "active_sessions": self.sessions.len(),
                    }),
                };
            }
            IpcCommand::InstallList => {
                let chrome_sys = farsite_cdp::find_chrome_binary();
                let chrome_cached = farsite_cdp::find_installed_chrome();
                let ff_sys = farsite_bidi::find_firefox_binary();
                let ff_cached = farsite_bidi::find_installed_firefox();
                let wk_bin = farsite_webkit::find_webkit_binary(false);
                let wk_driver = farsite_webkit::find_webkit_driver();
                return IpcResponse::Json {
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
                                "installed": wk_bin.is_some() || wk_driver.is_some(),
                                "source": if wk_bin.is_some() { "inspector_pipe" } else if wk_driver.is_some() { "system_webdriver" } else { "missing" },
                                "path": wk_bin.as_ref().or(wk_driver.as_ref()).map(|p| p.display().to_string()),
                            }
                        ]
                    }),
                };
            }
            IpcCommand::Install { browser } => {
                return match browser {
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
                };
            }
            _ => {}
        }

        // Inherit stateful `frame switch <id>` when no per-command `--frame` override is set.
        let mut req = req;
        if req.options.frame.is_none()
            && let Some(s) = self.sessions.get(&session_id)
        {
            req.options.frame = s.active_frame;
        }

        // Resolve active engine once across all three adapters, then run the single unified
        // cross-engine dispatcher before falling back to engine-specific host/lifecycle handlers.
        let resolved_engine = req.options.engine;
        let use_webkit = resolved_engine == EngineKind::Webkit;
        let use_firefox = resolved_engine == EngineKind::Firefox;

        // Apply per-request ceLLMate HTTP policy & enterprise transport config ONCE before
        // unified dispatch and engine bridges so every engine enforces policy identically.
        let session = match self.get_or_create_session(&session_id) {
            Ok(s) => s,
            Err(d) => return IpcResponse::Error { diagnostic: d },
        };
        if let Err(d) = apply_session_policy_and_transport(session, &req).await {
            return IpcResponse::Error { diagnostic: d };
        }

        if matches!(req.command, IpcCommand::Open { .. }) {
            let current = self
                .sessions
                .get(&session_id)
                .map_or(0, Session::estimated_mem_bytes);
            if current.saturating_add(24 * 1024 * 1024) > self.config.max_session_mem_bytes {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        "session memory cap exceeded",
                    ),
                };
            }
        }

        if matches!(req.command, IpcCommand::SetContent { .. }) {
            let has_tab =
                self.sessions
                    .get(&session_id)
                    .is_some_and(|session| match resolved_engine {
                        EngineKind::Chrome => session.active_chrome_tab.is_some(),
                        EngineKind::Firefox => session.active_firefox_tab.is_some(),
                        EngineKind::Webkit => session.active_webkit_tab.is_some(),
                    });
            if !has_tab {
                let opened = Box::pin(self.handle_request_inner(IpcRequest {
                    command: IpcCommand::Open {
                        url: "about:blank".into(),
                        headed: false,
                    },
                    options: req.options.clone(),
                }))
                .await;
                if matches!(opened, IpcResponse::Error { .. }) {
                    return opened;
                }
            }
        }

        // Live inspection must preserve the masking selected when the active tab was opened.
        let retain_mask = matches!(
            req.command,
            IpcCommand::Map | IpcCommand::Zoom { .. } | IpcCommand::Find(_)
                | IpcCommand::FindSelector { .. } | IpcCommand::Get { .. }
                | IpcCommand::Query { .. }
        );
        let session = self.sessions.get_mut(&session_id).expect("session exists");
        let active_id = match resolved_engine {
            EngineKind::Chrome => session.active_chrome_tab,
            EngineKind::Firefox => session.active_firefox_tab,
            EngineKind::Webkit => session.active_webkit_tab,
        };
        if retain_mask && req.options.mask_untrusted && let Some(id) = active_id {
            session.masked_tabs.insert(id);
        }
        let unified_sem_opts = SemanticOptions {
            mask_untrusted: req.options.mask_untrusted
                || (retain_mask && active_id.is_some_and(|id| session.masked_tabs.contains(&id))),
            scope_active_modal: false,
            collapse_repeating: false,
        };
        if let Ok(session) = self.get_or_create_session(&session_id)
            && let Some(resp) = Box::pin(crate::dispatch::try_dispatch_unified(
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

        if use_webkit {
            if let Err(d) = self.get_or_create_session(&session_id) {
                return IpcResponse::Error { diagnostic: d };
            }
            let session = self.sessions.get_mut(&session_id).expect("session exists");
            return Box::pin(handle_webkit_request(
                &mut self.webkit_host,
                session,
                req,
                (vp_w, vp_h),
                settle_timeout,
                max_tabs,
            ))
            .await;
        }

        if use_firefox {
            if let Err(d) = self.get_or_create_session(&session_id) {
                return IpcResponse::Error { diagnostic: d };
            }
            let session = self.sessions.get_mut(&session_id).expect("session exists");
            return Box::pin(handle_firefox_request(
                &mut self.firefox_host,
                session,
                req,
                (vp_w, vp_h),
                settle_timeout,
                max_tabs,
            ))
            .await;
        }

        if let Err(d) = self.get_or_create_session(&session_id) {
            return IpcResponse::Error { diagnostic: d };
        }
        let session = self.sessions.get_mut(&session_id).expect("session exists");
        Box::pin(handle_chrome_request(
            &mut self.chrome_host,
            session,
            req,
            (vp_w, vp_h),
            settle_timeout,
            max_tabs,
        ))
        .await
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
