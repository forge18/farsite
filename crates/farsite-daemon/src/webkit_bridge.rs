//! Bridge routing daemon IPC commands to real WebKit / Safari (`farsite-webkit::WebKitTab`)
//! when `--engine webkit` is active, reusing the exact same semantic, paint, and guardrail crates.

use crate::external_bridge::{
    check_open_preconditions, check_tab_capacity, finish_origin_bootstrap, load_optional_storage_state_checked, origin_bootstrap, register_webkit_tab, resolve_open_profile, tab_list_entries,
};
use crate::mtls_proxy::{MtlsProxyGuard, start_browser_mtls_proxy};
use crate::session_state::Session;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EmulateConfig, IpcCommand, IpcRequest, IpcResponse, TabOp,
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
    mtls_proxy: Option<MtlsProxyGuard>,
    mtls_ignore_https_errors: Option<bool>,
}

impl WebKitHost {
    pub fn is_running(&self) -> bool {
        self.process.is_some() || self.mtls_proxy.is_some()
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
            if !session.net.transport_config().client_certificates.is_empty() {
                return Err(diag_err(
                    DiagnosticCode::InvalidQuery,
                    "--connect cannot be combined with --client-cert",
                ));
            }
            let client = WebDriverClient::new(url)
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            if !webkit_client_healthy(&client).await {
                return Err(diag_err(DiagnosticCode::Detached, "WebKit host is unresponsive"));
            }
            session.webkit_external = Some((url.to_string(), client.clone()));
            return Ok(client);
        }
        if let Some((_, client)) = &session.webkit_external {
            if webkit_client_healthy(client).await {
                return Ok(client.clone());
            }
            session.webkit_external = None;
        }
        let client_certificates = session.net.transport_config().client_certificates;
        let policy = session.net.policy();
        if proxy.is_some() && !client_certificates.is_empty() {
            start_browser_mtls_proxy(
                proxy,
                &client_certificates,
                ignore_https_errors,
                &policy,
            )
            .await
            .map(|_| ())?;
        }
        let needs_mtls_proxy = proxy.is_none() && !client_certificates.is_empty();
        let proxy_matches = needs_mtls_proxy
            && self.mtls_proxy.as_ref().is_some_and(|guard| guard.certs() == client_certificates)
            && self.mtls_ignore_https_errors == Some(ignore_https_errors);
        if (needs_mtls_proxy && !proxy_matches) || (!needs_mtls_proxy && self.mtls_proxy.is_some()) {
            self.shutdown();
        }
        if let Some(guard) = &self.mtls_proxy {
            guard.set_policy(policy.clone());
        }
        let exited = self
            .process
            .as_mut()
            .is_some_and(WebKitProcess::has_exited);
        if exited
            || (self.client.as_ref().is_some_and(|_| self.process.is_some())
                && !webkit_client_healthy(self.client.as_ref().expect("client present")).await)
        {
            self.shutdown();
        }
        if let Some(ref c) = self.client {
            let isolated = c.isolated();
            session.webkit_external = Some((isolated.base_url().to_string(), isolated.clone()));
            return Ok(isolated);
        }
        if needs_mtls_proxy && self.mtls_proxy.is_none() {
            self.mtls_proxy = start_browser_mtls_proxy(
                proxy,
                &client_certificates,
                ignore_https_errors,
                &policy,
            )
            .await?;
            self.mtls_ignore_https_errors = Some(ignore_https_errors);
        }
        let proxy = proxy.map(ToString::to_string).or_else(|| {
            self.mtls_proxy.as_ref().map(|guard| guard.proxy_url().to_string())
        });
        let proc = WebKitProcess::launch(WebKitLaunchOptions {
            viewport,
            headed,
            proxy,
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
        self.mtls_proxy = None;
        self.mtls_ignore_https_errors = None;
    }
}

async fn webkit_client_healthy(client: &WebDriverClient) -> bool {
    tokio::time::timeout(Duration::from_secs(1), client.status()).await
        .is_ok_and(|status| status.is_ok())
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
        collapse_repeating: true,
    };

