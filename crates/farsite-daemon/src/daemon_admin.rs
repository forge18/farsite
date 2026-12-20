use super::{DaemonState, diag_err};
use farsite_proto::{DiagnosticCode, EngineKind, IpcCommand, IpcRequest, IpcResponse};
use crate::middleware::inspect_trace_op;

impl DaemonState {
    pub(super) async fn handle_global_request(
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
                let browsers = crate::doctor::browser_inventory()
                    .into_iter()
                    .map(|browser| serde_json::json!({
                        "engine": browser["name"],
                        "installed": browser["installed"],
                        "source": browser["source"],
                        "path": browser["path"],
                    }))
                    .collect::<Vec<_>>();
                return Some(IpcResponse::Json {
                    value: serde_json::json!({"browsers": browsers}),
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
    }}
