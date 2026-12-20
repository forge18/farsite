//! Bridge routing daemon IPC commands to real Chromium (`farsite-cdp::ChromeTab`)
//! when `--engine chrome` is active, reusing the exact same semantic, paint, and policy crates.

use crate::daemon::LaunchConfig;
use crate::external_bridge::{
    check_open_preconditions, check_tab_capacity, finish_origin_bootstrap, load_optional_storage_state_checked, origin_bootstrap, register_chrome_tab, resolve_open_profile, tab_list_entries,
};
use crate::har::merged_tab_extra_headers;
use crate::mtls_proxy::{MtlsProxyGuard, start_browser_mtls_proxy};
use crate::session_state::Session;
use farsite_cdp::{
    CdpConnection, ChromeLaunchOptions, ChromeProcess, ChromeStorageState, ChromeTab,
};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EmulateConfig, IpcCommand, IpcRequest, IpcResponse, TabOp,
};
use farsite_semantic::SemanticOptions;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;
use tokio::sync::Mutex;

#[derive(Default)]
pub struct ChromeHost {
    process: Option<ChromeProcess>,
    mtls_proxy: Option<MtlsProxyGuard>,
    pub(crate) config: LaunchConfig,
    pub disk_cache_dir: Option<PathBuf>,
}

impl ChromeHost {
    pub(crate) fn new(config: LaunchConfig, disk_cache_dir: Option<PathBuf>) -> Self {
        Self {
            config,
            disk_cache_dir,
            ..Self::default()
        }
    }

    pub async fn connection(
        &mut self,
        session: &mut Session,
        viewport: (u32, u32),
    ) -> Result<CdpConnection, ActionDiagnostic> {
        if let Some(endpoint) = self.config.connect.as_deref() {
            if !self.config.client_certificates.is_empty() {
                return Err(diag_err(
                    DiagnosticCode::InvalidQuery,
                    "--connect cannot be combined with --client-cert",
                ));
            }
            if let Some((saved, connection)) = &session.chrome_external
                && saved == endpoint
                && connection
                        .send_with_timeout(
                            None,
                            "Browser.getVersion",
                            json!({}),
                            Duration::from_secs(1)
                        )
                        .await.is_ok()
            {
                return Ok(connection.clone());
            }
            let connection = farsite_cdp::connect_cdp_endpoint(endpoint)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            session.chrome_external = Some((endpoint.to_owned(), connection.clone()));
            return Ok(connection);
        }
        session.chrome_external = None;
        if let Some(proc) = &mut self.process
            && (proc.has_exited()
                || proc
                    .cdp()
                    .send_with_timeout(
                        None,
                        "Browser.getVersion",
                        json!({}),
                        Duration::from_secs(1),
                    )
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
            let launch_opts = ChromeLaunchOptions {
                headed: config.headed,
                viewport,
                extensions: config
                    .extensions
                    .iter()
                    .map(|p| farsite_proto::normalize_os_path(p))
                    .collect(),
                fake_audio: config
                    .fake_audio
                    .as_deref()
                    .map(farsite_proto::normalize_os_path),
                fake_video: config
                    .fake_video
                    .as_deref()
                    .map(farsite_proto::normalize_os_path),
                disk_cache_dir: self
                    .disk_cache_dir
                    .clone()
                    .or_else(|| ChromeLaunchOptions::default().disk_cache_dir),
                proxy_server: config.proxy.clone().or_else(|| {
                    self.mtls_proxy.as_ref().map(|guard| guard.proxy_url().to_string())
                }),
                proxy_bypass: config.proxy_bypass.clone(),
                ignore_https_errors: config.ignore_https_errors,
                profile_dir: config.profile_dir.clone(),
                ..ChromeLaunchOptions::default()
            };
            self.process = Some(
                ChromeProcess::launch(launch_opts)
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?,
            );
        }
        Ok(self
            .process
            .as_ref()
            .expect("chrome launched")
            .cdp()
            .clone())
    }

    pub fn has_persistent_profile(&self) -> bool {
        self.config.profile_dir.is_some()
    }

    pub fn has_extensions(&self) -> bool {
        !self.config.extensions.is_empty()
    }

    pub fn current_cdp(&self, session: &Session) -> Option<CdpConnection> {
        session
            .active_chrome_tab
            .and_then(|id| session.chrome_tabs.get(&id))
            .map(ChromeTab::cdp_connection)
            .or_else(|| {
                session
                    .chrome_external
                    .as_ref()
                    .map(|(_, connection)| connection.clone())
            })
            .or_else(|| self.process.as_ref().map(|p| p.cdp().clone()))
    }

