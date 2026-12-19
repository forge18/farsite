//! Bridge routing daemon IPC commands to real Firefox (`farsite-bidi::FirefoxTab`)
//! when `--engine firefox` is active, reusing the exact same semantic, paint, and policy crates.

use crate::external_bridge::{
    apply_session_policy_and_transport, check_open_preconditions, load_optional_storage_state,
    resolve_open_profile, tab_list_entries,
};
use crate::har::merged_tab_extra_headers;
use crate::session_state::Session;
use farsite_bidi::{
    BidiConnection, FirefoxLaunchOptions, FirefoxProcess, FirefoxStorageState, FirefoxTab,
};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EmulateConfig, IpcCommand, IpcRequest, IpcResponse, TabOp,
};
use farsite_semantic::SemanticOptions;
use serde_json::json;
use std::path::PathBuf;
use std::time::Duration;

#[derive(Default)]
pub struct FirefoxHost {
    process: Option<FirefoxProcess>,
    external_bidi: Option<BidiConnection>,
    external_endpoint: Option<String>,
    headed: bool,
    fake_audio: bool,
    proxy_server: Option<String>,
    proxy_bypass: Vec<String>,
    ignore_https_errors: bool,
    profile_dir: Option<PathBuf>,
}

impl FirefoxHost {
    #[allow(clippy::too_many_arguments)]
    pub async fn connect_or_launch(
        &mut self,
        connect: Option<&str>,
        profile_dir: Option<&str>,
        viewport: (u32, u32),
        headed: bool,
        fake_audio: bool,
        proxy_server: Option<&str>,
        proxy_bypass: &[String],
        ignore_https_errors: bool,
    ) -> Result<BidiConnection, ActionDiagnostic> {
        if let Some(endpoint) = connect {
            if self.external_endpoint.as_deref() == Some(endpoint)
                && let Some(ref bidi) = self.external_bidi
            {
                return Ok(bidi.clone());
            }
            let bidi = BidiConnection::connect(endpoint)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            self.external_bidi = Some(bidi.clone());
            self.external_endpoint = Some(endpoint.to_string());
            return Ok(bidi);
        }
        if let Some(ref bidi) = self.external_bidi {
            return Ok(bidi.clone());
        }
        self.get_or_launch_with_profile(
            profile_dir,
            viewport,
            headed,
            fake_audio,
            proxy_server,
            proxy_bypass,
            ignore_https_errors,
        )
        .await
    }

    pub fn detach_external(&mut self) -> bool {
        let had = self.external_bidi.take().is_some();
        self.external_endpoint = None;
        had
    }

