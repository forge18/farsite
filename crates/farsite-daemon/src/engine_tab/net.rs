//! Unified cross-engine networking, route interception, diagnostics, HAR 1.2, and security inputs.

use super::{EngineTab, diag};
use crate::api_tools::format_exchange_as_curl;
use crate::page_audit::{SecurityCookie, SecurityExchange};
use farsite_js::JsEngine;
use farsite_net::{MockRule, NetClient};
use farsite_proto::{ActionDiagnostic, DiagnosticCode, SnapshotRef};
use farsite_scan::CapturedApiExchange;
use serde_json::{Value, json};
use std::collections::BTreeMap;

impl<'a> EngineTab<'a> {
    pub async fn security_inputs(
        &mut self,
        net: &NetClient,
        partitioned_cookies: &[(String, String, String)],
    ) -> (Vec<SecurityExchange>, Vec<SecurityCookie>) {
        match self {
            Self::Native(_) => {
                let exchanges = net.map_history(|e| SecurityExchange {
                    url: e.final_url.clone(),
                    status: e.status,
                    response_headers: e.headers.clone(),
                });
                let cookies = partitioned_cookies
                    .iter()
                    .map(|(k, _, _)| SecurityCookie {
                        name: k.clone(),
                        http_only: false,
                        secure: false,
                        same_site: None,
                    })
                    .collect();
                (exchanges, cookies)
            }
            Self::Chrome(t) => {
                let exchanges = t
                    .network_history()
                    .await
                    .into_iter()
                    .map(|e| SecurityExchange {
                        url: e.url,
                        status: e.status,
                        response_headers: e.response_headers,
                    })
                    .collect();
                let cookies = parse_cookie_values(t.get_cookies().await.unwrap_or_default());
                (exchanges, cookies)
            }
            Self::Firefox(t) => {
                let exchanges = t
                    .network_history()
                    .await
                    .into_iter()
                    .map(|e| SecurityExchange {
                        url: e.url,
                        status: e.status,
                        response_headers: e.response_headers,
                    })
                    .collect();
                let cookies = parse_cookie_values(t.get_cookies().await.unwrap_or_default());
                (exchanges, cookies)
            }
            Self::WebKit(t) => {
                let exchanges = t
                    .network_history()
                    .await
                    .into_iter()
                    .map(|e| SecurityExchange {
                        url: e.url,
                        status: e.status,
                        response_headers: e.response_headers,
                    })
                    .collect();
                let cookies = parse_cookie_values(t.get_cookies().await.unwrap_or_default());
                (exchanges, cookies)
            }
        }
    }

    pub async fn route_hits(
        &mut self,
        net: &NetClient,
        url_pattern: Option<&str>,
    ) -> BTreeMap<String, usize> {
        match self {
            Self::Native(_) => net.route_hits(url_pattern),
            Self::Chrome(t) => t.route_hits(url_pattern).await,
            Self::Firefox(t) => t.route_hits(url_pattern).await,
            Self::WebKit(t) => t.route_hits(url_pattern).await,
        }
    }