    pub async fn extension_targets(&self) -> Vec<serde_json::Value> {
        match &self.process {
            Some(p) => p.extension_targets().await,
            None => Vec::new(),
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().and_then(ChromeProcess::pid)
    }

    pub fn user_data_dir(&self) -> Option<String> {
        if self.has_persistent_profile() {
            return None;
        }
        self.process
            .as_ref()
            .map(|p| p.user_data_dir().display().to_string())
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

pub async fn handle_chrome_request(
    host: &Mutex<ChromeHost>,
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
            let (resolved_profile, open_viewport, has_device_override) =
                resolve_open_profile(&req.options, default_viewport);
            let cdp = match host.lock().await.connection(session, open_viewport).await {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let mut initial_storage = match load_optional_storage_state_checked(req.options.state_path.as_deref()) {
                Ok(state) => state,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            let needs_emulation = has_device_override || !req.options.grant_permissions.is_empty();
            let mut emulation = if has_device_override { resolved_profile.to_emulate_config() } else { EmulateConfig::default() };
            emulation.grant_permissions = req.options.grant_permissions.clone();
            if needs_emulation
                && let Some(storage) = initial_storage.as_mut()
                && storage.origin.is_empty() {
                storage.origin = farsite_runtime::url_origin(&url);
            }
            let tab_id = session.alloc_tab_id();
            let use_default_ctx = {
                let h = host.lock().await;
                session.chrome_external.is_some() || h.has_persistent_profile() || h.has_extensions()
            };
            let extra_headers = merged_tab_extra_headers(&session.net, &url);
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
            match ChromeTab::open_with_options(
                cdp,
                tab_id,
                initial_url,
                open_viewport,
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
                            let mut config = emulation.clone();
                            if !config.grant_permissions.is_empty() {
                                let origin = url::Url::parse(&url).ok().filter(|u| matches!(u.scheme(), "http" | "https"))
                                    .map(|u| u.origin().ascii_serialization())
                                    .ok_or_else(|| farsite_cdp::CdpError::Launch("permission grants require an HTTP(S) destination".into()))?;
                                let mut params = json!({"origin":origin,"permissions":config.grant_permissions});
                                if !tab.browser_context_id().is_empty() {
                                    params["browserContextId"] = json!(tab.browser_context_id());
                                }
                                tab.cdp_connection().send(None, "Browser.grantPermissions", params).await?;
                                config.grant_permissions.clear();
                            }
                            tab.emulate(&config).await?;
                            if let Some((bootstrap_url, _)) = &bootstrap {
                                finish_origin_bootstrap(
                                    crate::engine_tab::EngineTab::Chrome(&mut tab), bootstrap_url, &session.net,
                                ).await.map_err(|d| farsite_cdp::CdpError::Launch(d.message))?;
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
                        && sem_opts != SemanticOptions::default()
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
                            &mut crate::engine_tab::EngineTab::Chrome(&mut tab),
                            settle_timeout,
                            sem_opts,
                        )
                        .await;
                    }
                    let map = tab.graph().region_map();
                    register_chrome_tab(session, tab_id, tab, false);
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
                "chrome",
                session.active_chrome_tab,
                session.chrome_tabs.values().map(|t| {
                    (
                        t.id,
                        t.url().to_string(),
                        t.title().to_string(),
                        t.generation(),
                        t.attached,
                    )
                }),
            );
            let ext_targets = host.lock().await.extension_targets().await;
            IpcResponse::Json {
                value: json!({
                    "session": session.id,
                    "tabs": tabs,
                    "extension_targets": ext_targets,
                }),
            }
        }
        IpcCommand::Tab { op } => match op {
            TabOp::List => {
                let active = session.active_chrome_tab;
                let tabs: Vec<serde_json::Value> = session
                    .chrome_tabs
                    .values()
                    .map(|t| {
                        json!({
                            "id": t.id,
                            "engine": "chrome",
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
                let cdp = match host
                    .lock()
                    .await
                    .connection(session, default_viewport)
                    .await
                {
                    Ok(c) => c,
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                };
                let tab_id = session.alloc_tab_id();
                let use_default_ctx =
                    session.chrome_external.is_some() || host.lock().await.has_persistent_profile();
                let extra_headers = merged_tab_extra_headers(&session.net, &target_url);
                match ChromeTab::open_with_options(
                    cdp,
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
                        register_chrome_tab(session, tab_id, tab, false);
                        IpcResponse::Json {
                            value: json!({
                                "tab_id": tab_id,
                                "engine": "chrome",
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
                if session.chrome_tabs.contains_key(&tab) {
                    let activated = session.activate_tab(farsite_proto::EngineKind::Chrome, tab);
                    debug_assert!(activated);
                    let t = &session.chrome_tabs[&tab];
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
                            format!("Chrome tab {tab} not found"),
                        ),
                    }
                }
            }
            TabOp::Close { tab } => {
                let target_id = tab.or(session.active_chrome_tab);
                let Some(tid) = target_id else {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, "no active Chrome tab"),
                    };
                };
                let Some(removed) = session.chrome_tabs.remove(&tid) else {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::Detached,
                            format!("Chrome tab {tid} not found"),
                        ),
                    };
                };
                session.borrowed_chrome_tabs.remove(&tid);
                removed.close().await;
                session.masked_tabs.remove(&tid);
                if session.active_chrome_tab == Some(tid) {
                    session.active_chrome_tab = session.chrome_tabs.keys().next_back().copied();
                }
                IpcResponse::Json {
                    value: json!({
                        "closed_tab": tid,
                        "active_tab": session.active_chrome_tab,
                        "remaining_tabs": session.chrome_tabs.len(),
                    }),
                }
            }
        },
        IpcCommand::StorageStateLoad { path } => {
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
            }
            let st: ChromeStorageState = match load_optional_storage_state_checked(Some(&path)) {
                Ok(Some(v)) => v,
                Ok(None) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, "missing storage state") },
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            let url = active_chrome_ref(session)
                .map(|t| t.url().to_string())
                .unwrap_or_else(|_| "about:blank".into());
            let cdp = match host
                .lock()
                .await
                .connection(session, default_viewport)
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tab_id = session.alloc_tab_id();
            let use_default_ctx = {
                let h = host.lock().await;
                session.chrome_external.is_some() || h.has_persistent_profile() || h.has_extensions()
            };
            let extra_headers = merged_tab_extra_headers(&session.net, &url);
            match ChromeTab::open_with_options(
                cdp,
                tab_id,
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
                    register_chrome_tab(session, tab_id, tab, false);
                    IpcResponse::Text {
                        content: format!("loaded Chrome storage state from {path}"),
                    }
                }
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            }
        }
        IpcCommand::Checkpoint { name } => match active_chrome_ref(session) {
            Ok(tab) => match tab.capture_checkpoint(name.clone()).await {
                Ok(cp) => {
                    let url = cp.url.clone();
                    session.chrome_checkpoints.insert(name.clone(), cp);
                    IpcResponse::Json {
                        value: json!({ "checkpoint": name, "url": url, "engine": "chrome" }),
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
            let Some(cp) = session.chrome_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Chrome checkpoint '{name}' not found"),
                    ),
                };
            };
            let cdp = match host
                .lock()
                .await
                .connection(session, default_viewport)
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let new_id = session.alloc_tab_id();
            let use_default_ctx = {
                let h = host.lock().await;
                session.chrome_external.is_some() || h.has_persistent_profile() || h.has_extensions()
            };
            let extra_headers = merged_tab_extra_headers(&session.net, &cp.url);
            match ChromeTab::fork_from_checkpoint_with_options(
                cdp,
                new_id,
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
                    register_chrome_tab(session, new_id, tab, false);
                    IpcResponse::Json {
                        value: json!({
                            "forked_from": name,
                            "tab_id": new_id,
                            "url": map.url,
                            "regions": map.regions.len(),
                            "engine": "chrome",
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
            let Some(cp) = session.chrome_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Chrome checkpoint '{name}' not found"),
                    ),
                };
            };
            let cdp = match host
                .lock()
                .await
                .connection(session, default_viewport)
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let new_id = session.alloc_tab_id();
            let use_default_ctx = {
                let h = host.lock().await;
                session.chrome_external.is_some() || h.has_persistent_profile() || h.has_extensions()
            };
            let extra_headers = merged_tab_extra_headers(&session.net, &cp.url);
            match ChromeTab::fork_from_checkpoint_with_options(
                cdp,
                new_id,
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
                    register_chrome_tab(session, new_id, tab, false);
                    IpcResponse::Map(map)
                }
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            }
        }
        IpcCommand::Targets => {
            let list_res = if let Some(endpoint) = req.options.connect.as_deref() {
                farsite_cdp::list_cdp_targets(endpoint).await
            } else if let Some(cdp) = host.lock().await.current_cdp(session) {
                farsite_cdp::list_cdp_targets_via_cdp(&cdp).await
            } else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        "no active CDP browser; pass `--connect http://127.0.0.1:9222` (or `ws://...`) or open a Chrome tab first",
                    ),
                };
            };
            match list_res {
                Ok(targets) => IpcResponse::Json {
                    value: json!({ "count": targets.len(), "targets": targets }),
                },
                Err(e) => IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                },
            }
        }
        IpcCommand::AttachTarget { target, url_match } => {
            let cdp = if req.options.connect.is_some() {
                match host
                    .lock()
                    .await
                    .connection(session, default_viewport)
                    .await
                {
                    Ok(c) => c,
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                }
            } else if let Some(c) = host.lock().await.current_cdp(session) {
                c
            } else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        "no active CDP endpoint; pass `--connect http://127.0.0.1:9222` (or `ws://...`)",
                    ),
                };
            };
            let targets = if let Some(endpoint) = req.options.connect.as_deref() {
                farsite_cdp::list_cdp_targets(endpoint).await
            } else {
                farsite_cdp::list_cdp_targets_via_cdp(&cdp).await
            };
            let targets = match targets {
                Ok(t) => t,
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                    };
                }
            };
            let picked = if let Some(ref tid) = target {
                targets
                    .iter()
                    .find(|t| t.id == *tid || t.id.starts_with(tid.as_str()))
            } else if let Some(ref pat) = url_match {
                let low = pat.to_ascii_lowercase();
                targets.iter().find(|t| {
                    t.url.to_ascii_lowercase().contains(&low)
                        || t.title.to_ascii_lowercase().contains(&low)
                })
            } else {
                targets
                    .iter()
                    .find(|t| matches!(t.target_type.as_str(), "page" | "webview" | "app"))
                    .or_else(|| targets.first())
            };
            let Some(chosen) = picked else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        "no matching CDP target found; run `farsite targets --connect <url>` to list open windows/webviews",
                    ),
                };
            };
            let tab_id = session.alloc_tab_id();
            match ChromeTab::attach_existing_target(
                cdp,
                tab_id,
                String::new(),
                chosen.id.clone(),
                default_viewport,
                true,
                session.net.policy(),
                session.net.mocks(),
            )
            .await
            {
                Ok(mut tab) => {
                    let extra_headers = merged_tab_extra_headers(&session.net, &chosen.url);
                    if !extra_headers.is_empty() {
                        let _ = tab.set_extra_headers(&extra_headers).await;
                    }
                    let _ = tab.refresh_snapshot(sem_opts).await;
                    let map = tab.graph().region_map();
                    register_chrome_tab(session, tab_id, tab, true);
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
                format!("command {other:?} is not supported on `--engine chrome` yet"),
            ),
        },
    }
}