    pub fn is_external(&self) -> bool {
        self.external_bidi.is_some()
    }
    #[allow(clippy::too_many_arguments)]
    pub async fn get_or_launch(
        &mut self,
        viewport: (u32, u32),
        headed: bool,
        fake_audio: bool,
        proxy_server: Option<&str>,
        proxy_bypass: &[String],
        ignore_https_errors: bool,
    ) -> Result<BidiConnection, ActionDiagnostic> {
        self.get_or_launch_with_profile(
            None,
            viewport,
            headed,
            fake_audio,
            proxy_server,
            proxy_bypass,
            ignore_https_errors,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn get_or_launch_with_profile(
        &mut self,
        profile_dir: Option<&str>,
        viewport: (u32, u32),
        headed: bool,
        fake_audio: bool,
        proxy_server: Option<&str>,
        proxy_bypass: &[String],
        ignore_https_errors: bool,
    ) -> Result<BidiConnection, ActionDiagnostic> {
        let norm_profile = profile_dir.map(farsite_proto::normalize_os_path);
        let proxy_changed = proxy_server.is_some() && proxy_server != self.proxy_server.as_deref();
        let tls_changed = ignore_https_errors && !self.ignore_https_errors;
        let profile_changed = norm_profile.is_some() && norm_profile != self.profile_dir;
        if self.process.is_none()
            || (headed && !self.headed)
            || (fake_audio && !self.fake_audio)
            || proxy_changed
            || tls_changed
            || profile_changed
        {
            if let Some(old) = self.process.take() {
                old.close().await;
            }
            let proc = FirefoxProcess::launch(FirefoxLaunchOptions {
                headed,
                viewport,
                fake_audio,
                proxy_server: proxy_server.map(ToString::to_string),
                proxy_bypass: proxy_bypass.to_vec(),
                ignore_https_errors,
                profile_dir: norm_profile.clone(),
                ..FirefoxLaunchOptions::default()
            })
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            self.headed = headed;
            self.fake_audio = fake_audio;
            self.proxy_server = proxy_server.map(ToString::to_string);
            self.proxy_bypass = proxy_bypass.to_vec();
            self.ignore_https_errors = ignore_https_errors;
            self.profile_dir = norm_profile;
            self.process = Some(proc);
        }
        Ok(self.process.as_ref().expect("firefox launched").bidi().clone())
    }

    pub fn has_persistent_profile(&self) -> bool {
        self.profile_dir.is_some()
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().and_then(FirefoxProcess::pid)
    }

    pub fn profile_dir(&self) -> Option<String> {
        self.process
            .as_ref()
            .map(|p| p.profile_dir().display().to_string())
    }

    pub fn is_running(&self) -> bool {
        self.process.is_some() || self.external_bidi.is_some()
    }

    pub async fn shutdown(&mut self) -> bool {
        let had_ext = self.detach_external();
        if let Some(proc) = self.process.take() {
            proc.close().await;
            self.headed = false;
            self.fake_audio = false;
            self.profile_dir = None;
            return true;
        }
        had_ext
    }
}

pub async fn handle_firefox_request(
    host: &mut FirefoxHost,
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

    match apply_session_policy_and_transport(session, &req.options) {
        Ok(Some(pol)) => {
            if let Some(tid) = session.active_firefox_tab
                && let Some(tab) = session.firefox_tabs.get(&tid)
            {
                let _ = tab.set_http_policy(pol).await;
            }
        }
        Ok(None) => {}
        Err(d) => return IpcResponse::Error { diagnostic: d },
    }

    match req.command {
        IpcCommand::Open { url, headed } => {
            if let Err(d) = check_open_preconditions(session, max_tabs, &url) {
                return IpcResponse::Error { diagnostic: d };
            }
            let (resolved, open_vp, has_override) =
                resolve_open_profile(&req.options, default_viewport);
            let bidi = match host
                .connect_or_launch(
                    req.options.connect.as_deref(),
                    req.options.profile_dir.as_deref(),
                    open_vp,
                    headed,
                    req.options.fake_audio.is_some(),
                    req.options.proxy.as_deref(),
                    &req.options.proxy_bypass,
                    req.options.ignore_https_errors,
                )
                .await
            {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let initial_storage: Option<FirefoxStorageState> =
                load_optional_storage_state(req.options.state_path.as_deref());
            let tab_id = session.alloc_tab_id();
            let extra_headers = merged_tab_extra_headers(&session.net, &req.options);
            match FirefoxTab::open_with_options(
                bidi,
                tab_id,
                &url,
                open_vp,
                headed,
                session.net.policy(),
                session.net.mocks(),
                initial_storage.as_ref(),
                host.is_external() || host.has_persistent_profile(),
                &session.init_scripts,
                &extra_headers,
            )
            .await
            {
                Ok(mut tab) => {
                    if has_override {
                        let mut emu = resolved.to_emulate_config();
                        if !req.options.grant_permissions.is_empty() {
                            emu.grant_permissions = req.options.grant_permissions.clone();
                        }
                        let _ = tab.emulate(&emu).await;
                        let _ = tab.refresh_snapshot(sem_opts).await;
                    } else if !req.options.grant_permissions.is_empty() {
                        let _ = tab
                            .emulate(&EmulateConfig {
                                grant_permissions: req.options.grant_permissions.clone(),
                                ..EmulateConfig::default()
                            })
                            .await;
                    } else if sem_opts.mask_untrusted {
                        let _ = tab.refresh_snapshot(sem_opts).await;
                    }
                    if req.options.clear_overlays {
                        crate::widgets::clear_blocking_overlays(
                            &mut crate::engine_tab::EngineTab::Firefox(&mut tab),
                            settle_timeout,
                            sem_opts,
                            farsite_paint::PaintBackend::Cpu,
                        )
                        .await;
                    }
                    let map = tab.graph().region_map();
                    session.firefox_tabs.insert(tab_id, tab);
                    session.active_firefox_tab = Some(tab_id);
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
                session
                    .firefox_tabs
                    .values()
                    .map(|t| (t.id, t.url().to_string(), t.title().to_string(), t.generation(), t.attached)),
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
                let bidi = match host
                    .get_or_launch(
                        default_viewport,
                        false,
                        req.options.fake_audio.is_some(),
                        req.options.proxy.as_deref(),
                        &req.options.proxy_bypass,
                        req.options.ignore_https_errors,
                    )
                    .await
                {
                    Ok(b) => b,
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                };
                let tab_id = session.alloc_tab_id();
                let extra_headers = merged_tab_extra_headers(&session.net, &req.options);
                match FirefoxTab::open_with_options(
                    bidi,
                    tab_id,
                    &target_url,
                    default_viewport,
                    false,
                    session.net.policy(),
                    session.net.mocks(),
                    None,
                    host.is_external() || host.has_persistent_profile(),
                    &session.init_scripts,
                    &extra_headers,
                )
                .await
                {
                    Ok(tab) => {
                        let map = tab.graph().region_map();
                        session.firefox_tabs.insert(tab_id, tab);
                        session.active_firefox_tab = Some(tab_id);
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
                if let Some(t) = session.firefox_tabs.get(&tab) {
                    session.active_firefox_tab = Some(tab);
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
            let raw = match std::fs::read_to_string(&path) {
                Ok(s) => s,
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                    };
                }
            };
            let st: FirefoxStorageState = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => {
                    return IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                    };
                }
            };
            let url = active_ff_ref(session)
                .map(|t| t.url().to_string())
                .unwrap_or_else(|_| "about:blank".into());
            let bidi = match host
                .get_or_launch(default_viewport, false, false, None, &[], false)
                .await
            {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let use_default_ctx = host.is_external() || host.has_persistent_profile();
            let extra_headers = merged_tab_extra_headers(&session.net, &req.options);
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
                    session.firefox_tabs.insert(tid, tab);
                    session.active_firefox_tab = Some(tid);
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
            let Some(cp) = session.firefox_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Firefox checkpoint '{name}' not found"),
                    ),
                };
            };
            let bidi = match host
                .get_or_launch(default_viewport, false, false, None, &[], false)
                .await
            {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let use_default_ctx = host.is_external() || host.has_persistent_profile();
            let extra_headers = merged_tab_extra_headers(&session.net, &req.options);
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
                    session.firefox_tabs.insert(tid, tab);
                    session.active_firefox_tab = Some(tid);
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
            let Some(cp) = session.firefox_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::Detached,
                        format!("Firefox checkpoint '{name}' not found"),
                    ),
                };
            };
            let bidi = match host
                .get_or_launch(default_viewport, false, false, None, &[], false)
                .await
            {
                Ok(b) => b,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let use_default_ctx = host.is_external() || host.has_persistent_profile();
            let extra_headers = merged_tab_extra_headers(&session.net, &req.options);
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
                    session.firefox_tabs.insert(tid, tab);
                    session.active_firefox_tab = Some(tid);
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
    session
        .firefox_tabs
        .get(&tid)
        .ok_or_else(|| diag_err(DiagnosticCode::Detached, format!("Firefox tab {tid} not found")))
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
