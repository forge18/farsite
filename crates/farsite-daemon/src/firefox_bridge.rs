//! Bridge routing daemon IPC commands to real Firefox (`farsite-bidi::FirefoxTab`)
//! when `--engine firefox` is active, reusing the exact same semantic, paint, and policy crates.

use crate::daemon::LaunchConfig;
use crate::external_bridge::{
    check_open_preconditions, check_tab_capacity, finish_origin_bootstrap, load_optional_storage_state_checked, origin_bootstrap, register_firefox_tab, resolve_open_profile, tab_list_entries,
};
use crate::har::merged_tab_extra_headers;
use crate::mtls_proxy::{MtlsProxyGuard, start_browser_mtls_proxy};
use crate::session_state::Session;
use farsite_bidi::{
    BidiConnection, FirefoxLaunchOptions, FirefoxProcess, FirefoxStorageState, FirefoxTab,
};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EmulateConfig, IpcCommand, IpcRequest, IpcResponse, TabOp,
};
use farsite_semantic::SemanticOptions;
use serde_json::json;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Default)]
pub struct FirefoxHost {
    process: Option<FirefoxProcess>,
    mtls_proxy: Option<MtlsProxyGuard>,
    pub(crate) config: LaunchConfig,
}

impl FirefoxHost {
    pub(crate) fn new(config: LaunchConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    pub async fn connection(
        &mut self,
        session: &mut Session,
        viewport: (u32, u32),
    ) -> Result<BidiConnection, ActionDiagnostic> {
        if let Some(endpoint) = self.config.connect.as_deref() {
            if !self.config.client_certificates.is_empty() {
                return Err(diag_err(
                    DiagnosticCode::InvalidQuery,
                    "--connect cannot be combined with --client-cert",
                ));
            }
            if let Some((saved, connection)) = &session.firefox_external
                && saved == endpoint
                && connection
                        .send_with_timeout("session.status", json!({}), Duration::from_secs(1))
                        .await.is_ok()
            {
                return Ok(connection.clone());
            }
            let connection = BidiConnection::connect(endpoint)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            if let Ok(status) = connection
                .send_with_timeout("session.status", json!({}), Duration::from_secs(2))
                .await
                && status["ready"].as_bool() == Some(true)
            {
                let mut always_match = serde_json::Map::new();
                always_match.insert("unhandledPromptBehavior".into(), json!({ "default": "ignore" }));
                if self.config.ignore_https_errors {
                    always_match.insert("acceptInsecureCerts".into(), json!(true));
                }
                connection
                    .send_with_timeout(
                        "session.new",
                        json!({ "capabilities": { "alwaysMatch": always_match } }),
                        Duration::from_secs(10),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            let _ = connection
                .send_with_timeout(
                    "session.subscribe",
                    json!({
                        "events": [
                            "browsingContext.load",
                            "browsingContext.userPromptOpened",
                            "network.beforeRequestSent",
                            "network.responseCompleted",
                            "network.fetchError",
                            "log.entryAdded"
                        ]
                    }),
                    Duration::from_secs(2),
                )
                .await;
            session.firefox_external = Some((endpoint.to_owned(), connection.clone()));
            return Ok(connection);
        }
        session.firefox_external = None;
        if let Some(proc) = &mut self.process
            && (proc.has_exited()
                || proc
                    .bidi()
                    .send_with_timeout("session.status", json!({}), Duration::from_secs(1))
                    .await
                    .is_err())
        {
            self.shutdown().await;
        }
        if let Some(guard) = &self.mtls_proxy {
            guard.set_policy(session.net.policy());
        }
        if self.process.is_none() {
            if self.mtls_proxy.is_none() {
                self.mtls_proxy = start_browser_mtls_proxy(
                    self.config.proxy.as_deref(),
                    &self.config.client_certificates,
                    self.config.ignore_https_errors,
                    &session.net.policy(),
                )
                .await?;
            }
            let config = &self.config;
            let launch_opts = FirefoxLaunchOptions {
                headed: config.headed,
                viewport,
                fake_audio: config.fake_audio.is_some(),
                fake_video: config.fake_video.is_some(),
                proxy_server: config.proxy.clone().or_else(|| {
                    self.mtls_proxy.as_ref().map(|guard| guard.proxy_url().to_string())
                }),
                proxy_bypass: config.proxy_bypass.clone(),
                ignore_https_errors: config.ignore_https_errors,
                profile_dir: config.profile_dir.clone(),
                ..FirefoxLaunchOptions::default()
            };
            self.process = Some(
                FirefoxProcess::launch(launch_opts)
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?,
            );
        }
        Ok(self
            .process
            .as_ref()
            .expect("firefox launched")
            .bidi()
            .clone())
    }

    pub fn has_persistent_profile(&self) -> bool {
        self.config.profile_dir.is_some()
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().and_then(FirefoxProcess::pid)
    }

    pub fn profile_dir(&self) -> Option<String> {
        if self.has_persistent_profile() {
            return None;
        }
        self.process
            .as_ref()
            .map(|p| p.profile_dir().display().to_string())
    }

    pub(crate) fn managed_download_directory(&self) -> Option<std::path::PathBuf> {
        self.process.as_ref().map(|process| process.profile_dir().join("downloads"))
    }

    pub fn is_running(&self) -> bool {
        self.process.is_some()
    }

    pub async fn shutdown(&mut self) -> bool {
        let proxy = self.mtls_proxy.take().is_some();
        if let Some(proc) = self.process.take() {
            proc.close().await;
            return true;
        }
        proxy
    }
}

pub async fn handle_firefox_request(
    host: &Mutex<FirefoxHost>,
    session: &mut Session,
    req: IpcRequest,
    default_viewport: (u32, u32),
    settle_timeout: Duration,
    max_tabs: usize,
) -> IpcResponse {
    let sem_opts = SemanticOptions {
        mask_untrusted: req.options.mask_untrusted,
        scope_active_modal: false,
        collapse_repeating: true,
    };

    match req.command {
        IpcCommand::Open { url, headed } => {
            if let Err(d) = check_open_preconditions(session, max_tabs, &url) {
                return IpcResponse::Error { diagnostic: d };
            }
            let (resolved, open_vp, has_override) =
                resolve_open_profile(&req.options, default_viewport);
            let bidi = match host.lock().await.connection(session, open_vp).await {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let mut initial_storage = match load_optional_storage_state_checked(req.options.state_path.as_deref()) {
                Ok(state) => state,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            let needs_emulation = has_override || !req.options.grant_permissions.is_empty();
            let mut emulation = if has_override { resolved.to_emulate_config() } else { EmulateConfig::default() };
            emulation.grant_permissions = req.options.grant_permissions.clone();
            if needs_emulation
                && let Some(storage) = initial_storage.as_mut()
                && storage.origin.is_empty() {
                storage.origin = farsite_runtime::url_origin(&url);
            }
            let tab_id = session.alloc_tab_id();
            let extra_headers = merged_tab_extra_headers(&session.net, &url);
            let use_default_ctx =
                session.firefox_external.is_some() || host.lock().await.has_persistent_profile();
            let requires_origin = needs_emulation && extra_headers.iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("authorization"));
            let bootstrap = if requires_origin {
                if use_default_ctx {
                    return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached,
                        "pre-navigation emulation with authorization requires a fresh browser context") };
                }
                match origin_bootstrap(&url) {
                    Ok(bootstrap) => Some(bootstrap),
                    Err(diagnostic) => return IpcResponse::Error { diagnostic },
                }
            } else { None };
            let initial_url = if let Some((bootstrap, _)) = &bootstrap { bootstrap.as_str() }
                else if needs_emulation { "about:blank" } else { &url };
            let initial_policy = if needs_emulation && bootstrap.is_none() {
                farsite_proto::HttpPolicy::default()
            } else { session.net.policy() };
            let initial_mocks = bootstrap.as_ref().map(|(_, rule)| vec![rule.clone()])
                .unwrap_or_else(|| session.net.mocks());
            let scripts = if needs_emulation { &[][..] } else { &session.init_scripts };
            let headers = if needs_emulation { &[][..] } else { &extra_headers };
            match FirefoxTab::open_with_options(
                bidi,
                tab_id,
                initial_url,
                open_vp,
                headed,
                initial_policy,
                initial_mocks,
                initial_storage.as_ref(),
                use_default_ctx,
                scripts,
                headers,
            )
            .await
            {
                Ok(mut tab) => {
                    if needs_emulation {
                        let setup = async {
                            tab.set_http_policy(session.net.policy()).await?;
                            tab.set_extra_headers(&extra_headers).await?;
                            for script in &session.init_scripts {
                                tab.add_init_script(script).await?;
                            }
                            let permissions = std::mem::take(&mut emulation.grant_permissions);
                            let origin = url::Url::parse(&url).ok().map(|parsed| parsed.origin().ascii_serialization()).unwrap_or_default();
                            for permission in &permissions {
                                tab.raw_bidi("permissions.setPermission", json!({
                                    "descriptor":{"name":permission}, "state":"granted", "origin":origin, "userContext":tab.user_context()
                                })).await?;
                            }
                            tab.emulate(&emulation).await?;
                            emulation.grant_permissions = permissions;
                            if let Some((bootstrap_url, _)) = &bootstrap {
                                finish_origin_bootstrap(
                                    crate::engine_tab::EngineTab::Firefox(&mut tab), bootstrap_url, &session.net,
                                ).await.map_err(|d| farsite_bidi::BidiError::Launch(d.message))?;
                            }
                            tab.navigate(&url, settle_timeout, sem_opts).await
                        }.await;
                        if let Err(e) = setup {
                            tab.close().await;
                            return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) };
                        }
                        session.set_tab_emulation(tab_id, &emulation);
                    }
                    if !needs_emulation
                        && let Err(e) = tab.refresh_snapshot(sem_opts).await
                    {
                        tab.close().await;
                        return IpcResponse::Error {
                            diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                        };
                    }
                    if req.options.clear_overlays
                        && !req.options.dry_run
                        && !req.options.confirm_writes
                    {
                        crate::widgets::clear_blocking_overlays(
                            &mut crate::engine_tab::EngineTab::Firefox(&mut tab),
                            settle_timeout,
                            sem_opts,
                        )
                        .await;
                    }
                    let map = tab.graph().region_map();
                    register_firefox_tab(session, tab_id, tab);
                    if sem_opts.mask_untrusted {
                        session.masked_tabs.insert(tab_id);
                    }
                    IpcResponse::Map(map)
                }
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            }
        }
        IpcCommand::Tabs => {
            let tabs = tab_list_entries(
                "firefox",
                session.active_firefox_tab,
                session.firefox_tabs.values().map(|t| {
                    (
                        t.id,
                        t.url().to_string(),
                        t.title().to_string(),
                        t.generation(),
                        t.attached,
                    )
                }),
            );
            IpcResponse::Json {
                value: json!({ "session": session.id, "tabs": tabs }),
            }
        }
        IpcCommand::Tab { op } => match op {
            TabOp::List => {
                let active = session.active_firefox_tab;
                let tabs: Vec<serde_json::Value> = session
                    .firefox_tabs
                    .values()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "engine": "firefox",
                            "url": t.url(),
                            "title": t.title(),
                            "generation": t.generation(),
                            "attached": t.attached,
                            "active": active == Some(t.id),
                        })
                    })
                    .collect();
                IpcResponse::Json {
                    value: json!({
                        "session": session.id,
                        "active_tab": active,
                        "tabs": tabs,
                    }),
                }
            }
            TabOp::New { url } => {
                if let Err(reason) = session.net.policy().check("GET", &url) {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::BlockedByGuardrail, reason),
                    };
                }
                if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                    return IpcResponse::Error { diagnostic };
                }
                let target_url = if url.is_empty() {
                    "about:blank".to_string()
                } else {
                    url
                };
                let bidi = match host
                    .lock()
                    .await
                    .connection(session, default_viewport)
                    .await
                {
                    Ok(b) => b,
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                };
                let tab_id = session.alloc_tab_id();
                let extra_headers = merged_tab_extra_headers(&session.net, &target_url);
                let use_default_ctx = session.firefox_external.is_some()
                    || host.lock().await.has_persistent_profile();
                match FirefoxTab::open_with_options(
                    bidi,
                    tab_id,
                    &target_url,
                    default_viewport,
                    false,
                    session.net.policy(),
                    session.net.mocks(),
                    None,
                    use_default_ctx,
                    &session.init_scripts,
                    &extra_headers,
                )
                .await
                {
                    Ok(tab) => {
                        let map = tab.graph().region_map();
                        register_firefox_tab(session, tab_id, tab);
                        IpcResponse::Json {
                            value: json!({
                                "tab_id": tab_id,
                                "engine": "firefox",
                                "url": map.url,
                                "title": map.title,
                                "generation": map.generation,
                                "regions": map.regions.len(),
                            }),
                        }
                    }
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                    },
                }
            }
            TabOp::Switch { tab } => {
                if session.firefox_tabs.contains_key(&tab) {
                    let activated = session.activate_tab(farsite_proto::EngineKind::Firefox, tab);
                    debug_assert!(activated);
                    let t = &session.firefox_tabs[&tab];
                    let map = t.graph().region_map();
                    IpcResponse::Json {
                        value: json!({
                            "switched_to": tab,
                            "url": map.url,
                            "title": map.title,
                            "generation": map.generation,
                        }),
                    }
                } else {
                    IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("Firefox tab {tab} not found"),
                        ),
                    }
                }
            }
            TabOp::Close { tab } => {
                let target_id = tab.or(session.active_firefox_tab);
                let Some(tid) = target_id else {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, "no active Firefox tab"),
                    };
                };
                let Some(removed) = session.firefox_tabs.remove(&tid) else {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("Firefox tab {tid} not found"),
                        ),
                    };
                };
                removed.close().await;
                session.masked_tabs.remove(&tid);
                if session.active_firefox_tab == Some(tid) {
                    session.active_firefox_tab = session.firefox_tabs.keys().next_back().copied();
                }
                IpcResponse::Json {
                    value: json!({
                        "closed_tab": tid,
                        "active_tab": session.active_firefox_tab,
                        "remaining_tabs": session.firefox_tabs.len(),
                    }),
                }
            }
        },
        IpcCommand::StorageStateLoad { path } => {
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
            }
            let st: FirefoxStorageState = match load_optional_storage_state_checked(Some(&path)) {
                Ok(Some(v)) => v,
                Ok(None) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, "missing storage state") },
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            let url = active_ff_ref(session)
                .map(|t| t.url().to_string())
                .unwrap_or_else(|_| "about:blank".into());
            let bidi = match host
                .lock()
                .await
                .connection(session, default_viewport)
                .await
            {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let use_default_ctx =
                session.firefox_external.is_some() || host.lock().await.has_persistent_profile();
            let extra_headers = merged_tab_extra_headers(&session.net, &url);
            match FirefoxTab::open_with_options(
                bidi,
                tid,
                &url,
                default_viewport,
                false,
                session.net.policy(),
                session.net.mocks(),
                Some(&st),
                use_default_ctx,
                &session.init_scripts,
                &extra_headers,
            )
            .await
            {
                Ok(tab) => {
                    register_firefox_tab(session, tid, tab);
                    IpcResponse::Text {
                        content: format!("loaded Firefox storage state from {path}"),
                    }
                }
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            }
        }
        IpcCommand::Checkpoint { name } => match active_ff_ref(session) {
            Ok(tab) => match tab.capture_checkpoint(name.clone()).await {
                Ok(cp) => {
                    let url = cp.url.clone();
                    session.firefox_checkpoints.insert(name.clone(), cp);
                    IpcResponse::Json {
                        value: json!({ "checkpoint": name, "url": url, "engine": "firefox" }),
                    }
                }
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            },
            Err(d) => IpcResponse::Error { diagnostic: d },
        },
        IpcCommand::Fork { name } => {
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
            }
            let Some(cp) = session.firefox_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Firefox checkpoint '{name}' not found"),
                    ),
                };
            };
            let bidi = match host
                .lock()
                .await
                .connection(session, default_viewport)
                .await
            {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let use_default_ctx =
                session.firefox_external.is_some() || host.lock().await.has_persistent_profile();
            let extra_headers = merged_tab_extra_headers(&session.net, &cp.url);
            match FirefoxTab::fork_from_checkpoint_with_options(
                bidi,
                tid,
                &cp,
                session.net.policy(),
                session.net.mocks(),
                use_default_ctx,
                &session.init_scripts,
                &extra_headers,
            )
            .await
            {
                Ok(tab) => {
                    let map = tab.graph().region_map();
                    register_firefox_tab(session, tid, tab);
                    IpcResponse::Json {
                        value: json!({
                            "forked_from": name,
                            "tab_id": tid,
                            "url": map.url,
                            "regions": map.regions.len(),
                            "engine": "firefox",
                        }),
                    }
                }
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            }
        }
        IpcCommand::Rewind { name } => {
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
            }
            let Some(cp) = session.firefox_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Firefox checkpoint '{name}' not found"),
                    ),
                };
            };
            let bidi = match host
                .lock()
                .await
                .connection(session, default_viewport)
                .await
            {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let use_default_ctx =
                session.firefox_external.is_some() || host.lock().await.has_persistent_profile();
            let extra_headers = merged_tab_extra_headers(&session.net, &cp.url);
            match FirefoxTab::fork_from_checkpoint_with_options(
                bidi,
                tid,
                &cp,
                session.net.policy(),
                session.net.mocks(),
                use_default_ctx,
                &session.init_scripts,
                &extra_headers,
            )
            .await
            {
                Ok(tab) => {
                    let map = tab.graph().region_map();
                    register_firefox_tab(session, tid, tab);
                    IpcResponse::Map(map)
                }
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            }
        }
        other => IpcResponse::Error {
            diagnostic: diag_err(
                DiagnosticCode::Detached,
                format!("command {other:?} is not supported on `--engine firefox` yet"),
            ),
        },
    }
}

fn active_ff_ref(session: &Session) -> Result<&FirefoxTab, ActionDiagnostic> {
    let tid = session.active_firefox_tab.ok_or_else(|| {
        diag_err(
            DiagnosticCode::Detached,
            "no open Firefox tab in session; run `farsite --engine firefox open <url>` first",
        )
    })?;
    session.firefox_tabs.get(&tid).ok_or_else(|| {
        diag_err(
            DiagnosticCode::Detached,
            format!("Firefox tab {tid} not found"),
        )
    })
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
