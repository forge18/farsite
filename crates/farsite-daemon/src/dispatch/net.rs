//! Unified cross-engine network inspection, route mocking, HAR export, API tools, and downloads.

use super::{diag, engine_label};
use crate::api_tools::{evaluate_assertions, interpolate_vars, parse_env_file};
use crate::downloads::{
    DownloadRecord, build_download_record, decode_data_uri, infer_download_filename, resolve_href,
    sanitize_filename,
};
use crate::engine_tab::EngineTab;
use crate::har::{parse_har_to_mocks, sanitize_har_json};
use crate::session_state::Session;
use farsite_net::MockRule;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, DownloadOp, EngineKind, EnvOp, ExtensionOp,
    IpcCommand, IpcRequest, IpcResponse, NetOp,
};
use farsite_scan::{
    scan_page_and_network, synthesize_api_actions, synthesize_api_actions_from_exchanges,
};
use serde_json::{Value, json};
use farsite_semantic::SemanticOptions;
use std::time::Duration;

const HTTP_REQUEST_ID_BASE: u64 = 1 << 40;

fn clean_extension_path(path: Option<&str>) -> Result<String, &'static str> {
    let path = path.unwrap_or("popup.html");
    if path.is_empty()
        || path.contains("..")
        || path.contains("://")
        || path.contains(':')
        || path.starts_with('/')
        || path.contains('\\')
    {
        return Err("extension popup path must be a clean relative path");
    }
    let clean = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect::<Vec<_>>()
        .join("/");
    if clean.is_empty() {
        Err("extension popup path must not be empty")
    } else {
        Ok(clean)
    }
}

fn valid_extension_id(id: &str) -> bool {
    let chromium_id = id.len() == 32 && id.bytes().all(|byte| (b'a'..=b'p').contains(&byte));
    let simple_id = !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric());
    chromium_id || simple_id
}

