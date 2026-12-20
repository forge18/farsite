//! Unified cross-engine networking, route interception, diagnostics, HAR 1.2, and security inputs.

use super::{EngineTab, diag};
use crate::api_tools::{format_exchange_as_curl, format_request_as_curl};
use crate::page_audit::{SecurityCookie, SecurityExchange};
use crate::session_state::Session;
use base64::Engine as _;
use farsite_net::{MockRule, NetClient};
use farsite_proto::{ActionDiagnostic, DiagnosticCode, EngineKind, SnapshotRef};
use farsite_scan::CapturedApiExchange;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

impl<'a> EngineTab<'a> {
    pub async fn security_inputs(&mut self) -> (Vec<SecurityExchange>, Vec<SecurityCookie>) {
        match self {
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

    pub async fn route_hits(&mut self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
        match self {
            Self::Chrome(t) => t.route_hits(url_pattern).await,
            Self::Firefox(t) => t.route_hits(url_pattern).await,
            Self::WebKit(t) => t.route_hits(url_pattern).await,
        }
    }

    pub async fn captured_api_exchanges(&mut self) -> Vec<CapturedApiExchange> {
        match self {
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

    pub async fn diagnostics(&mut self) -> Value {
        match self {
            Self::Chrome(t) => t.diagnostics().await,
            Self::Firefox(t) => t.diagnostics().await,
            Self::WebKit(t) => t.diagnostics().await,
        }
    }

    pub fn perf_metrics(&self, session_id: &str, est_mem: usize) -> Value {
        match self {
            Self::Chrome(t) => json!({
                "session": session_id,
                "estimated_mem_bytes": est_mem,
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
                "estimated_mem_bytes": est_mem,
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
                "estimated_mem_bytes": est_mem,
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

    pub fn in_flight_count(&self) -> usize {
        match self {
            Self::Chrome(t) => t.in_flight_count(),
            Self::Firefox(t) => t.in_flight_count(),
            Self::WebKit(_) => 0,
        }
    }

    pub async fn network_events(&mut self) -> Vec<(String, u16)> {
        match self {
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.url, if e.failed && e.status < 400 { 0 } else { e.status }))
                .collect(),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.url, if e.failed && e.status < 400 { 0 } else { e.status }))
                .collect(),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.url, if e.failed && e.status < 400 { 0 } else { e.status }))
                .collect(),
        }
    }

    pub(crate) async fn network_event_records(&mut self) -> Vec<(u64, String, u16, bool)> {
        match self {
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.id, e.url, e.status, e.failed))
                .collect(),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.id, e.url, e.status, e.failed))
                .collect(),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .map(|e| (e.id, e.url, e.status, e.failed))
                .collect(),
        }
    }

    pub async fn network_events_after(&mut self, cursor: u64) -> (u64, Vec<(String, u16)>) {
        let events = self.network_event_records().await;
        let latest = events.iter().map(|(id, _, _, _)| *id).max().unwrap_or(cursor).max(cursor);
        let fresh = events.into_iter()
            .filter(|(id, _, _, _)| *id > cursor)
            .map(|(_, url, status, failed)| (url, if failed && status < 400 { 0 } else { status }))
            .collect();
        (latest, fresh)
    }

    pub(crate) async fn completed_network_events_after(&mut self, cursor: u64) -> Vec<(String, u16)> {
        self.network_event_records().await.into_iter()
            .filter(|(id, _, status, failed)| *id > cursor && (*status > 0 || *failed))
            .map(|(_, url, status, failed)| (url, if failed && status < 400 { 0 } else { status }))
            .collect()
    }

    pub async fn last_failed_request(&mut self) -> Option<String> {
        match self {
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .rev()
                .find(|e| e.failed || e.status == 0 || e.status >= 400)
                .map(|e| format!("{} {} -> {}", e.method, e.url, e.status)),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .rev()
                .find(|e| e.failed || e.status == 0 || e.status >= 400)
                .map(|e| format!("{} {} -> {}", e.method, e.url, e.status)),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .rev()
                .find(|e| e.failed || e.status == 0 || e.status >= 400)
                .map(|e| format!("{} {} -> {}", e.method, e.url, e.status)),
        }
    }

    pub async fn network_history_json(&mut self, only_failed: bool) -> Vec<Value> {
        match self {
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .filter(|e| !only_failed || e.failed || e.status == 0 || e.status >= 400)
                .filter_map(|mut e| {
                    e.request_headers = farsite_net::redact_headers(&e.request_headers);
                    e.response_headers = farsite_net::redact_headers(&e.response_headers);
                    serde_json::to_value(e).ok()
                })
                .collect(),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .filter(|e| !only_failed || e.failed || e.status == 0 || e.status >= 400)
                .filter_map(|mut e| {
                    e.request_headers = farsite_net::redact_headers(&e.request_headers);
                    e.response_headers = farsite_net::redact_headers(&e.response_headers);
                    serde_json::to_value(e).ok()
                })
                .collect(),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .filter(|e| !only_failed || e.failed || e.status == 0 || e.status >= 400)
                .filter_map(|mut e| {
                    e.request_headers = farsite_net::redact_headers(&e.request_headers);
                    e.response_headers = farsite_net::redact_headers(&e.response_headers);
                    serde_json::to_value(e).ok()
                })
                .collect(),
        }
    }

    pub async fn network_inspect(&mut self, request_id: u64) -> Option<Value> {
        match self {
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

    pub async fn response_body(&mut self, request_id: u64) -> Result<String, ActionDiagnostic> {
        match self {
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
        request_id: u64,
        include_auth: bool,
    ) -> Result<String, ActionDiagnostic> {
        let command = match self {
            Self::Chrome(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|e| e.id == request_id)
                .map(|e| {
                    format_request_as_curl(
                        &e.method,
                        &e.url,
                        &e.request_headers,
                        e.request_body.as_deref(),
                        include_auth,
                    )
                }),
            Self::Firefox(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|e| e.id == request_id)
                .map(|e| {
                    format_request_as_curl(
                        &e.method,
                        &e.url,
                        &e.request_headers,
                        e.request_body.as_deref(),
                        include_auth,
                    )
                }),
            Self::WebKit(t) => t
                .network_history()
                .await
                .into_iter()
                .find(|e| e.id == request_id)
                .map(|e| {
                    format_request_as_curl(
                        &e.method,
                        &e.url,
                        &e.request_headers,
                        e.request_body.as_deref(),
                        include_auth,
                    )
                }),
        };
        command.ok_or_else(|| {
            diag(
                DiagnosticCode::Detached,
                format!("request id {request_id} not found"),
            )
        })
    }

    pub(crate) fn all_tabs(session: &'a mut Session) -> impl Iterator<Item = EngineTab<'a>> {
        session
            .chrome_tabs
            .values_mut()
            .map(EngineTab::Chrome)
            .chain(session.firefox_tabs.values_mut().map(EngineTab::Firefox))
            .chain(session.webkit_tabs.values_mut().map(EngineTab::WebKit))
    }

    pub async fn cookies_for_url(
        &mut self,
        url: &str,
    ) -> Result<Vec<(String, String)>, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .cookies_for_url(url)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .cookies_for_url(url)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => {
                let parsed = url::Url::parse(url)
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let cookies = t
                    .get_cookies()
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(cookies
                    .into_iter()
                    .filter_map(|cookie| {
                        let host = parsed.host_str()?;
                        let domain = cookie["domain"].as_str()?;
                        let path = cookie["path"].as_str().unwrap_or("/");
                        if !(host == domain.trim_start_matches('.')
                            || domain.starts_with('.') && host.ends_with(domain))
                            || !(parsed.path() == path
                                || parsed.path().strip_prefix(path).is_some_and(|suffix| {
                                    path.ends_with('/') || suffix.starts_with('/')
                                }))
                            || (cookie["secure"] == true && parsed.scheme() != "https")
                        {
                            return None;
                        }
                        Some((
                            cookie["name"].as_str()?.to_owned(),
                            cookie["value"].as_str()?.to_owned(),
                        ))
                    })
                    .collect())
            }
        }
    }

    pub async fn script_urls(&mut self) -> Vec<String> {
        self.eval_js(
            "JSON.stringify(Array.from(document.scripts).filter(s => s.src).map(s => s.src))",
            None,
            Duration::from_secs(2),
        )
        .await
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
    }

    pub async fn raw_cdp(&self, method: &str, params: Value) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .raw_cdp(method, params)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            _ => Err(diag(
                DiagnosticCode::Detached,
                "raw CDP requires a Chrome tab",
            )),
        }
    }

    pub async fn raw_bidi(&self, method: &str, params: Value) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Firefox(t) => t
                .raw_bidi(method, params)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            _ => Err(diag(
                DiagnosticCode::Detached,
                "raw BiDi requires a Firefox tab",
            )),
        }
    }

    pub async fn workers(&self) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => Ok(json!(t.list_workers().await)),
            Self::Firefox(t) => Ok(json!(t.list_workers().await)),
            Self::WebKit(_) => Err(diag(
                DiagnosticCode::Detached,
                "worker inspection is unsupported on WebKit",
            )),
        }
    }

    pub async fn worker_eval(&self, id: &str, expr: &str) -> Result<String, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .eval_in_worker(id, expr)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .eval_in_worker(id, expr)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(_) => Err(diag(
                DiagnosticCode::Detached,
                "worker evaluation is unsupported on WebKit",
            )),
        }
    }

    pub async fn drain_downloads(&mut self) -> Vec<(String, String, std::path::PathBuf)> {
        match self {
            Self::Chrome(t) => t
                .drain_downloads()
                .await
                .into_iter()
                .map(|d| (d.url, d.suggested_filename, d.path))
                .collect(),
            Self::Firefox(t) => t
                .drain_downloads()
                .await
                .into_iter()
                .filter_map(|d| {
                    if d["status"] != "complete" {
                        return None;
                    }
                    let path = PathBuf::from(d["filepath"].as_str()?);
                    let name = d["suggestedFilename"]
                        .as_str()
                        .or_else(|| path.file_name()?.to_str())?;
                    Some((
                        d["url"].as_str().unwrap_or_default().to_owned(),
                        name.to_owned(),
                        path,
                    ))
                })
                .collect(),
            Self::WebKit(t) => t.downloads().await.into_iter().filter_map(|download| {
                if download["finished"] != true || !(download["error"].is_null() || download["error"] == "") {
                    return None;
                }
                let path = PathBuf::from(download["path"].as_str()?);
                let name = download["suggestedFilename"].as_str()
                    .or_else(|| path.file_name()?.to_str())?.to_owned();
                Some((download["url"].as_str().unwrap_or_default().to_owned(), name, path))
            }).collect(),
        }
    }

    /// Validate the browser report against daemon-managed directories before reading bytes.
    pub(crate) async fn validate_download_path(
        session: &Session, engine: EngineKind, path: &Path,
    ) -> Result<PathBuf, ActionDiagnostic> {
        let reject = || diag(DiagnosticCode::BlockedByGuardrail, "download path escaped managed directory");
        if path.components().any(|component| matches!(component, std::path::Component::ParentDir)) {
            return Err(reject());
        }
        let canonical = path.canonicalize().map_err(|_| reject())?;
        let parent = canonical.parent().ok_or_else(reject)?;
        let allowed = match engine {
            EngineKind::Chrome => {
                let root = std::env::temp_dir().canonicalize().map_err(|_| reject())?;
                let prefix = format!("farsite-downloads-{}-", std::process::id());
                parent.parent() == Some(root.as_path())
                    && parent.file_name().and_then(|name| name.to_str())
                        .and_then(|name| name.strip_prefix(&prefix))
                        .is_some_and(|seq| seq.parse::<u64>().is_ok())
                    && path.parent().and_then(|p| p.canonicalize().ok()).as_deref() == Some(parent)
                    && path.parent().and_then(|p| p.file_name()) == parent.file_name()
            }
            EngineKind::Firefox => {
                let mut allowed = false;
                for host in session.firefox_hosts.values() {
                    let Some(root) = host.lock().await.managed_download_directory() else {
                        continue;
                    };
                    let Ok(profile) = root.parent().ok_or_else(reject)?.canonicalize() else {
                        continue;
                    };
                    let Ok(root) = root.canonicalize() else { continue };
                    if root == profile.join("downloads") && canonical.starts_with(&root) {
                        allowed = true;
                        break;
                    }
                }
                allowed
            }
            EngineKind::Webkit => {
                let cache = farsite_proto::farsite_cache_dir().canonicalize().map_err(|_| reject())?;
                let root = cache.join("webkit-downloads");
                parent == root
            }
        };
        if allowed && canonical.is_file() {
            Ok(canonical)
        } else {
            Err(reject())
        }
    }

    pub async fn blob_download(
        &mut self,
        url: &str,
    ) -> Result<(String, Vec<u8>), ActionDiagnostic> {
        let url = json!(url);
        let expression = format!(
            r#"(async () => {{
            const url = {url};
            const blob = globalThis.__farsiteBlobs?.[url] || await (await fetch(url)).blob();
            const reader = new FileReader();
            const data = await new Promise((resolve, reject) => {{
                reader.onload = () => resolve(reader.result);
                reader.onerror = () => reject(reader.error);
                reader.readAsDataURL(blob);
            }});
            return JSON.stringify({{mime: blob.type, data: data.split(',')[1]}});
        }})()"#
        );
        let raw = self
            .eval_js(&expression, None, Duration::from_secs(5))
            .await?;
        let result: Value = serde_json::from_str(&raw)
            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
        let bytes =
            base64::engine::general_purpose::STANDARD
                .decode(result["data"].as_str().ok_or_else(|| {
                    diag(DiagnosticCode::Detached, "blob download returned no data")
                })?)
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
        let mime = result["mime"]
            .as_str()
            .filter(|m| !m.is_empty())
            .unwrap_or("application/octet-stream");
        Ok((mime.to_owned(), bytes))
    }

    pub async fn add_mock(&mut self, rule: MockRule) -> Result<(), ActionDiagnostic> {
        match self {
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

    pub async fn list_mocks(&self, _net: &NetClient) -> Vec<MockRule> {
        match self {
            Self::Chrome(t) => t.list_mocks().await,
            Self::Firefox(t) => t.list_mocks().await,
            Self::WebKit(t) => t.list_mocks(),
        }
    }

    pub async fn unmatched_requests(&self) -> Vec<String> {
        match self {
            Self::Chrome(t) => t.unmatched_requests().await,
            Self::Firefox(t) => t.unmatched_requests().await,
            Self::WebKit(t) => t.unmatched_requests(),
        }
    }

    pub async fn unroute(&mut self, url_pattern: Option<&str>) -> usize {
        match self {
            Self::Chrome(t) => t.unroute(url_pattern).await,
            Self::Firefox(t) => t.unroute(url_pattern).await,
            Self::WebKit(t) => t.unroute(url_pattern).await,
        }
    }

    pub async fn set_extra_headers(
        &mut self,
        headers: Vec<(String, String)>,
    ) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .set_extra_headers(&headers)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .set_extra_headers(&headers)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .set_extra_headers(headers)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn href_for_ref(
        &self,
        target: SnapshotRef,
    ) -> Result<(Option<String>, Option<String>), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t.href_for_ref(target).await,
            Self::Firefox(t) => t.href_for_ref(target).await,
            Self::WebKit(t) => {
                if !target.matches_snapshot(t.snapshot()) {
                    return Err(diag(DiagnosticCode::StaleRef, format!("ref {target} is stale")));
                }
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

    pub async fn har_json(&mut self) -> Value {
        let before = self.network_history_json(false).await;
        let mut har = match self {
            Self::Chrome(t) => t.har_json().await,
            Self::Firefox(t) => t.har_json().await,
            Self::WebKit(t) => t.har_json().await,
        };
        let after = self.network_history_json(false).await;
        if let Some(entries) = har["log"]["entries"].as_array_mut() {
            let stable = before.len() == after.len()
                && before.iter().zip(&after).all(|(a,b)| a["id"] == b["id"])
                && entries.len() == after.len()
                && entries.iter().zip(&after).all(|(entry, event)| {
                    entry["request"]["url"] == event["url"] && entry["request"]["method"] == event["method"]
                        && entry["response"]["status"] == event["status"]
                });
            for (index, entry) in entries.iter_mut().enumerate() {
                let method = entry["request"]["method"].as_str().unwrap_or_default();
                let may_have_body = !matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE");
                if stable && let Some(body) = after[index]["request_body"].as_str() {
                    let mime = entry["request"]["headers"].as_array().and_then(|headers| {
                        headers.iter().find(|h| h["name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case("content-type")))
                    }).and_then(|h| h["value"].as_str()).unwrap_or("application/octet-stream");
                    entry["request"]["postData"] = json!({"mimeType":mime,"text":body});
                } else if !stable && may_have_body {
                    entry["request"]["_farsiteRequestBodyUnavailable"] = json!(true);
                }
            }
        }
        har
    }
}

/// Return HTTP `NetClient` request history formatted for `net list` / `net failed`.
pub(crate) fn http_network_history_json(net: &NetClient, only_failed: bool) -> Vec<Value> {
    net.filter_map_history(|e| {
        if only_failed && !e.failed && e.status != 0 && e.status < 400 {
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

/// Return the captured response body text for a HTTP `NetClient` exchange ID.
pub(crate) fn http_response_body(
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

/// Format a HTTP `NetClient` exchange ID as a shell-escaped `curl` command.
pub(crate) fn http_curl_for_request(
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

/// Inspect a HTTP `NetClient` exchange with sensitive request/response headers redacted.
pub(crate) fn http_network_inspect(net: &NetClient, request_id: u64) -> Option<Value> {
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

/// Build a HAR 1.2 JSON object from the HTTP `NetClient` history via `farsite_runtime::build_har_json`.
pub(crate) fn http_har_json(net: &NetClient) -> Value {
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
            body_text: std::str::from_utf8(&e.body)
                .ok()
                .filter(|_| e.body.len() <= 512 * 1024)
                .map(str::to_owned),
            body_base64: (e.body.len() <= 512 * 1024 && std::str::from_utf8(&e.body).is_err())
                .then(|| base64::engine::general_purpose::STANDARD.encode(&e.body)),
            duration_ms: Some(e.duration_ms),
            started_date_time: None,
            request_post_data: e.request_body.clone(),
            timings: None,
        })
        .collect();
    let mut har = farsite_runtime::build_har_json("farsite", &entries);
    if let Some(arr) = har["log"]["entries"].as_array_mut() {
        for (item, raw) in arr.iter_mut().zip(history.iter()) {
            item["response"]["content"]["size"] = json!(raw.body.len());
            if let Some(body) = &raw.request_body {
                item["request"]["postData"] = json!({ "text": body });
            }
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