    pub async fn captured_api_exchanges(&mut self, net: &NetClient) -> Vec<CapturedApiExchange> {
        match self {
            Self::Native(_) => net
                .history()
                .into_iter()
                .map(|e| CapturedApiExchange {
                    method: e.method,
                    url: e.final_url,
                    content_type: e.content_type,
                    request_headers: e.request_headers,
                    response_headers: e.headers,
                })
                .collect(),
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| CapturedApiExchange {
                    method: e.method,
                    url: e.url,
                    content_type: e.mime_type,
                    request_headers: e.request_headers,
                    response_headers: e.response_headers,
                })
                .collect(),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| CapturedApiExchange {
                    method: e.method,
                    url: e.url,
                    content_type: e.mime_type,
                    request_headers: e.request_headers,
                    response_headers: e.response_headers,
                })
                .collect(),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| CapturedApiExchange {
                    method: e.method,
                    url: e.url,
                    content_type: e.mime_type,
                    request_headers: e.request_headers,
                    response_headers: e.response_headers,
                })
                .collect(),
        }
    }

    pub async fn inline_scripts(&mut self) -> Vec<String> {
        match self {
            Self::Native(t) => t.doc.borrow().inline_scripts(),
            Self::Chrome(t) => t.inline_scripts().await,
            Self::Firefox(t) => t.inline_scripts().await,
            Self::WebKit(t) => t
                .eval("JSON.stringify(Array.from(document.querySelectorAll('script:not([src])')).map(s => s.textContent || ''))")
                .await
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<String>>(&s).ok())
                .unwrap_or_default(),
        }
    }

    pub async fn diagnostics(&mut self, net: &NetClient) -> Value {
        match self {
            Self::Native(t) => {
                let failed: Vec<Value> = net
                    .failed_requests()
                    .into_iter()
                    .map(|e| json!({ "id": e.id, "url": e.final_url, "status": e.status }))
                    .collect();
                let logs: Vec<Value> = t
                    .js
                    .console_logs()
                    .into_iter()
                    .map(|c| json!({ "level": c.level, "message": c.message }))
                    .collect();
                json!({
                    "console": logs,
                    "js_errors": t.js.js_errors(),
                    "failed_requests": failed,
                })
            }
            Self::Chrome(t) => t.diagnostics().await,
            Self::Firefox(t) => t.diagnostics().await,
            Self::WebKit(t) => t.diagnostics().await,
        }
    }

    pub fn perf_metrics(&self, session_id: &str, est_mem: usize, net: &NetClient) -> Value {
        match self {
            Self::Native(t) => {
                let d = t.doc.borrow();
                json!({
                    "session": session_id,
                    "engine": "native",
                    "tab_id": t.id,
                    "generation": d.generation(),
                    "dom_nodes": d.all_element_ids().len(),
                    "regions": t.graph.regions().len(),
                    "attached": t.attached,
                    "estimated_mem_bytes": est_mem,
                    "in_flight_requests": net.in_flight_count(),
                    "pending_timers": t.js.pending_timer_count(),
                    "pending_fetches": t.js.pending_fetch_count(),
                    "total_requests": net.history_len(),
                })
            }
            Self::Chrome(t) => json!({
                "session": session_id,
                "engine": "chrome",
                "tab_id": t.id,
                "generation": t.generation(),
                "dom_nodes": t.snapshot().nodes.len(),
                "frames": t.snapshot().frames.len(),
                "regions": t.graph().regions().len(),
                "attached": t.attached,
            }),
            Self::Firefox(t) => json!({
                "session": session_id,
                "engine": "firefox",
                "tab_id": t.id,
                "generation": t.generation(),
                "dom_nodes": t.snapshot().nodes.len(),
                "frames": t.snapshot().frames.len(),
                "regions": t.graph().regions().len(),
                "attached": t.attached,
            }),
            Self::WebKit(t) => json!({
                "session": session_id,
                "engine": "webkit",
                "tab_id": t.id,
                "generation": t.generation(),
                "dom_nodes": t.snapshot().nodes.len(),
                "frames": t.snapshot().frames.len(),
                "regions": t.graph().regions().len(),
                "attached": t.attached,
            }),
        }
    }

    pub fn in_flight_count(&self, net: &NetClient) -> usize {
        match self {
            Self::Native(t) => net.in_flight_count() + t.js.pending_fetch_count(),
            Self::Chrome(t) => t.in_flight_count(),
            Self::Firefox(t) => t.in_flight_count(),
            Self::WebKit(_) => 0,
        }
    }

    pub async fn network_events(&mut self, net: &NetClient) -> Vec<(String, u16)> {
        match self {
            Self::Native(_) => net.map_history(|e| (e.final_url.clone(), e.status)),
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.url, e.status))
                .collect(),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.url, e.status))
                .collect(),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.url, e.status))
                .collect(),
        }
    }

    pub async fn last_failed_request(&mut self, net: &NetClient) -> Option<String> {
        match self {
            Self::Native(_) => net
                .failed_requests()
                .into_iter()
                .last()
                .map(|e| format!("{} {} -> {}", e.method, e.final_url, e.status)),
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .rev()
                .find(|e| e.failed || e.status >= 400)
                .map(|e| format!("{} {} -> {}", e.method, e.url, e.status)),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .rev()
                .find(|e| e.failed || e.status >= 400)
                .map(|e| format!("{} {} -> {}", e.method, e.url, e.status)),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .rev()
                .find(|e| e.failed || e.status >= 400)
                .map(|e| format!("{} {} -> {}", e.method, e.url, e.status)),
        }
    }

    pub async fn network_history_json(&mut self, net: &NetClient, only_failed: bool) -> Vec<Value> {
        match self {
            Self::Native(_) => native_network_history_json(net, only_failed),
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .filter(|e| !only_failed || e.failed || e.status >= 400)
                .filter_map(|e| serde_json::to_value(e).ok())
                .collect(),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .filter(|e| !only_failed || e.failed || e.status >= 400)
                .filter_map(|e| serde_json::to_value(e).ok())
                .collect(),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .filter(|e| !only_failed || e.failed || e.status >= 400)
                .filter_map(|e| serde_json::to_value(e).ok())
                .collect(),
        }
    }

    pub async fn network_inspect(&mut self, net: &NetClient, request_id: u64) -> Option<Value> {
        match self {
            Self::Native(_) => native_network_inspect(net, request_id),
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|x| x.id == request_id)
                .map(|e| {
                    json!({
                        "id": e.id,
                        "method": e.method,
                        "url": e.url,
                        "status": e.status,
                        "http_version": e.http_version,
                        "mime_type": e.mime_type,
                        "request_headers": farsite_net::redact_headers(&e.request_headers),
                        "request_body": e.request_body,
                        "response_headers": farsite_net::redact_headers(&e.response_headers),
                        "mocked": e.mocked,
                        "failed": e.failed,
                    })
                }),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|x| x.id == request_id)
                .map(|e| {
                    json!({
                        "id": e.id,
                        "method": e.method,
                        "url": e.url,
                        "status": e.status,
                        "http_version": e.http_version,
                        "mime_type": e.mime_type,
                        "request_headers": farsite_net::redact_headers(&e.request_headers),
                        "request_body": e.request_body,
                        "response_headers": farsite_net::redact_headers(&e.response_headers),
                        "failed": e.failed,
                    })
                }),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|x| x.id == request_id)
                .map(|mut e| {
                    e.request_headers = farsite_net::redact_headers(&e.request_headers);
                    e.response_headers = farsite_net::redact_headers(&e.response_headers);
                    serde_json::to_value(e).unwrap_or_default()
                }),
        }
    }

    pub async fn response_body(
        &mut self,
        net: &NetClient,
        request_id: u64,
    ) -> Result<String, ActionDiagnostic> {
        match self {
            Self::Native(_) => native_response_body(net, request_id),
            Self::Chrome(t) => t
                .get_response_body(request_id)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .get_response_body(request_id)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .get_response_body(request_id)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn curl_for_request(
        &mut self,
        net: &NetClient,
        request_id: u64,
        include_auth: bool,
    ) -> Result<String, ActionDiagnostic> {
        match self {
            Self::Native(_) => native_curl_for_request(net, request_id, include_auth),
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|e| e.id == request_id)
                .map(|ex| {
                    format!(
                        "curl -X {} '{}'",
                        ex.method,
                        farsite_net::redact_url_credentials(&ex.url)
                    )
                })
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        format!("request id {request_id} not found"),
                    )
                }),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|e| e.id == request_id)
                .map(|ex| {
                    format!(
                        "curl -X {} '{}'",
                        ex.method,
                        farsite_net::redact_url_credentials(&ex.url)
                    )
                })
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        format!("request id {request_id} not found"),
                    )
                }),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|e| e.id == request_id)
                .map(|ex| {
                    format!(
                        "curl -X {} '{}'",
                        ex.method,
                        farsite_net::redact_url_credentials(&ex.url)
                    )
                })
                .ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        format!("request id {request_id} not found"),
                    )
                }),
        }
    }

    pub async fn add_mock(&mut self, rule: MockRule) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Native(_) => Ok(()),
            Self::Chrome(t) => t
                .add_mock(rule)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .add_mock(rule)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .add_mock(rule)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn list_mocks(&self, net: &NetClient) -> Vec<MockRule> {
        match self {
            Self::Native(_) => net.mocks(),
            Self::Chrome(t) => t.list_mocks().await,
            Self::Firefox(t) => t.list_mocks().await,
            Self::WebKit(_) => net.mocks(),
        }
    }

    pub async fn unroute(&mut self, url_pattern: Option<&str>) -> usize {
        match self {
            Self::Native(_) => 0,
            Self::Chrome(t) => t.unroute(url_pattern).await,
            Self::Firefox(t) => t.unroute(url_pattern).await,
            Self::WebKit(t) => t.unroute(url_pattern).await,
        }
    }

    pub async fn set_extra_headers(&mut self, headers: Vec<(String, String)>) {
        match self {
            Self::Native(_) => {}
            Self::Chrome(t) => {
                let _ = t.set_extra_headers(&headers).await;
            }
            Self::Firefox(t) => {
                let _ = t.set_extra_headers(&headers).await;
            }
            Self::WebKit(t) => {
                let _ = t.set_extra_headers(headers).await;
            }
        }
    }

    pub async fn href_for_ref(
        &self,
        target: SnapshotRef,
    ) -> Result<(Option<String>, Option<String>), ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let d = t.doc.borrow();
                let nid = d.resolve_ref(target).map_err(|e| {
                    diag(DiagnosticCode::StaleRef, e.to_string())
                })?;
                Ok((
                    d.attr_value(nid, "href").map(ToString::to_string),
                    d.attr_value(nid, "download").map(ToString::to_string),
                ))
            }
            Self::Chrome(t) => t.href_for_ref(target).await,
            Self::Firefox(t) => t.href_for_ref(target).await,
            Self::WebKit(t) => {
                let node = t
                    .snapshot()
                    .nodes
                    .iter()
                    .find(|n| n.id == target.node_id)
                    .ok_or_else(|| {
                        diag(
                            DiagnosticCode::StaleRef,
                            format!("ref {target} not found in snapshot"),
                        )
                    })?;
                Ok((
                    node.attr("href").map(ToString::to_string),
                    node.attr("download").map(ToString::to_string),
                ))
            }
        }
    }

    pub async fn har_json(&mut self, net: &NetClient) -> Value {
        match self {
            Self::Native(_) => native_har_json(net),
            Self::Chrome(t) => t.har_json().await,
            Self::Firefox(t) => t.har_json().await,
            Self::WebKit(t) => t.har_json().await,
        }
    }
}