pub(super) async fn dispatch_net_cmd(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Cassette { op } => Some(crate::cassette::dispatch_cassette(session, engine, op).await),
        IpcCommand::Har { path, scrub_pii } => {
            let net = session.net.clone();
            let eng = engine_label(engine);
            let mut har = match EngineTab::from_session(session, engine) {
                Ok(mut tab) => {
                    let mut har = tab.har_json().await;
                    let mut http = crate::engine_tab::http_har_json(&net);
                    if let (Some(browser_entries), Some(http_entries)) = (
                        har["log"]["entries"].as_array_mut(),
                        http["log"]["entries"].as_array_mut(),
                    ) {
                        browser_entries.append(http_entries);
                    }
                    har
                }
                Err(_) => crate::engine_tab::http_har_json(&net),
            };
            sanitize_har_json(&mut har, *scrub_pii);
            let count = har["log"]["entries"].as_array().map_or(0, Vec::len);
            let norm = farsite_proto::normalize_os_path(path);
            let written = (|| -> std::io::Result<()> {
                if let Some(parent) = norm.parent().filter(|p| !p.as_os_str().is_empty()) {
                    crate::crypto::create_owner_only_dir(parent)?;
                }
                let bytes = serde_json::to_vec_pretty(&har).map_err(std::io::Error::other)?;
                crate::crypto::write_owner_only_file(&norm, &bytes, false)
            })();
            Some(
                match written {
                    Ok(()) => IpcResponse::Json {
                        value: json!({
                            "path": farsite_proto::format_display_path(&norm),
                            "entries": count,
                            "scrub_pii": scrub_pii,
                            "engine": eng,
                        }),
                    },
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag(
                            DiagnosticCode::Detached,
                            format!("failed to write HAR: {e}"),
                        ),
                    },
                },
            )
        }
        IpcCommand::ScanJs {
            endpoints,
            routes,
            graphql,
        } => {
            let (inline, urls) = match EngineTab::from_session(session, engine) {
                Ok(mut tab) => (tab.inline_scripts().await, tab.script_urls().await),
                Err(_) => (Vec::new(), Vec::new()),
            };
            let mut seen = std::collections::HashSet::new();
            for url in urls {
                if !seen.insert(url.clone()) || session.net.policy().check("GET", &url).is_err() {
                    continue;
                }
                let mut headers = Vec::new();
                if let Err(diagnostic) =
                    inherit_browser_cookies(session, engine, &url, &mut headers).await
                {
                    return Some(IpcResponse::Error { diagnostic });
                }
                let _ = session.net.fetch("GET", &url, &headers, None).await;
            }
            let report = scan_page_and_network(&inline, &session.net)
                .filtered(*endpoints, *routes, *graphql);
            Some(IpcResponse::Json {
                value: serde_json::to_value(report).unwrap_or_default(),
            })
        }
        IpcCommand::Cdp { method, params } | IpcCommand::Bidi { method, params } => {
            let tab = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let result = if matches!(req.command, IpcCommand::Cdp { .. }) {
                tab.raw_cdp(method, params.clone()).await
            } else {
                tab.raw_bidi(method, params.clone()).await
            };
            Some(
                result
                    .map(|value| IpcResponse::Json { value })
                    .unwrap_or_else(|diagnostic| IpcResponse::Error { diagnostic }),
            )
        }
        IpcCommand::Workers => {
            let result = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab.workers().await,
                Err(diagnostic) => Err(diagnostic),
            };
            Some(
                result
                    .map(|workers| IpcResponse::Json {
                        value: json!({ "workers": workers }),
                    })
                    .unwrap_or_else(|diagnostic| IpcResponse::Error { diagnostic }),
            )
        }
        IpcCommand::Extension { op } => {
            if engine != EngineKind::Chrome {
                return Some(IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::Detached, "extension commands require --engine chrome"),
                });
            }
            let tab = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab,
                Err(diagnostic) => return Some(IpcResponse::Error { diagnostic }),
            };
            let EngineTab::Chrome(tab) = tab else {
                return Some(IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::Detached, "extension commands require --engine chrome"),
                });
            };
            Some(match op {
                ExtensionOp::List => match tab.extension_targets().await {
                    Ok(targets) => IpcResponse::Json {
                        value: json!({ "count": targets.len(), "targets": targets }),
                    },
                    Err(error) => IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::Detached, error.to_string()),
                    },
                },
                ExtensionOp::Eval { target, expr } => {
                    match tab.extension_targets().await {
                        Ok(targets) => {
                            let selected = targets.iter().find(|entry| {
                                let target_id = entry["target_id"].as_str().unwrap_or_default();
                                let extension_id = entry["extension_id"].as_str();
                                target.as_ref().is_none_or(|selector| {
                                    target_id.starts_with(selector)
                                        || extension_id == Some(selector.as_str())
                                })
                            });
                            if let Some(selected) = selected {
                                let target_id = selected["target_id"].as_str().unwrap_or_default();
                                match tab.eval_in_target(target_id, expr).await {
                                    Ok(result) => IpcResponse::Json {
                                        value: json!({ "target_id": target_id, "result": result }),
                                    },
                                    Err(error) => IpcResponse::Error {
                                        diagnostic: diag(DiagnosticCode::Detached, error.to_string()),
                                    },
                                }
                            } else {
                                IpcResponse::Error {
                                    diagnostic: diag(
                                        DiagnosticCode::InvalidQuery,
                                        target.as_ref().map_or_else(
                                            || "no extension targets found".to_owned(),
                                            |target| format!("no extension target matches '{target}'"),
                                        ),
                                    ),
                                }
                            }
                        }
                        Err(error) => IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::Detached, error.to_string()),
                        },
                    }
                }
                ExtensionOp::OpenPopup { extension_id, path } => {
                    if !valid_extension_id(extension_id) {
                        return Some(IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::InvalidQuery, "invalid extension ID"),
                        });
                    }
                    let path = match clean_extension_path(path.as_deref()) {
                        Ok(path) => path,
                        Err(message) => {
                            return Some(IpcResponse::Error {
                                diagnostic: diag(DiagnosticCode::InvalidQuery, message),
                            });
                        }
                    };
                    let url = format!("chrome-extension://{extension_id}/{path}");
                    match tab.navigate(&url, Duration::from_secs(5), SemanticOptions::default()).await {
                        Ok(()) => IpcResponse::Json {
                            value: json!({
                                "opened": true,
                                "extension_id": extension_id,
                                "path": path,
                                "url": tab.url(),
                                "title": tab.title(),
                            }),
                        },
                        Err(error) => IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::Detached, error.to_string()),
                        },
                    }
                }
            })
        }
        IpcCommand::WorkerEval { worker_id, expr } => {
            let result = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab.worker_eval(worker_id, expr).await,
                Err(diagnostic) => Err(diagnostic),
            };
            Some(
                result
                    .map(|content| IpcResponse::Text { content })
                    .unwrap_or_else(|diagnostic| IpcResponse::Error { diagnostic }),
            )
        }
        IpcCommand::ApiList => {
            let net = session.net.clone();
            let actions = match EngineTab::from_session(session, engine) {
                Ok(mut tab) => {
                    let base_url = tab.url();
                    let inline = tab.inline_scripts().await;
                    {
                        let exs = tab.captured_api_exchanges().await;
                        synthesize_api_actions_from_exchanges(&base_url, &inline, &exs)
                    }
                }
                Err(_) => synthesize_api_actions("", &[], &net),
            };
            Some(IpcResponse::Json {
                value: json!({ "actions": actions }),
            })
        }
        IpcCommand::ApiCall {
            id,
            data,
            assertions,
        } => {
            if req.options.dry_run
                && let Some(diagnostic) =
                    crate::guardrails::check_command_guardrail(&req.options, "API call")
            {
                return Some(IpcResponse::Error { diagnostic });
            }
            let net = session.net.clone();
            let actions = match EngineTab::from_session(session, engine) {
                Ok(mut tab) => {
                    let base_url = tab.url();
                    let inline = tab.inline_scripts().await;
                    {
                        let exs = tab.captured_api_exchanges().await;
                        synthesize_api_actions_from_exchanges(&base_url, &inline, &exs)
                    }
                }
                Err(_) => synthesize_api_actions("", &[], &net),
            };
            let Some(action) = actions.into_iter().find(|a| a.id == *id) else {
                return Some(IpcResponse::Error {
                    diagnostic: diag(
                        DiagnosticCode::Detached,
                        format!("shadow API action {id} not found; run `farsite api list` first"),
                    ),
                });
            };
            let resolved_body = data
                .as_deref()
                .map(|b| interpolate_vars(b, &session.env_vars).into_bytes());
            let mut hdrs = Vec::new();
            if let Some(ct) = action.content_type {
                hdrs.push(("content-type".into(), ct));
            }
            if let Some((ck, cv)) = action.csrf_header {
                hdrs.push((ck, cv));
            }
            if let Err(reason) = net.policy().check(&action.method, &action.sample_url) {
                return Some(IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::BlockedByGuardrail, reason),
                });
            }
            if let Err(diagnostic) =
                inherit_browser_cookies(session, engine, &action.sample_url, &mut hdrs).await
            {
                return Some(IpcResponse::Error { diagnostic });
            }
            Some(
                match session
                    .net
                    .fetch(&action.method, &action.sample_url, &hdrs, resolved_body)
                    .await
                {
                    Ok(resp) => {
                        let body_text = resp.text();
                        let results =
                            evaluate_assertions(resp.status, &resp.headers, &body_text, assertions);
                        let failed: Vec<&str> = results
                            .iter()
                            .filter(|r| !r.passed)
                            .map(|r| r.detail.as_str())
                            .collect();
                        if !failed.is_empty() {
                            return Some(IpcResponse::Error {
                                diagnostic: diag(
                                    DiagnosticCode::BlockedByGuardrail,
                                    format!("assertion failed: {}", failed.join("; ")),
                                ),
                            });
                        }
                        IpcResponse::Json {
                            value: json!({
                                "id": HTTP_REQUEST_ID_BASE + resp.id,
                                "method": action.method,
                                "url": resp.final_url,
                                "status": resp.status,
                                "headers": resp.headers,
                                "body": body_text,
                                "assertions": results,
                            }),
                        }
                    }
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::BlockedByGuardrail, e.to_string()),
                    },
                },
            )
        }
        IpcCommand::Req {
            method,
            url,
            headers,
            data,
            assertions,
        } => {
            let upper_method = method.trim().to_ascii_uppercase();
            let resolved_url = interpolate_vars(url, &session.env_vars);
            let mut resolved_headers = Vec::with_capacity(headers.len());
            for (k, v) in headers {
                resolved_headers.push((
                    interpolate_vars(k, &session.env_vars),
                    interpolate_vars(v, &session.env_vars),
                ));
            }
            let resolved_body = data
                .as_deref()
                .map(|b| interpolate_vars(b, &session.env_vars).into_bytes());
            if req.options.dry_run {
                return Some(IpcResponse::Error {
                    diagnostic: diag(
                        DiagnosticCode::BlockedByGuardrail,
                        format!("DRY_RUN: would send {upper_method} {resolved_url}"),
                    ),
                });
            }
            if req.options.confirm_writes
                && matches!(upper_method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE")
            {
                return Some(IpcResponse::Error {
                    diagnostic: diag(
                        DiagnosticCode::BlockedByGuardrail,
                        format!(
                            "CONFIRM_WRITES: {upper_method} {resolved_url} requires explicit confirmation"
                        ),
                    ),
                });
            }
            if let Err(reason) = session.net.policy().check(&upper_method, &resolved_url) {
                return Some(IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::BlockedByGuardrail, reason),
                });
            }
            if let Err(diagnostic) =
                inherit_browser_cookies(session, engine, &resolved_url, &mut resolved_headers).await
            {
                return Some(IpcResponse::Error { diagnostic });
            }
            Some(
                match session
                    .net
                    .fetch(
                        &upper_method,
                        &resolved_url,
                        &resolved_headers,
                        resolved_body,
                    )
                    .await
                {
                    Ok(resp) => {
                        let body_text = resp.text();
                        let results =
                            evaluate_assertions(resp.status, &resp.headers, &body_text, assertions);
                        let failed: Vec<&str> = results
                            .iter()
                            .filter(|r| !r.passed)
                            .map(|r| r.detail.as_str())
                            .collect();
                        if !failed.is_empty() {
                            return Some(IpcResponse::Error {
                                diagnostic: diag(
                                    DiagnosticCode::BlockedByGuardrail,
                                    format!("assertion failed: {}", failed.join("; ")),
                                ),
                            });
                        }
                        IpcResponse::Json {
                            value: json!({
                                "id": HTTP_REQUEST_ID_BASE + resp.id,
                                "method": upper_method,
                                "url": resp.final_url,
                                "status": resp.status,
                                "http_version": resp.http_version,
                                "headers": resp.headers,
                                "body": body_text,
                                "assertions": results,
                            }),
                        }
                    }
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag(DiagnosticCode::BlockedByGuardrail, e.to_string()),
                    },
                },
            )
        }
        IpcCommand::Env { op } => Some(match op {
            EnvOp::List => {
                let keys: Vec<&String> = session.env_vars.keys().collect();
                IpcResponse::Json {
                    value: json!({ "keys": keys, "count": keys.len() }),
                }
            }
            EnvOp::Get { key } => IpcResponse::Json {
                value: json!({ "key": key, "value": session.env_vars.get(key) }),
            },
            EnvOp::Set { key, value } => {
                session.env_vars.insert(key.clone(), value.clone());
                IpcResponse::Text {
                    content: format!("set env {key}"),
                }
            }
            EnvOp::Clear => {
                session.env_vars.clear();
                IpcResponse::Text {
                    content: "cleared session env".into(),
                }
            }
            EnvOp::Load { path } => {
                let norm = farsite_proto::normalize_os_path(path);
                match std::fs::read_to_string(&norm) {
                    Ok(raw) => match parse_env_file(&raw) {
                        Ok(map) => {
                            let n = map.len();
                            for (k, v) in map {
                                session.env_vars.insert(k, v);
                            }
                            IpcResponse::Text {
                                content: format!("loaded {n} env var(s) from {path}"),
                            }
                        }
                        Err(e) => IpcResponse::Error {
                            diagnostic: diag(DiagnosticCode::Detached, e),
                        },
                    },
                    Err(e) => IpcResponse::Error {
                        diagnostic: diag(
                            DiagnosticCode::Detached,
                            format!("failed to read env file '{path}': {e}"),
                        ),
                    },
                }
            }
        }),
        _ => None,
    }
}