    match req.command {
        IpcCommand::Open { url, headed } => {
            if let Err(d) = check_open_preconditions(session, max_tabs, &url) {
                return IpcResponse::Error { diagnostic: d };
            }
            let (resolved, open_vp, has_override) = resolve_open_profile(&req.options, default_viewport);
            let mut client = match host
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
            let mut initial_storage = match load_optional_storage_state_checked(req.options.state_path.as_deref()) {
                Ok(state) => state,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            let needs_emulation = has_override || !req.options.grant_permissions.is_empty();
            let mut emulation = if has_override { resolved.to_emulate_config() } else { EmulateConfig::default() };
            emulation.grant_permissions = req.options.grant_permissions.clone();
            let native = client.base_url().starts_with("inspector-pipe://");
            if needs_emulation && !native {
                return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached,
                    "pre-navigation device emulation and permission grants require native WebKit interception") };
            }
            let extra_headers = crate::har::merged_tab_extra_headers(&session.net, &url);
            let requires_origin = needs_emulation && (!emulation.grant_permissions.is_empty()
                || extra_headers.iter().any(|(name, _)| name.eq_ignore_ascii_case("authorization"))
                || initial_storage.is_some());
            let same_origin = session.active_webkit_tab.and_then(|id| session.webkit_tabs.get(&id))
                .is_some_and(|tab| farsite_runtime::url_origin(tab.url()) == farsite_runtime::url_origin(&url));
            // A live tab can be configured directly when the destination's
            // origin is already established (and for unscoped emulation).
            if initial_storage.is_none()
                && req.options.connect.is_none()
                && (!requires_origin || same_origin)
                && let Some(tid) = session.active_webkit_tab
                && let Some(tab) = session.webkit_tabs.get_mut(&tid)
            {
                let result = async {
                    tab.set_extra_headers(extra_headers.clone()).await?;
                    tab.set_http_policy(session.net.policy()).await;
                    if needs_emulation {
                        tab.emulate(&emulation).await?;
                    }
                    tab.navigate_to(&url, sem_opts).await?;
                    Ok::<_, farsite_webkit::WebKitError>(tab.graph().region_map())
                }.await;
                match result {
                    Ok(map) => {
                        if needs_emulation {
                            session.set_tab_emulation(tid, &emulation);
                        }
                        if sem_opts.mask_untrusted {
                            session.masked_tabs.insert(tid);
                        }
                        return IpcResponse::Map(map);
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
            let bootstrap = if requires_origin {
                // Never issue a fabricated bootstrap URL in a context where a
                // service worker might already control the origin.
                client = client.isolated();
                // A fresh context avoids existing service workers. Do not copy
                // another origin's local/session storage into it implicitly.
                if initial_storage.is_none()
                    && let Some(active) = session.active_webkit_tab
                    && let Some(tab) = session.webkit_tabs.get_mut(&active)
                {
                    initial_storage = match tab.export_storage_state().await {
                        Ok(mut state) => {
                            if !same_origin {
                                state.origin.clear();
                                state.local_storage.clear();
                                state.session_storage.clear();
                                state.origins.clear();
                                let destination = url::Url::parse(&url).ok();
                                state.cookies.retain(|cookie| {
                                    let Some(destination) = &destination else { return false };
                                    let Some(host) = destination.host_str() else { return false };
                                    let Some(domain) = cookie["domain"].as_str() else { return false };
                                    let domain_match = host == domain.trim_start_matches('.')
                                        || domain.starts_with('.') && host.ends_with(domain);
                                    domain_match && (cookie["secure"] != true || destination.scheme() == "https")
                                });
                            }
                            Some(state)
                        }
                        Err(e) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) },
                    };
                }
                if let Some(storage) = initial_storage.as_mut()
                    && storage.origin.is_empty() {
                    storage.origin = farsite_runtime::url_origin(&url);
                }
                match origin_bootstrap(&url) {
                    Ok(bootstrap) => Some(bootstrap),
                    Err(diagnostic) => return IpcResponse::Error { diagnostic },
                }
            } else { None };
            let tid = session.alloc_tab_id();
            let initial_url = if let Some((bootstrap, _)) = &bootstrap { bootstrap.as_str() }
                else if needs_emulation { "about:blank" } else { &url };
            let initial_policy = if needs_emulation && bootstrap.is_none() {
                farsite_proto::HttpPolicy::default()
            } else { session.net.policy() };
            let initial_mocks = bootstrap.as_ref().map(|(_, rule)| vec![rule.clone()])
                .unwrap_or_else(|| session.net.mocks());
            let scripts = if needs_emulation { &[][..] } else { &session.init_scripts };
            let headers = if needs_emulation { &[][..] } else { &extra_headers };
            let effective_proxy = req
                .options
                .proxy
                .as_deref()
                .or_else(|| host.mtls_proxy.as_ref().map(MtlsProxyGuard::proxy_url));
            match WebKitTab::open_with_options(
                client.clone(),
                tid,
                initial_url,
                open_vp,
                headed,
                req.options.ignore_https_errors,
                effective_proxy,
                initial_policy,
                initial_mocks,
                initial_storage.as_ref(),
                scripts,
                headers,
            )
            .await
            {
                Ok(mut tab) => {
                    let setup = async {
                        if needs_emulation {
                            tab.set_http_policy(session.net.policy()).await;
                            tab.emulate(&emulation).await?;
                            tab.set_extra_headers(extra_headers).await?;
                            for script in &session.init_scripts {
                                tab.add_init_script(script.clone()).await;
                            }
                            if let Some((bootstrap_url, _)) = &bootstrap {
                                finish_origin_bootstrap(
                                    crate::engine_tab::EngineTab::WebKit(&mut tab), bootstrap_url, &session.net,
                                ).await.map_err(|d| farsite_webkit::WebKitError::Launch(d.message))?;
                            }
                            tab.navigate_to(&url, sem_opts).await?;
                        }
                        tab.refresh_snapshot(sem_opts).await?;
                        Ok::<_, farsite_webkit::WebKitError>(())
                    }.await;
                    if let Err(e) = setup {
                        tab.close().await;
                        if bootstrap.is_some() {
                            let _ = client.close_context().await;
                        }
                        return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, e.to_string()) };
                    }
                    if needs_emulation {
                        session.set_tab_emulation(tid, &emulation);
                    }
                    let map = tab.graph().region_map();
                    if sem_opts.mask_untrusted {
                        session.masked_tabs.insert(tid);
                    }
                    session.webkit_external = Some((client.base_url().to_string(), client));
                    register_webkit_tab(session, tid, tab);
                    IpcResponse::Map(map)
                }
                Err(e) => {
                    if bootstrap.is_some() {
                        let _ = client.close_context().await;
                    }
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
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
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
            let effective_proxy = req
                .options
                .proxy
                .as_deref()
                .or_else(|| host.mtls_proxy.as_ref().map(MtlsProxyGuard::proxy_url));
            match WebKitTab::open_with_options(
                client,
                tid,
                &target_url,
                default_viewport,
                false,
                req.options.ignore_https_errors,
                effective_proxy,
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
                    register_webkit_tab(session, tid, tab);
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
                let activated = session.activate_tab(farsite_proto::EngineKind::Webkit, tab);
                debug_assert!(activated);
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
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
            }
            let st: WebKitStorageState = match load_optional_storage_state_checked(Some(&path)) {
                Ok(Some(v)) => v,
                Ok(None) => return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::Detached, "missing storage state") },
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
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
                    register_webkit_tab(session, tid, tab);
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
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
            }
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
                    register_webkit_tab(session, tid, tab);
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
            if let Err(diagnostic) = check_tab_capacity(session, max_tabs) {
                return IpcResponse::Error { diagnostic };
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
                    register_webkit_tab(session, tid, tab);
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