/// Return Native `NetClient` request history formatted for `net list` / `net failed`.
pub(crate) fn native_network_history_json(net: &NetClient, only_failed: bool) -> Vec<Value> {
    net.filter_map_history(|e| {
        if only_failed && !e.failed && e.status < 400 {
            return None;
        }
        Some(json!({
            "id": e.id,
            "method": e.method,
            "url": e.final_url,
            "status": e.status,
            "http_version": e.http_version,
            "mocked": e.mocked,
            "failed": e.failed,
            "bytes": e.body.len(),
            "duration_ms": e.duration_ms,
        }))
    })
}

/// Return the captured response body text for a Native `NetClient` exchange ID.
pub(crate) fn native_response_body(
    net: &NetClient,
    request_id: u64,
) -> Result<String, ActionDiagnostic> {
    net.get_exchange(request_id)
        .map(|e| e.body_text())
        .ok_or_else(|| {
            diag(
                DiagnosticCode::Detached,
                format!("request id {request_id} not found"),
            )
        })
}

/// Format a Native `NetClient` exchange ID as a shell-escaped `curl` command.
pub(crate) fn native_curl_for_request(
    net: &NetClient,
    request_id: u64,
    include_auth: bool,
) -> Result<String, ActionDiagnostic> {
    net.get_exchange(request_id)
        .map(|ex| format_exchange_as_curl(&ex, include_auth))
        .ok_or_else(|| {
            diag(
                DiagnosticCode::Detached,
                format!("request id {request_id} not found"),
            )
        })
}

