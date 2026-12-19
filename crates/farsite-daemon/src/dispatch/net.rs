//! Unified cross-engine network inspection, route mocking, HAR export, API tools, and downloads.

use super::{diag, engine_label};
use crate::api_tools::{evaluate_assertions, interpolate_vars, parse_env_file};
use crate::downloads::{
    build_download_record, decode_data_uri, infer_download_filename, resolve_href,
};
use crate::engine_tab::EngineTab;
use crate::har::{parse_har_to_mocks, sanitize_har_json};
use crate::session_state::Session;
use farsite_net::MockRule;
use farsite_proto::{
    DiagnosticCode, DownloadOp, EmulateConfig, EngineKind, EnvOp, IpcCommand, IpcRequest,
    IpcResponse, NetOp,
};
use farsite_scan::{
    scan_page_and_network, synthesize_api_actions, synthesize_api_actions_from_exchanges,
};
use farsite_semantic::SemanticOptions;
use serde_json::{Value, json};

const HTTP_REQUEST_ID_BASE: u64 = 1 << 40;

pub(super) async fn dispatch_net_cmd(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Har { path, scrub_pii } => {
            let net = session.net.clone();
            let eng = engine_label(engine);
            let mut har = match EngineTab::from_session(session, engine) {
                Ok(mut tab) => tab.har_json().await,
                Err(_) => crate::engine_tab::http_har_json(&net),
            };
            sanitize_har_json(&mut har, *scrub_pii);
            let count = har["log"]["entries"].as_array().map_or(0, Vec::len);
            let norm = farsite_proto::normalize_os_path(path);
            if let Some(parent) = norm.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            Some(
                match std::fs::write(
                    &norm,
                    serde_json::to_string_pretty(&har).unwrap_or_default(),
                ) {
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
            let inline = match EngineTab::from_session(session, engine) {
                Ok(mut t) => t.inline_scripts().await,
                Err(_) => Vec::new(),
            };
            let report = scan_page_and_network(&inline, &session.net)
                .filtered(*endpoints, *routes, *graphql);
            Some(IpcResponse::Json {
                value: serde_json::to_value(report).unwrap_or_default(),
            })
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
            inherit_browser_cookies(session, engine, &action.sample_url).await;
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
            inherit_browser_cookies(session, engine, &resolved_url).await;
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
            Ok(mut tab) => match tab.curl_for_request(*request_id).await {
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
            session.net.add_mock(rule.clone());
            if let Ok(mut tab) = EngineTab::from_session(session, engine)
                && let Err(d) = tab.add_mock(rule).await
            {
                return IpcResponse::Error { diagnostic: d };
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
        } => {
            let rule = MockRule::new(
                url_pattern.clone(),
                *status,
                "application/json",
                body.as_bytes().to_vec(),
            )
            .with_action(*action)
            .with_stage(*stage)
            .with_patch_json(patch_json.clone())
            .with_replace_body(replace_body.clone())
            .with_extra_headers(set_headers.clone())
            .with_delay_ms(*delay_ms);
            session.net.add_mock(rule.clone());
            if let Ok(mut tab) = EngineTab::from_session(session, engine)
                && let Err(d) = tab.add_mock(rule).await
            {
                return IpcResponse::Error { diagnostic: d };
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
            let mut removed = session.net.unroute(url_pattern.as_deref());
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                removed = removed.max(tab.unroute(url_pattern.as_deref()).await);
            }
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
            session.net.set_extra_headers(headers.clone());
            let merged = session.net.extra_headers();
            let total = session.net.extra_headers().len();
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                tab.set_extra_headers(merged).await;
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
            session.net.clear_extra_headers();
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                tab.set_extra_headers(Vec::new()).await;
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
            for rule in &rules {
                session.net.add_mock(rule.clone());
            }
            if *strict {
                session.net.set_offline(true);
            }
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                for rule in rules {
                    let _ = tab.add_mock(rule).await;
                }
                if *strict {
                    let _ = tab
                        .emulate(
                            &EmulateConfig {
                                offline: Some(true),
                                ..EmulateConfig::default()
                            },
                            SemanticOptions::default(),
                        )
                        .await;
                }
            }
            IpcResponse::Json {
                value: json!({
                    "replayed_har": farsite_proto::format_display_path(&norm),
                    "rules_loaded": loaded,
                    "entries_skipped": skipped,
                    "ignore_params": ignore_params,
                    "scrub_pii": scrub_pii,
                    "strict": strict,
                    "strict_offline": strict,
                }),
            }
        }
    }
}

pub(super) async fn dispatch_download(
    session: &mut Session,
    engine: EngineKind,
    op: &DownloadOp,
) -> IpcResponse {
    match op {
        DownloadOp::List => IpcResponse::Json {
            value: json!({
                "session": session.id,
                "count": session.downloads.len(),
                "downloads": session.downloads,
            }),
        },
        DownloadOp::Trigger { target, out } => {
            let (resolved_url, dl_attr) = match EngineTab::from_session(session, engine) {
                Ok(tab) => match tab.href_for_ref(*target).await {
                    Ok((Some(href), dl)) => (resolve_href(&tab.url(), &href), dl),
                    Ok((None, _)) => {
                        return IpcResponse::Error {
                            diagnostic: diag(
                                DiagnosticCode::Detached,
                                format!("ref {target} has no downloadable href attribute"),
                            ),
                        };
                    }
                    Err(d) => return IpcResponse::Error { diagnostic: d },
                },
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let (bytes, mime, cd) = if let Some((m, b)) = decode_data_uri(&resolved_url) {
                (b, m, None)
            } else {
                match session.net.get(&resolved_url).await {
                    Ok(resp) => {
                        let mime = resp
                            .headers
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                            .map(|(_, v)| v.clone())
                            .unwrap_or_else(|| "application/octet-stream".into());
                        let cd = resp
                            .headers
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("content-disposition"))
                            .map(|(_, v)| v.clone());
                        (resp.body, mime, cd)
                    }
                    Err(e) => {
                        let code = if e.to_string().contains("policy") {
                            DiagnosticCode::BlockedByGuardrail
                        } else {
                            DiagnosticCode::Detached
                        };
                        return IpcResponse::Error {
                            diagnostic: diag(code, format!("download failed: {e}")),
                        };
                    }
                }
            };
            let filename =
                infer_download_filename(dl_attr.as_deref(), cd.as_deref(), &resolved_url);
            let saved_path = if let Some(p) = out {
                let norm = farsite_proto::normalize_os_path(p);
                if let Some(parent) = norm.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                if let Err(e) = std::fs::write(&norm, &bytes) {
                    return IpcResponse::Error {
                        diagnostic: diag(
                            DiagnosticCode::Detached,
                            format!("failed to write download to {}: {e}", norm.display()),
                        ),
                    };
                }
                Some(farsite_proto::format_display_path(&norm))
            } else {
                None
            };
            let dl_id = session.alloc_download_id();
            let record =
                build_download_record(dl_id, resolved_url, filename, mime, &bytes, saved_path);
            session.downloads.push(record.clone());
            IpcResponse::Json {
                value: serde_json::to_value(record).unwrap_or_default(),
            }
        }
    }
}

// Only import cookies valid for the requested host. The HTTP cookie jar enforces
// path, secure transport, and domain rules again when following redirects.
async fn inherit_browser_cookies(session: &mut Session, engine: EngineKind, url: &str) {
    let Ok(parsed) = url::Url::parse(url) else {
        return;
    };
    let Some(host) = parsed.host_str() else {
        return;
    };
    let Ok(mut tab) = EngineTab::from_session(session, engine) else {
        return;
    };
    let Ok(cookies) = tab.get_cookies_raw().await else {
        return;
    };
    for cookie in cookies {
        if cookie.get("partitionKey").is_some() {
            continue;
        }
        let (Some(name), Some(value), Some(domain), Some(path)) = (
            cookie["name"].as_str(),
            cookie["value"]
                .as_str()
                .or_else(|| cookie["value"]["value"].as_str()),
            cookie["domain"].as_str(),
            cookie["path"].as_str(),
        ) else {
            continue;
        };
        let domain_name = domain.trim_start_matches('.');
        let is_domain_cookie = domain.starts_with('.');
        if host != domain_name && (!is_domain_cookie || !host.ends_with(domain)) {
            continue;
        }
        if [name, value, path, domain]
            .iter()
            .any(|part| part.contains([';', '\r', '\n']))
        {
            continue;
        }
        let mut scoped = format!("{name}={value}; Path={path}");
        if is_domain_cookie {
            scoped.push_str(&format!("; Domain={domain}"));
        }
        if cookie["secure"] == true {
            scoped.push_str("; Secure");
        }
        if cookie["httpOnly"] == true {
            scoped.push_str("; HttpOnly");
        }
        session.net.import_scoped_cookie(url, &scoped);
    }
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
