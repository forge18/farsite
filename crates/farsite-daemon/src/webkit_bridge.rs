//! Bridge routing daemon IPC commands to real WebKit / Safari (`farsite-webkit::WebKitTab`)
//! when `--engine webkit` is active, reusing the exact same semantic, paint, and guardrail crates.

use crate::external_bridge::{
    check_open_preconditions, load_optional_storage_state, resolve_open_profile, tab_list_entries,
};
use crate::session_state::Session;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, IpcCommand, IpcRequest, IpcResponse, TabOp,
};
use farsite_semantic::SemanticOptions;
use farsite_webkit::{
    WebDriverClient, WebKitLaunchOptions, WebKitProcess, WebKitStorageState, WebKitTab,
};
use serde_json::json;
use std::time::Duration;

#[derive(Default)]
pub struct WebKitHost {
    process: Option<WebKitProcess>,
    client: Option<WebDriverClient>,
}

impl WebKitHost {
    pub fn is_running(&self) -> bool {
        self.process.is_some()
    }

    pub async fn connect_or_launch(
        &mut self,
        session: &mut Session,
        connect_url: Option<&str>,
        viewport: (u32, u32),
        headed: bool,
        proxy: Option<&str>,
        ignore_https_errors: bool,
    ) -> Result<WebDriverClient, ActionDiagnostic> {
        if let Some(url) = connect_url {
            let client = WebDriverClient::new(url)
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            session.webkit_external = Some((url.to_string(), client.clone()));
            return Ok(client);
        }
        if let Some((_, client)) = &session.webkit_external {
            return Ok(client.clone());
        }
        if let Some(ref c) = self.client {
            let isolated = c.isolated();
            session.webkit_external = Some((isolated.base_url().to_string(), isolated.clone()));
            return Ok(isolated);
        }
        let proc = WebKitProcess::launch(WebKitLaunchOptions {
            viewport,
            headed,
            proxy: proxy.map(ToString::to_string),
            ignore_https_errors,
        })
        .await
        .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let client = WebDriverClient::new(proc.base_url())
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        self.process = Some(proc);
        self.client = Some(client.clone());
        let isolated = client.isolated();
        session.webkit_external = Some((isolated.base_url().to_string(), isolated.clone()));
        Ok(isolated)
    }

    pub fn shutdown(&mut self) {
        self.client = None;
        self.process = None;
    }
}