pub(super) async fn dispatch_net(
    session: &mut Session,
    engine: EngineKind,
    _req: &IpcRequest,
    op: &NetOp,
) -> IpcResponse {
    let net = session.net.clone();
    let eng = engine_label(engine);
    match op {
        NetOp::List => match EngineTab::from_session(session, engine) {
            Ok(mut tab) => {
                let mut entries = tab.network_history_json(false).await;
                entries.extend(http_history(&net));
                IpcResponse::Json {
                    value: json!({ "requests": entries }),
                }
            }
            Err(_) => IpcResponse::Json {
                value: json!({
                    "requests": http_history(&net),
                }),
            },
        },
        NetOp::Inspect { request_id } if *request_id >= HTTP_REQUEST_ID_BASE => {
            match crate::engine_tab::http_network_inspect(&net, *request_id - HTTP_REQUEST_ID_BASE)
            {
                Some(mut value) => {
                    value["id"] = json!(request_id);
                    IpcResponse::Json { value }
                }
                None => IpcResponse::Error {
                    diagnostic: diag(DiagnosticCode::Detached, "HTTP request not found"),
                },
            }
        }
        NetOp::Body { request_id } if *request_id >= HTTP_REQUEST_ID_BASE => {
            match crate::engine_tab::http_response_body(&net, *request_id - HTTP_REQUEST_ID_BASE) {
                Ok(content) => IpcResponse::Text { content },
                Err(diagnostic) => IpcResponse::Error { diagnostic },
            }
        }
        NetOp::Curl {
            request_id,
            include_auth,
        } if *request_id >= HTTP_REQUEST_ID_BASE => match crate::engine_tab::http_curl_for_request(
            &net,
            *request_id - HTTP_REQUEST_ID_BASE,
            *include_auth,
        ) {
            Ok(content) => IpcResponse::Text { content },
            Err(diagnostic) => IpcResponse::Error { diagnostic },
        },
        NetOp::Inspect { request_id } => match EngineTab::from_session(session, engine) {
            Ok(mut tab) => match tab.network_inspect(*request_id).await {
                Some(value) => IpcResponse::Json { value },
                None => IpcResponse::Error {
                    diagnostic: diag(
                        DiagnosticCode::Detached,
                        format!("request id {request_id} not found"),
                    ),
                },
            },
            Err(_) => match crate::engine_tab::http_network_inspect(&net, *request_id) {
                Some(value) => IpcResponse::Json { value },
                None => IpcResponse::Error {
                    diagnostic: diag(
                        DiagnosticCode::Detached,
                        format!("request id {request_id} not found"),
                    ),
                },
            },
        },
        NetOp::Body { request_id } => match EngineTab::from_session(session, engine) {
            Ok(mut tab) => match tab.response_body(*request_id).await {
                Ok(content) => IpcResponse::Text { content },
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
            Err(_) => match crate::engine_tab::http_response_body(&net, *request_id) {
                Ok(content) => IpcResponse::Text { content },
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
        },
        NetOp::Curl {
            request_id,
            include_auth,
        } => match EngineTab::from_session(session, engine) {
            Ok(mut tab) => match tab.curl_for_request(*request_id, *include_auth).await {
                Ok(content) => IpcResponse::Text { content },
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
            Err(_) => {
                match crate::engine_tab::http_curl_for_request(&net, *request_id, *include_auth) {
                    Ok(content) => IpcResponse::Text { content },
                    Err(d) => IpcResponse::Error { diagnostic: d },
                }
            }
        },
        NetOp::Mock {
            url_pattern,
            status,
            body,
        } => {
            let rule = MockRule::new(
                url_pattern.clone(),
                *status,
                "application/json",
                body.as_bytes().to_vec(),
            );
            if let Err(diagnostic) = add_session_mock(session, rule).await {
                return IpcResponse::Error { diagnostic };
            }
            IpcResponse::Text {
                content: format!("registered {eng} mock for '{url_pattern}' (status {status})"),
            }
        }
        NetOp::Intercept {
            url_pattern,
            action,
            stage,
            status,
            body,
            patch_json,
            replace_body,
            set_headers,
            delay_ms,
            status_override,
            times,
            method,
            body_contains,
            body_file,
            rewrite_url,
            rewrite_method,
            rewrite_post_data,
            fallback,
            strict_abort_unmatched,
        } => {
            let bytes = if let Some(path) = body_file {
                match std::fs::read(farsite_proto::normalize_os_path(path)) {
                    Ok(bytes) => bytes,
                    Err(e) => {
                        return IpcResponse::Error {
                            diagnostic: diag(
                                DiagnosticCode::Detached,
                                format!("failed to read route body: {e}"),
                            ),
                        };
                    }
                }
            } else {
                body.as_bytes().to_vec()
            };
            let mut rule = MockRule::new(url_pattern.clone(), *status, "application/json", bytes)
                .with_action(*action)
                .with_stage(*stage)
                .with_patch_json(patch_json.clone())
                .with_replace_body(replace_body.clone())
                .with_extra_headers(set_headers.clone())
                .with_delay_ms(*delay_ms);
            rule.status_override = status_override.or(rule.status_override);
            rule.times = *times;
            rule.method = method.clone();
            rule.body_contains = body_contains.clone();
            rule.rewrite_url = rewrite_url.clone();
            rule.rewrite_method = rewrite_method.clone();
            rule.rewrite_post_data = rewrite_post_data.clone();
            rule.fallback = *fallback;
            rule.strict_unmatched_abort = *strict_abort_unmatched;
            if let Err(diagnostic) = add_session_mock(session, rule).await {
                return IpcResponse::Error { diagnostic };
            }
            IpcResponse::Json {
                value: json!({
                    "url_pattern": url_pattern,
                    "action": action,
                    "stage": stage,
                    "status": status,
                    "delay_ms": delay_ms,
                    "patch_json": patch_json.is_some(),
                    "replace_body": replace_body.is_some(),
                    "engine": eng,
                }),
            }
        }
        NetOp::RouteHits { url_pattern } => {
            let (label, hits) = match EngineTab::from_session(session, engine) {
                Ok(mut tab) => (
                    tab.engine_name(),
                    tab.route_hits(url_pattern.as_deref()).await,
                ),
                Err(_) => (eng, net.route_hits(url_pattern.as_deref())),
            };
            let total: usize = hits.values().sum();
            IpcResponse::Json {
                value: json!({ "engine": label, "total": total, "hits": hits }),
            }
        }
        NetOp::RouteList => {
            let mocks = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab.list_mocks(&net).await,
                Err(_) => net.mocks(),
            };
            let routes: Vec<Value> = mocks
                .into_iter()
                .map(|m| {
                    json!({
                        "url_pattern": m.url_pattern,
                        "action": m.action,
                        "status": m.status,
                        "delay_ms": m.delay_ms,
                    })
                })
                .collect();
            IpcResponse::Json {
                value: json!({ "count": routes.len(), "routes": routes }),
            }
        }
        NetOp::Unroute { url_pattern } => {
            let removed = match remove_session_mock(session, url_pattern.as_deref()).await {
                Ok(removed) => removed,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            IpcResponse::Json {
                value: json!({
                    "removed": removed,
                    "remaining": session.net.mocks().len(),
                }),
            }
        }
        NetOp::HeadersList => {
            let redacted: Vec<Value> = farsite_net::redact_headers(&session.net.extra_headers())
                .into_iter()
                .map(|(k, v)| json!({ "name": k, "value": v }))
                .collect();
            IpcResponse::Json {
                value: json!({ "headers": redacted, "count": redacted.len() }),
            }
        }
        NetOp::HeadersSet { headers } => {
            let count = headers.len();
            let mut next = net.extra_headers();
            for (name, value) in headers {
                next.retain(|(key, _)| !key.eq_ignore_ascii_case(name));
                next.push((name.clone(), value.clone()));
            }
            let total = next.len();
            if let Err(diagnostic) = set_session_headers(session, next).await {
                return IpcResponse::Error { diagnostic };
            }
            IpcResponse::Json {
                value: json!({
                    "set": count,
                    "total": total,
                    "headers": farsite_net::redact_headers(&session.net.extra_headers()),
                }),
            }
        }
        NetOp::HeadersClear => {
            if let Err(diagnostic) = set_session_headers(session, Vec::new()).await {
                return IpcResponse::Error { diagnostic };
            }
            IpcResponse::Json {
                value: json!({ "cleared": true, "total": 0 }),
            }
        }
        NetOp::ReplayHar {
            path,
            ignore_params,
            scrub_pii,
            strict,
        } => {
            let norm = farsite_proto::normalize_os_path(path);
            let (rules, skipped) = match parse_har_to_mocks(&norm, ignore_params, *scrub_pii) {
                Ok(r) => r,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let loaded = rules.len();
            let mut rules = rules;
            if *strict && rules.is_empty() {
                let mut abort = MockRule::new("*", 0, "", Vec::new())
                    .with_action(farsite_proto::InterceptAction::Abort);
                abort.fallback = true;
                rules.push(abort);
            }
            for rule in &mut rules {
                rule.strict_unmatched_abort = *strict;
            }
            if let Err(diagnostic) = add_session_mocks(session, rules).await {
                return IpcResponse::Error { diagnostic };
            }
            IpcResponse::Json {
                value: json!({
                    "replayed_har": farsite_proto::format_display_path(&norm),
                    "rules_loaded": loaded,
                    "entries_skipped": skipped,
                    "ignore_params": ignore_params,
                    "scrub_pii": scrub_pii,
                    "strict": strict,
                    "strict_unmatched_abort": strict,
                }),
            }
        }
    }
}

async fn add_session_mock(session: &mut Session, rule: MockRule) -> Result<(), ActionDiagnostic> {
    add_session_mocks(session, vec![rule]).await
}

async fn add_session_mocks(
    session: &mut Session,
    rules: Vec<MockRule>,
) -> Result<(), ActionDiagnostic> {
    let net = session.net.clone();
    let mut previous = Vec::new();
    let mut failure = None;
    'tabs: for mut tab in EngineTab::all_tabs(session) {
        previous.push((tab.tab_id(), tab.list_mocks(&net).await));
        for rule in &rules {
            if let Err(diagnostic) = tab.add_mock(rule.clone()).await {
                failure = Some(diagnostic);
                break 'tabs;
            }
        }
    }
    if let Some(mut diagnostic) = failure {
        rollback_routes(session, previous, &mut diagnostic).await;
        return Err(diagnostic);
    }
    for rule in rules {
        net.add_mock(rule);
    }
    Ok(())
}

async fn remove_session_mock(
    session: &mut Session,
    pattern: Option<&str>,
) -> Result<usize, ActionDiagnostic> {
    let net = session.net.clone();
    let mut previous = Vec::new();
    let mut removed = 0;
    let mut failure = None;
    for mut tab in EngineTab::all_tabs(session) {
        let old = tab.list_mocks(&net).await;
        previous.push((tab.tab_id(), old.clone()));
        let expected = old.into_iter().filter(|rule| {
            pattern.is_some_and(|p| !p.is_empty() && p != rule.url_pattern)
        }).collect::<Vec<_>>();
        removed = removed.max(tab.unroute(pattern).await);
        if tab.list_mocks(&net).await != expected {
            failure = Some(diag(DiagnosticCode::Detached, format!(
                "failed to remove routes from tab {}", tab.tab_id()
            )));
            break;
        }
    }
    if let Some(mut diagnostic) = failure {
        rollback_routes(session, previous, &mut diagnostic).await;
        return Err(diagnostic);
    }
    Ok(removed.max(net.unroute(pattern)))
}

async fn rollback_routes(
    session: &mut Session,
    previous: Vec<(u64, Vec<MockRule>)>,
    diagnostic: &mut ActionDiagnostic,
) {
    let net = session.net.clone();
    for mut tab in EngineTab::all_tabs(session) {
        let Some((_, old)) = previous.iter().find(|(id, _)| *id == tab.tab_id()) else {
            continue;
        };
        if tab.list_mocks(&net).await == *old {
            continue;
        }
        tab.unroute(None).await;
        if tab.list_mocks(&net).await.is_empty() {
            for rule in old {
                if tab.add_mock(rule.clone()).await.is_err() {
                    break;
                }
            }
        }
        if tab.list_mocks(&net).await != *old {
            diagnostic.message.push_str(&format!("; route rollback failed for tab {}", tab.tab_id()));
        }
    }
}

async fn set_session_headers(
    session: &mut Session,
    next: Vec<(String, String)>,
) -> Result<(), ActionDiagnostic> {
    let net = session.net.clone();
    let old = net.extra_headers();
    let mut attempted = Vec::new();
    let mut failure = None;
    for mut tab in EngineTab::all_tabs(session) {
        attempted.push(tab.tab_id());
        let headers = crate::har::tab_extra_headers(&net, &tab.url(), next.clone());
        if let Err(diagnostic) = tab.set_extra_headers(headers).await {
            failure = Some(diagnostic);
            break;
        }
    }
    if let Some(mut diagnostic) = failure {
        for mut tab in EngineTab::all_tabs(session) {
            if attempted.contains(&tab.tab_id()) {
                let headers = crate::har::tab_extra_headers(&net, &tab.url(), old.clone());
                if tab.set_extra_headers(headers).await.is_err() {
                    diagnostic.message.push_str(&format!("; header rollback failed for tab {}", tab.tab_id()));
                }
            }
        }
        return Err(diagnostic);
    }
    net.clear_extra_headers();
    net.set_extra_headers(next);
    Ok(())
}

pub(super) async fn dispatch_download(
    session: &mut Session,
    engine: EngineKind,
    op: &DownloadOp,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> IpcResponse {
    let first_new = session.downloads.len();
    if let Err(diagnostic) = collect_browser_downloads(session, None).await {
        return IpcResponse::Error { diagnostic };
    }
    let result = match op {
        DownloadOp::List => {
            return IpcResponse::Json {
                value: json!({ "session": session.id, "count": session.downloads.len(), "downloads": session.downloads }),
            };
        }
        DownloadOp::Trigger { target, out } => {
            trigger_download(session, engine, *target, out.as_deref(), first_new,
                settle_timeout, sem_opts, max_tabs, default_viewport).await
        }
        DownloadOp::Wait { timeout_ms, out } => {
            if *timeout_ms == 0 {
                Err(diag(DiagnosticCode::InvalidQuery, "download wait timeout must be greater than zero"))
            } else {
                let timeout = Duration::from_millis(*timeout_ms);
                let started = tokio::time::Instant::now();
                loop {
                    if session.downloads.len() > first_new {
                        break copy_captured_download(session, first_new, out.as_deref());
                    }
                    let elapsed = started.elapsed();
                    if elapsed >= timeout {
                        break Err(diag(DiagnosticCode::SettleTimeout, format!("no download completed within {timeout_ms}ms")));
                    }
                    tokio::time::sleep(Duration::from_millis(50).min(timeout - elapsed)).await;
                    if let Err(diagnostic) = collect_browser_downloads(session, None).await {
                        break Err(diagnostic);
                    }
                }
            }
        }
    };
    result
        .map(|record| IpcResponse::Json {
            value: json!(record),
        })
        .unwrap_or_else(|diagnostic| IpcResponse::Error { diagnostic })
}

async fn collect_browser_downloads(
    session: &mut Session,
    source_tabs: Option<&[u64]>,
) -> Result<(), ActionDiagnostic> {
    let mut captured = Vec::new();
    for mut tab in EngineTab::all_tabs(session) {
        if source_tabs.is_some_and(|ids| !ids.contains(&tab.tab_id())) {
            continue;
        }
        let engine = tab.engine_kind();
        captured.extend(tab.drain_downloads().await.into_iter().map(|item| (engine, item)));
    }
    for (engine, (url, filename, path)) in captured {
        let source = farsite_proto::format_display_path(&path);
        if session
            .downloads
            .iter()
            .any(|d| d.source_path.as_deref() == Some(&source))
        {
            continue;
        }
        let path = EngineTab::validate_download_path(session, engine, &path).await?;
        let bytes = std::fs::read(&path).map_err(|e| {
            diag(DiagnosticCode::Detached, format!("failed to read browser download: {e}"))
        })?;
        let id = session.alloc_download_id();
        let filename = sanitize_filename(&filename);
        let path = persist_download(&session.id, id, &filename, &bytes, None)?;
        let mut record = build_download_record(
            id,
            url,
            filename,
            "application/octet-stream".into(),
            &bytes,
            Some(path),
        );
        record.source_path = Some(source);
        session.downloads.push(record);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn trigger_download(
    session: &mut Session,
    engine: EngineKind,
    target: farsite_proto::SnapshotRef,
    out: Option<&str>,
    first_new: usize,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> Result<DownloadRecord, ActionDiagnostic> {
    let tab = EngineTab::from_session(session, engine)?;
    let (href, attr) = tab.href_for_ref(target).await?;
    let Some(href) = href else {
        let tab_id = tab.tab_id();
        let recorded = session.downloads.len();
        let mut tab = EngineTab::from_session(session, engine)?;
        let outcome = tab.act(target, &ActionOp::Click {
            modifiers: Vec::new(), force: false, trial: false, button: None, click_count: None,
        }, settle_timeout, sem_opts).await?;
        if let Some(diagnostic) = outcome.diagnostic {
            return Err(diagnostic);
        }
        let mut sources = vec![tab_id];
        if let Some(id) = EngineTab::open_popup_targets(session, outcome.popups, max_tabs, default_viewport).await {
            sources.push(id);
        }
        let deadline = tokio::time::Instant::now() + settle_timeout.max(Duration::from_secs(5));
        loop {
            collect_browser_downloads(session, Some(&sources)).await?;
            if session.downloads.len() > recorded {
                return copy_captured_download(session, recorded, out);
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(diag(DiagnosticCode::SettleTimeout, "no browser download completed after clicking target"));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let resolved_url = resolve_href(&tab.url(), &href);
    if let Some(index) = session.downloads[first_new..]
        .iter()
        .position(|record| record.url == resolved_url)
        .map(|index| index + first_new)
    {
        return copy_captured_download(session, index, out);
    }
    let (mime, bytes, cd, final_url) = if let Some((mime, bytes)) = decode_data_uri(&resolved_url) {
        (mime, bytes, None, resolved_url.clone())
    } else if resolved_url.starts_with("blob:") {
        let (mime, bytes) = EngineTab::from_session(session, engine)?
            .blob_download(&resolved_url)
            .await?;
        (mime, bytes, None, resolved_url.clone())
    } else {
        session
            .net
            .policy()
            .check("GET", &resolved_url)
            .map_err(|reason| diag(DiagnosticCode::BlockedByGuardrail, reason))?;
        let mut headers = Vec::new();
        inherit_browser_cookies(session, engine, &resolved_url, &mut headers).await?;
        let resp = session
            .net
            .fetch("GET", &resolved_url, &headers, None)
            .await
            .map_err(|e| {
                let code = if matches!(e, farsite_net::NetError::PolicyBlocked(_)) {
                    DiagnosticCode::BlockedByGuardrail
                } else {
                    DiagnosticCode::Detached
                };
                diag(code, format!("download failed: {e}"))
            })?;
        if !(200..300).contains(&resp.status) {
            return Err(diag(
                DiagnosticCode::Detached,
                format!("download failed: HTTP {}", resp.status),
            ));
        }
        let cd = resp
            .headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
            .map(|(_, v)| v.clone());
        (
            resp.content_type
                .unwrap_or_else(|| "application/octet-stream".into()),
            resp.body,
            cd,
            resp.final_url,
        )
    };
    let filename = infer_download_filename(attr.as_deref(), cd.as_deref(), &final_url);
    let id = session.alloc_download_id();
    let path = persist_download(&session.id, id, &filename, &bytes, out)?;
    let record = build_download_record(id, final_url, filename, mime, &bytes, Some(path));
    session.downloads.push(record.clone());
    Ok(record)
}

fn copy_captured_download(
    session: &mut Session,
    index: usize,
    out: Option<&str>,
) -> Result<DownloadRecord, ActionDiagnostic> {
    let record = &mut session.downloads[index];
    if let (Some(out), Some(saved)) = (out, &record.saved_path) {
        let bytes = std::fs::read(farsite_proto::normalize_os_path(saved)).map_err(|e| {
            diag(DiagnosticCode::Detached, format!("failed to read captured download: {e}"))
        })?;
        record.saved_path = Some(persist_download(
            &session.id, record.id, &record.filename, &bytes, Some(out),
        )?);
    }
    Ok(record.clone())
}

fn persist_download(
    session_id: &str,
    id: u64,
    filename: &str,
    bytes: &[u8],
    out: Option<&str>,
) -> Result<String, ActionDiagnostic> {
    let path = if let Some(out) = out {
        farsite_proto::normalize_os_path(out)
    } else {
        let session_hash = crate::crypto::sha256_hex(session_id.as_bytes());
        let nonce =
            crate::crypto::random_bytes::<16>().map_err(|e| diag(DiagnosticCode::Detached, e))?;
        let nonce = crate::crypto::sha256_hex(&nonce);
        let nonce = &nonce[..24];
        let session_hash = &session_hash[..24];
        let dir = std::env::temp_dir().join(format!(
            "farsite-download-{}-{session_hash}-{id}-{nonce}",
            std::process::id()
        ));
        crate::crypto::create_owner_only_dir(&dir).map_err(|e| {
            diag(
                DiagnosticCode::Detached,
                format!("failed to create download directory: {e}"),
            )
        })?;
        dir.join(filename)
    };
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        crate::crypto::create_owner_only_dir(parent).map_err(|e| {
            diag(
                DiagnosticCode::Detached,
                format!("failed to create download directory: {e}"),
            )
        })?;
    }
    crate::crypto::write_owner_only_file(&path, bytes, false).map_err(|e| {
        diag(
            DiagnosticCode::Detached,
            format!("failed to write download: {e}"),
        )
    })?;
    Ok(farsite_proto::format_display_path(&path))
}

// Send browser cookies only for the exact requested URL. Avoid widening their
// domain/path scope by importing them into the HTTP client's persistent jar.
async fn inherit_browser_cookies(
    session: &mut Session,
    engine: EngineKind,
    url: &str,
    headers: &mut Vec<(String, String)>,
) -> Result<(), ActionDiagnostic> {
    if !url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"))
        || headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("cookie"))
    {
        return Ok(());
    }
    let Ok(mut tab) = EngineTab::from_session(session, engine) else {
        return Ok(());
    };
    let cookies = tab.cookies_for_url(url).await?;
    if !cookies.is_empty() {
        let value = cookies
            .into_iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect::<Vec<_>>()
            .join("; ");
        headers.push(("Cookie".into(), value));
    }
    Ok(())
}

fn http_history(net: &farsite_net::NetClient) -> Vec<Value> {
    let mut history = crate::engine_tab::http_network_history_json(net, false);
    for exchange in &mut history {
        if let Some(id) = exchange["id"].as_u64() {
            exchange["id"] = json!(HTTP_REQUEST_ID_BASE + id);
        }
    }
    history
}