fn active_chrome_ref(session: &Session) -> Result<&ChromeTab, ActionDiagnostic> {
    let tid = session.active_chrome_tab.ok_or_else(|| {
        diag_err(
            DiagnosticCode::Detached,
            "no open Chrome tab in session; run `farsite --engine chrome open <url>` first",
        )
    })?;
    session.chrome_tabs.get(&tid).ok_or_else(|| {
        diag_err(
            DiagnosticCode::Detached,
            format!("Chrome tab {tid} not found"),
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

#[cfg(test)]
mod fork_capacity_tests {
    use super::*;

    #[tokio::test]
    async fn fork_rejects_at_capacity_before_checkpoint_lookup_for_each_engine() {
        let mut session = Session::new("fork-capacity-test".into()).unwrap();
        let request = || IpcRequest {
            command: IpcCommand::Fork { name: "missing".into() },
            options: Default::default(),
        };
        let chrome = handle_chrome_request(&Mutex::new(ChromeHost::default()), &mut session,
            request(), (1280, 720), Duration::from_secs(1), 0).await;
        assert!(matches!(chrome, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::BlockedByGuardrail));
        let firefox = crate::firefox_bridge::handle_firefox_request(
            &Mutex::new(crate::firefox_bridge::FirefoxHost::default()), &mut session,
            request(), (1280, 720), Duration::from_secs(1), 0).await;
        assert!(matches!(firefox, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::BlockedByGuardrail));
        let webkit = crate::webkit_bridge::handle_webkit_request(
            &mut crate::webkit_bridge::WebKitHost::default(), &mut session,
            request(), (1280, 720), Duration::from_secs(1), 0).await;
        assert!(matches!(webkit, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::BlockedByGuardrail));
    }
}