pub async fn handle_webkit_request(
    host: &mut WebKitHost,
    session: &mut Session,
    req: IpcRequest,
    default_viewport: (u32, u32),
    _settle_timeout: Duration,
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
            let (resolved, open_vp, _) = resolve_open_profile(&req.options, default_viewport);
            let client = match host
                .connect_or_launch(
                    session,
                    req.options.connect.as_deref(),
                    open_vp,
                    headed,
                    req.options.proxy.as_deref(),
                    req.options.ignore_https_errors,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            // Scoped HTTP auth remains in NetClient. Integration hook: pass the pinned origin and
            // header to WebKit's origin-aware setter once available; current extra headers are page-scoped.
            let initial_storage: Option<WebKitStorageState> =
                load_optional_storage_state(req.options.state_path.as_deref());
            // Reuse the active WebKit tab in-place when possible (macOS safaridriver allows only
            // one concurrent automation session at a time).
            if initial_storage.is_none()
                && req.options.connect.is_none()
                && let Some(tid) = session.active_webkit_tab
                && let Some(tab) = session.webkit_tabs.get_mut(&tid)
            {
                let extra_headers = session.net.extra_headers();
                let _ = tab.set_extra_headers(extra_headers).await;
                tab.set_http_policy(session.net.policy()).await;
                match tab.navigate_to(&url, sem_opts).await {
                    Ok(_) => {
                        if !req.options.grant_permissions.is_empty()
                            || req.options.device.is_some()
                            || req.options.landscape
                        {
                            let mut emu = resolved.to_emulate_config();
                            if !req.options.grant_permissions.is_empty() {
                                emu.grant_permissions = req.options.grant_permissions.clone();
                            }
                            let _ = tab.emulate(&emu).await;
                            let _ = tab.refresh_snapshot(sem_opts).await;
                        }
                        return IpcResponse::Map(tab.graph().region_map());
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        let code = if msg.contains("HTTP policy") {
                            DiagnosticCode::BlockedByGuardrail
                        } else {
                            DiagnosticCode::Detached
                        };
                        return IpcResponse::Error {
                            diagnostic: diag_err(code, msg),
                        };
                    }
                }
            }
            let tid = session.alloc_tab_id();
            let extra_headers = session.net.extra_headers();
            match WebKitTab::open_with_options(
                client,
                tid,
                &url,
                open_vp,
                headed,
                req.options.ignore_https_errors,
                req.options.proxy.as_deref(),
                session.net.policy(),
                session.net.mocks(),
                initial_storage.as_ref(),
                &session.init_scripts,
                &extra_headers,
            )
            .await
            {
                Ok(mut tab) => {
                    if !req.options.grant_permissions.is_empty()
                        || req.options.device.is_some()
                        || req.options.landscape
                    {
                        let mut emu = resolved.to_emulate_config();
                        if !req.options.grant_permissions.is_empty() {
                            emu.grant_permissions = req.options.grant_permissions.clone();
                        }
                        let _ = tab.emulate(&emu).await;
                    }
                    let _ = tab.refresh_snapshot(sem_opts).await;
                    let map = tab.graph().region_map();
                    if sem_opts.mask_untrusted {
                        session.masked_tabs.insert(tid);
                    }
                    session.webkit_tabs.insert(tid, tab);
                    session.active_webkit_tab = Some(tid);
                    IpcResponse::Map(map)
                }
                Err(e) => {
                    let msg = e.to_string();
                    let code = if msg.contains("HTTP policy") {
                        DiagnosticCode::BlockedByGuardrail
                    } else {
                        DiagnosticCode::Detached
                    };
                    IpcResponse::Error {
                        diagnostic: diag_err(code, msg),
                    }
                }
            }
        }
        IpcCommand::Tabs | IpcCommand::Tab { op: TabOp::List } => {
            let active = session.active_webkit_tab;
            let tabs = tab_list_entries(
                "webkit",
                active,
                session
                    .webkit_tabs
                    .values()
                    .map(|t| (t.id, t.url().to_string(), t.snapshot().title.clone(), t.generation(), t.attached)),
            );
            IpcResponse::Json {
                value: json!({ "session": session.id, "active_tab": active, "tabs": tabs }),
            }
        }
        IpcCommand::Tab { op: TabOp::New { url } } => {
            if let Err(reason) = session.net.policy().check("GET", &url) {
                return IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::BlockedByGuardrail, reason),
                };
            }
            if session.total_tab_count() >= max_tabs {
                return IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        format!("session '{}' reached max_tabs_per_session ({max_tabs})", session.id),
                    ),
                };
            }
            let target_url = if url.is_empty() { "about:blank".to_string() } else { url };
            let client = match host
                .connect_or_launch(
                    session,
                    req.options.connect.as_deref(),
                    default_viewport,
                    false,
                    req.options.proxy.as_deref(),
                    req.options.ignore_https_errors,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let extra_headers = session.net.extra_headers();
            match WebKitTab::open_with_options(
                client,
                tid,
                &target_url,
                default_viewport,
                false,
                req.options.ignore_https_errors,
                req.options.proxy.as_deref(),
                session.net.policy(),
                session.net.mocks(),
                None,
                &session.init_scripts,
                &extra_headers,
            )
            .await
            {
                Ok(tab) => {
                    let map = tab.graph().region_map();
                    session.webkit_tabs.insert(tid, tab);
                    session.active_webkit_tab = Some(tid);
                    IpcResponse::Json {
                        value: json!({
                            "tab_id": tid,
                            "engine": "webkit",
                            "url": map.url,
                            "regions": map.regions.len(),
                        }),
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    let code = if msg.contains("HTTP policy") {
                        DiagnosticCode::BlockedByGuardrail
                    } else {
                        DiagnosticCode::Detached
                    };
                    IpcResponse::Error {
                        diagnostic: diag_err(code, msg),
                    }
                }
            }
        }
        IpcCommand::Tab { op: TabOp::Switch { tab } } => {
            if session.webkit_tabs.contains_key(&tab) {
                session.active_webkit_tab = Some(tab);
                let map = session.webkit_tabs[&tab].graph().region_map();
                IpcResponse::Map(map)
            } else {
                IpcResponse::Error {
                    diagnostic: diag_err(DiagnosticCode::Detached, format!("WebKit tab {tab} not found")),
                }
            }
        }
        IpcCommand::Tab { op: TabOp::Close { tab } } => {
            let tid = tab.or(session.active_webkit_tab);
            if let Some(id) = tid
                && let Some(t) = session.webkit_tabs.remove(&id)
            {
                t.close().await;
                session.masked_tabs.remove(&id);
                if session.active_webkit_tab == Some(id) {
                    session.active_webkit_tab = session.webkit_tabs.keys().next().copied();
                }
                return IpcResponse::Json {
                    value: json!({ "closed_tab": id, "remaining_tabs": session.webkit_tabs.len() }),
                };
            }
            IpcResponse::Error {
                diagnostic: diag_err(DiagnosticCode::Detached, "no matching WebKit tab to close"),
            }
        }
        IpcCommand::StorageStateLoad { path } => {
            let norm = farsite_proto::normalize_os_path(&path);
            let raw = match std::fs::read_to_string(&norm) {
                Ok(r) => r,
                Err(e) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) },
            };
            let st: WebKitStorageState = match serde_json::from_str(&raw) {
                Ok(v) => v,
                Err(e) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) },
            };
            let url = active_wk_ref(session).map(|t| t.url().to_string()).unwrap_or_else(|_| "about:blank".into());
            let client = match host
                .connect_or_launch(
                    session,
                    req.options.connect.as_deref(),
                    default_viewport,
                    false,
                    None,
                    false,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let extra_headers = session.net.extra_headers();
            match WebKitTab::open_with_options(
                client, tid, &url, default_viewport, false, false, None, session.net.policy(),
                session.net.mocks(), Some(&st), &session.init_scripts, &extra_headers,
            ).await {
                Ok(tab) => {
                    session.webkit_tabs.insert(tid, tab);
                    session.active_webkit_tab = Some(tid);
                    IpcResponse::Text { content: format!("loaded WebKit storage state from {path}") }
                }
                Err(e) => IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) },
            }
        }
        IpcCommand::Checkpoint { name } => match active_wk_mut(session) {
            Ok(tab) => match tab.checkpoint(&name).await {
                Ok(cp) => {
                    let url = cp.url.clone();
                    session.webkit_checkpoints.insert(name.clone(), cp);
                    IpcResponse::Json { value: json!({ "checkpoint": name, "url": url, "engine": "webkit" }) }
                }
                Err(e) => IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) },
            },
            Err(d) => IpcResponse::Error { diagnostic: d },
        },
        IpcCommand::Fork { name } => {
            let Some(cp) = session.webkit_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, format!("WebKit checkpoint '{name}' not found")) };
            };
            let client = match host
                .connect_or_launch(
                    session,
                    req.options.connect.as_deref(),
                    default_viewport,
                    false,
                    None,
                    false,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let extra_headers = session.net.extra_headers();
            match WebKitTab::fork_from_checkpoint_with_options(
                client, tid, &cp, session.net.policy(), session.net.mocks(), &session.init_scripts, &extra_headers,
            ).await {
                Ok(tab) => {
                    let map = tab.graph().region_map();
                    session.webkit_tabs.insert(tid, tab);
                    session.active_webkit_tab = Some(tid);
                    IpcResponse::Json { value: json!({ "forked_from": name, "tab_id": tid, "url": map.url, "engine": "webkit" }) }
                }
                Err(e) => IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) },
            }
        }
        IpcCommand::Rewind { name } => {
            let Some(cp) = session.webkit_checkpoints.get(&name).cloned() else {
                return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, format!("WebKit checkpoint '{name}' not found")) };
            };
            if let Some(tid) = session.active_webkit_tab
                && let Some(tab) = session.webkit_tabs.get_mut(&tid)
            {
                return match tab.restore_checkpoint(&cp, sem_opts).await {
                    Ok(_) => IpcResponse::Map(tab.graph().region_map()),
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()),
                    },
                };
            }
            let client = match host
                .connect_or_launch(
                    session,
                    req.options.connect.as_deref(),
                    default_viewport,
                    false,
                    None,
                    false,
                )
                .await
            {
                Ok(c) => c,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let tid = session.alloc_tab_id();
            let extra_headers = session.net.extra_headers();
            match WebKitTab::fork_from_checkpoint_with_options(
                client, tid, &cp, session.net.policy(), session.net.mocks(), &session.init_scripts, &extra_headers,
            ).await {
                Ok(tab) => {
                    let map = tab.graph().region_map();
                    session.webkit_tabs.insert(tid, tab);
                    session.active_webkit_tab = Some(tid);
                    IpcResponse::Map(map)
                }
                Err(e) => IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) },
            }
        }
        other => IpcResponse::Error {
            diagnostic: diag_err(DiagnosticCode::Detached, format!("command {other:?} is not supported on `--engine webkit`")),
        },
    }
}

fn active_wk_ref(session: &Session) -> Result<&WebKitTab, ActionDiagnostic> {
    let tid = session.active_webkit_tab.ok_or_else(|| {
        diag_err(DiagnosticCode::Detached, "no open WebKit tab in session; run `farsite --engine webkit open <url>` first")
    })?;
    session.webkit_tabs.get(&tid).ok_or_else(|| diag_err(DiagnosticCode::Detached, format!("WebKit tab {tid} not found")))
}

fn active_wk_mut(session: &mut Session) -> Result<&mut WebKitTab, ActionDiagnostic> {
    let tid = session.active_webkit_tab.ok_or_else(|| {
        diag_err(DiagnosticCode::Detached, "no open WebKit tab in session; run `farsite --engine webkit open <url>` first")
    })?;
    session.webkit_tabs.get_mut(&tid).ok_or_else(|| diag_err(DiagnosticCode::Detached, format!("WebKit tab {tid} not found")))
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