/// Inspect a Native `NetClient` exchange with sensitive request/response headers redacted.
pub(crate) fn native_network_inspect(net: &NetClient, request_id: u64) -> Option<Value> {
    net.get_exchange(request_id).map(|e| {
        json!({
            "id": e.id,
            "method": e.method,
            "url": e.final_url,
            "status": e.status,
            "http_version": e.http_version,
            "content_type": e.content_type,
            "request_headers": farsite_net::redact_headers(&e.request_headers),
            "request_body": e.request_body,
            "response_headers": farsite_net::redact_headers(&e.headers),
            "response_bytes": e.body.len(),
            "mocked": e.mocked,
            "failed": e.failed,
            "duration_ms": e.duration_ms,
        })
    })
}

/// Build a HAR 1.2 JSON object from the Native `NetClient` history via `farsite_runtime::build_har_json`.
pub(crate) fn native_har_json(net: &NetClient) -> Value {
    let history = net.history();
    let entries: Vec<farsite_runtime::HarNetEntry> = history
        .iter()
        .map(|e| farsite_runtime::HarNetEntry {
            method: e.method.clone(),
            url: e.url.clone(),
            status: e.status,
            http_version: e.http_version.clone(),
            mime_type: e.content_type.clone(),
            request_headers: e.request_headers.clone(),
            response_headers: e.headers.clone(),
            body_text: (e.body.len() <= 512 * 1024).then(|| e.body_text()),
            duration_ms: Some(e.duration_ms),
        })
        .collect();
    let mut har = farsite_runtime::build_har_json("farsite", &entries);
    if let Some(arr) = har["log"]["entries"].as_array_mut() {
        for (item, raw) in arr.iter_mut().zip(history.iter()) {
            item["response"]["content"]["size"] = json!(raw.body.len());
        }
    }
    har
}

fn parse_cookie_values(raw: Vec<Value>) -> Vec<SecurityCookie> {
    raw.into_iter()
        .map(|c| SecurityCookie {
            name: c["name"].as_str().unwrap_or("").to_string(),
            http_only: c["httpOnly"].as_bool().unwrap_or(false),
            secure: c["secure"].as_bool().unwrap_or(false),
            same_site: c["sameSite"].as_str().map(ToString::to_string),
        })
        .collect()
}
