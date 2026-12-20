//! Bridge routing daemon IPC commands to real Chromium (`farsite-cdp::ChromeTab`)
//! when `--engine chrome` is active, reusing the exact same semantic, paint, and policy crates.

use crate::external_bridge::{
    check_open_preconditions, load_optional_storage_state, resolve_open_profile, tab_list_entries,
};
use crate::har::merged_tab_extra_headers;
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

#[derive(Default)]
pub struct ChromeHost {
    process: Option<ChromeProcess>,
    headed: bool,
    extensions: Vec<String>,
    fake_audio: Option<String>,
    proxy_server: Option<String>,
    proxy_bypass: Vec<String>,
    ignore_https_errors: bool,
    profile_dir: Option<PathBuf>,
    pub disk_cache_dir: Option<PathBuf>,
}

impl ChromeHost {
    #[allow(clippy::too_many_arguments)]
    pub async fn connect_or_launch(
        &mut self,
        session: &mut Session,
        connect: Option<&str>,
        profile_dir: Option<&str>,
        viewport: (u32, u32),
        headed: bool,
        extensions: &[String],
        fake_audio: Option<&str>,
        proxy_server: Option<&str>,
        proxy_bypass: &[String],
        ignore_https_errors: bool,
    ) -> Result<CdpConnection, ActionDiagnostic> {
        if let Some(endpoint) = connect {
            if let Some((saved, cdp)) = &session.chrome_external
                && saved == endpoint
            {
                return Ok(cdp.clone());
            }
            let cdp = farsite_cdp::connect_cdp_endpoint(endpoint)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            session.chrome_external = Some((endpoint.to_string(), cdp.clone()));
            return Ok(cdp);
        }
        if let Some((_, cdp)) = &session.chrome_external {
            return Ok(cdp.clone());
        }
        self.get_or_launch_with_profile(
            profile_dir,
            viewport,
            headed,
            extensions,
            fake_audio,
            proxy_server,
            proxy_bypass,
            ignore_https_errors,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_or_launch(
        &mut self,
        session: &Session,
        viewport: (u32, u32),
        headed: bool,
        extensions: &[String],
        fake_audio: Option<&str>,
        proxy_server: Option<&str>,
        proxy_bypass: &[String],
        ignore_https_errors: bool,
    ) -> Result<CdpConnection, ActionDiagnostic> {
        if let Some((_, cdp)) = &session.chrome_external {
            return Ok(cdp.clone());
        }
        self.get_or_launch_with_profile(
            None,
            viewport,
            headed,
            extensions,
            fake_audio,
            proxy_server,
            proxy_bypass,
            ignore_https_errors,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn get_or_launch_with_profile(
        &mut self,
        profile_dir: Option<&str>,
        viewport: (u32, u32),
        headed: bool,
        extensions: &[String],
        fake_audio: Option<&str>,
        proxy_server: Option<&str>,
        proxy_bypass: &[String],
        ignore_https_errors: bool,
    ) -> Result<CdpConnection, ActionDiagnostic> {
        let norm_profile = profile_dir.map(farsite_proto::normalize_os_path);
        let ext_changed = !extensions.is_empty() && extensions != self.extensions.as_slice();
        let audio_changed = fake_audio.is_some() && fake_audio != self.fake_audio.as_deref();
        let proxy_changed = proxy_server.is_some() && proxy_server != self.proxy_server.as_deref();
        let tls_changed = ignore_https_errors && !self.ignore_https_errors;
        let profile_changed = norm_profile.is_some() && norm_profile != self.profile_dir;
        if self.process.is_none()
            || (headed && !self.headed)
            || ext_changed
            || audio_changed
            || proxy_changed
            || tls_changed
            || profile_changed
        {
            if let Some(old) = self.process.take() {
                old.close().await;
            }
            let ext_paths: Vec<PathBuf> = extensions
                .iter()
                .map(|p| farsite_proto::normalize_os_path(p))
                .collect();
            let mut launch_opts = ChromeLaunchOptions {
                headed,
                viewport,
                extensions: ext_paths,
                fake_audio: fake_audio.map(farsite_proto::normalize_os_path),
                proxy_server: proxy_server.map(ToString::to_string),
                proxy_bypass: proxy_bypass.to_vec(),
                ignore_https_errors,
                profile_dir: norm_profile.clone(),
                ..ChromeLaunchOptions::default()
            };
            if let Some(ref custom_cache) = self.disk_cache_dir {
                launch_opts.disk_cache_dir = Some(custom_cache.clone());
            }
            let proc = ChromeProcess::launch(launch_opts)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            self.headed = headed;
            self.extensions = extensions.to_vec();
            self.fake_audio = fake_audio.map(ToString::to_string);
            self.proxy_server = proxy_server.map(ToString::to_string);
            self.proxy_bypass = proxy_bypass.to_vec();
            self.ignore_https_errors = ignore_https_errors;
            self.profile_dir = norm_profile;
            self.process = Some(proc);
        }
        Ok(self.process.as_ref().expect("chrome launched").cdp().clone())
    }

    pub fn current_cdp(&self, session: &Session) -> Option<CdpConnection> {
        session
            .chrome_external
            .as_ref()
            .map(|(_, cdp)| cdp.clone())
            .or_else(|| self.process.as_ref().map(|p| p.cdp().clone()))
    }

    pub fn has_persistent_profile(&self) -> bool {
        self.profile_dir.is_some()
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
        self.process
            .as_ref()
            .map(|p| p.user_data_dir().display().to_string())
    }

    pub fn is_running(&self) -> bool {
        self.process.is_some()
    }

    pub async fn shutdown(&mut self) -> bool {
        if let Some(proc) = self.process.take() {
            proc.close().await;
            self.headed = false;
            self.profile_dir = None;
            return true;
        }
        false
    }
}

pub async fn handle_chrome_request(
    host: &mut ChromeHost,
    session: &mut Session,
    req: IpcRequest,
    default_viewport: (u32, u32),
    settle_timeout: Duration,
    max_tabs: usize,
) -> IpcResponse {
    let sem_opts = SemanticOptions {
        mask_untrusted: req.options.mask_untrusted,
        scope_active_modal: false,
        collapse_repeating: false,
    };

    match req.command {
        IpcCommand::Open { url, headed } => {
            if let Err(d) = check_open_preconditions(session, max_tabs, &url) {
                return IpcResponse::Error { diagnostic: d };
            }
            let (resolved_profile, open_viewport, has_device_override) =
                resolve_open_profile(&req.options, default_viewport);
            let cdp = match host
                .connect_or_launch(
                    session,
                    req.options.connect.as_deref(),
                    req.options.profile_dir.as_deref(),
                    open_viewport,
                    headed,
                    &req.options.extensions,
                    req.options.fake_audio.as_deref(),
                    req.options.proxy.as_deref(),
                    &req.options.proxy_bypass,
                    req.options.ignore_https_errors,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let initial_storage: Option<ChromeStorageState> =
                load_optional_storage_state(req.options.state_path.as_deref());
            let tab_id = session.alloc_tab_id();
            let pol = session.net.policy();
            let use_default_ctx =
                session.chrome_external.is_some() || host.has_persistent_profile();
            let extra_headers = merged_tab_extra_headers(&session.net, &url);
            match ChromeTab::open_with_options(
                cdp,
                tab_id,
                &url,
                open_viewport,
                headed,
                pol,
                session.net.mocks(),
                initial_storage.as_ref(),
                use_default_ctx,
                &session.init_scripts,
                &extra_headers,
            )
            .await
            {
                Ok(mut tab) => {
                    if has_device_override {
                        let mut emu = resolved_profile.to_emulate_config();
                        if !req.options.grant_permissions.is_empty() {
                            emu.grant_permissions = req.options.grant_permissions.clone();
                        }
                        let needs_reload =
                            emu.has_touch == Some(true) || emu.is_mobile == Some(true);
                        let _ = tab.emulate(&emu).await;
                        if needs_reload {
                            let _ = tab.reload(settle_timeout, sem_opts).await;
                        } else {
                            let _ = tab.refresh_snapshot(sem_opts).await;
                        }
                    } else if !req.options.grant_permissions.is_empty() {
                        let _ = tab
                            .emulate(&EmulateConfig {
                                grant_permissions: req.options.grant_permissions.clone(),
                                ..EmulateConfig::default()
                            })
                            .await;
                    }
                    if sem_opts.mask_untrusted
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
                    if sem_opts.mask_untrusted {
                        session.masked_tabs.insert(tab_id);
                    }
                    session.chrome_tabs.insert(tab_id, tab);
                    session.active_chrome_tab = Some(tab_id);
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
                session
                    .chrome_tabs
                    .values()
                    .map(|t| (t.id, t.url().to_string(), t.title().to_string(), t.generation(), t.attached)),
            );
            let ext_targets = host.extension_targets().await;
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
                if session.total_tab_count() >= max_tabs {
                    return IpcResponse::Error {
                        diagnostic: diag_err(
                            DiagnosticCode::BlockedByGuardrail,
                            format!(
                                "session '{}' reached max_tabs_per_session ({max_tabs})",
                                session.id
                            ),
                        ),
                    };
                }
                let target_url = if url.is_empty() {
                    "about:blank".to_string()
                } else {
                    url
                };
                let cdp = match host
                    .get_or_launch(
                        session,
                        default_viewport,
                        false,
                        &req.options.extensions,
                        req.options.fake_audio.as_deref(),
                        req.options.proxy.as_deref(),
                        &req.options.proxy_bypass,
                        req.options.ignore_https_errors,
                    )
                    .await
                {
                    Ok(c) => c,
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                };
                let tab_id = session.alloc_tab_id();
                let use_default_ctx =
                    session.chrome_external.is_some() || host.has_persistent_profile();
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
                        session.chrome_tabs.insert(tab_id, tab);
                        session.active_chrome_tab = Some(tab_id);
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
                if let Some(t) = session.chrome_tabs.get(&tab) {
                    session.active_chrome_tab = Some(tab);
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
                if !session.borrowed_chrome_tabs.remove(&tid) {
                    removed.close().await;
                }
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
            let raw = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                    };
                }
            };
            let st: ChromeStorageState = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                    };
                }
            };
            let url = active_chrome_ref(session)
                .map(|t| t.url().to_string())
                .unwrap_or_else(|_| "about:blank".into());
            let cdp = match host
                .get_or_launch(
                    session,
                    default_viewport,
                    false,
                    &[],
                    None,
                    None,
                    &[],
                    false,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tab_id = session.alloc_tab_id();
            let use_default_ctx =
                session.chrome_external.is_some() || host.has_persistent_profile();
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
                    session.chrome_tabs.insert(tab_id, tab);
                    session.active_chrome_tab = Some(tab_id);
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
            let Some(cp) = session.chrome_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Chrome checkpoint '{name}' not found"),
                    ),
                };
            };
            let cdp = match host
                .get_or_launch(
                    session,
                    default_viewport,
                    false,
                    &[],
                    None,
                    None,
                    &[],
                    false,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let new_id = session.alloc_tab_id();
            let use_default_ctx =
                session.chrome_external.is_some() || host.has_persistent_profile();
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
                    session.chrome_tabs.insert(new_id, tab);
                    session.active_chrome_tab = Some(new_id);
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
            let Some(cp) = session.chrome_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Chrome checkpoint '{name}' not found"),
                    ),
                };
            };
            let cdp = match host
                .get_or_launch(
                    session,
                    default_viewport,
                    false,
                    &[],
                    None,
                    None,
                    &[],
                    false,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let new_id = session.alloc_tab_id();
            let use_default_ctx =
                session.chrome_external.is_some() || host.has_persistent_profile();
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
                    session.chrome_tabs.insert(new_id, tab);
                    session.active_chrome_tab = Some(new_id);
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
            } else if let Some(cdp) = host.current_cdp(session) {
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
            let cdp = if let Some(endpoint) = req.options.connect.as_deref() {
                match host
                    .connect_or_launch(
                        session,
                        Some(endpoint),
                        req.options.profile_dir.as_deref(),
                        default_viewport,
                        false,
                        &[],
                        None,
                        None,
                        &[],
                        req.options.ignore_https_errors,
                    )
                    .await
                {
                    Ok(c) => c,
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                }
            } else if let Some(c) = host.current_cdp(session) {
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
                    session.borrowed_chrome_tabs.insert(tab_id);
                    session.chrome_tabs.insert(tab_id, tab);
                    session.active_chrome_tab = Some(tab_id);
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
    session
        .chrome_tabs
        .get(&tid)
        .ok_or_else(|| diag_err(DiagnosticCode::Detached, format!("Chrome tab {tid} not found")))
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
