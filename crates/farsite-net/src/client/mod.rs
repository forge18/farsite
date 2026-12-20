//! Per-session HTTP client with cookie isolation, request capture, and mocking.

use crate::asset_cache::PublicAssetCache;
use crate::intercept::RouteInterceptor;
use farsite_proto::{ClientCertificate, HttpPolicy, InterceptAction, InterceptStage};
use reqwest::cookie::CookieStore as _;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use thiserror::Error;
use url::Url;

mod redact;
mod redirect;
mod transport;

pub use redact::{redact_headers, redact_url_credentials};
pub(crate) use redirect::strip_cross_origin_headers;
use transport::{TransportClients, build_transport_clients};

const MAX_HISTORY_ENTRIES: usize = 500;

#[derive(Debug, Error)]
pub enum NetError {
    #[error("invalid URL '{0}': {1}")]
    InvalidUrl(String, #[source] url::ParseError),
    #[error("invalid HTTP method '{0}'")]
    InvalidMethod(String),
    #[error("request blocked by HTTP policy: {0}")]
    PolicyBlocked(String),
    #[error("network offline: {0}")]
    Offline(String),
    #[error("HTTP transport error: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("client certificate configuration: {0}")]
    ClientCertificate(String),
    #[error("HTTP redirect error: {0}")]
    Redirect(String),
    #[error("response interception error: {0}")]
    Interception(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockRule {
    pub url_pattern: String,
    pub status: u16,
    pub status_override: Option<u16>,
    pub times: Option<usize>,
    pub remaining_times: Option<usize>,
    pub content_type: String,
    pub body: Vec<u8>,
    pub method: Option<String>,
    pub body_contains: Option<String>,
    pub rewrite_url: Option<String>,
    pub rewrite_method: Option<String>,
    pub rewrite_post_data: Option<String>,
    pub fallback: bool,
    pub strict_unmatched_abort: bool,
    pub ignore_params: Vec<String>,
    pub action: InterceptAction,
    pub stage: InterceptStage,
    pub patch_json: Option<String>,
    pub replace_body: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub delay_ms: u64,
    pub graphql_operation: Option<String>,
    pub graphql_variables: Option<String>,
}

impl MockRule {
    pub fn new(
        url_pattern: impl Into<String>,
        status: u16,
        content_type: impl Into<String>,
        body: impl Into<Vec<u8>>,
    ) -> Self {
        Self {
            url_pattern: url_pattern.into(),
            status,
            status_override: (status != 200 && status != 0).then_some(status),
            times: None,
            remaining_times: None,
            content_type: content_type.into(),
            body: body.into(),
            method: None,
            body_contains: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_unmatched_abort: false,
            ignore_params: Vec::new(),
            action: InterceptAction::Fulfill,
            stage: InterceptStage::Request,
            patch_json: None,
            replace_body: None,
            extra_headers: Vec::new(),
            delay_ms: 0,
            graphql_operation: None,
            graphql_variables: None,
        }
    }

    pub fn with_action(mut self, action: InterceptAction) -> Self {
        self.action = action;
        self
    }

    pub fn with_stage(mut self, stage: InterceptStage) -> Self {
        self.stage = stage;
        self
    }

    pub fn with_patch_json(mut self, patch: Option<String>) -> Self {
        self.patch_json = patch;
        self
    }

    pub fn with_replace_body(mut self, replacement: Option<String>) -> Self {
        self.replace_body = replacement;
        self
    }

    pub fn with_extra_headers(mut self, headers: Vec<(String, String)>) -> Self {
        self.extra_headers = headers;
        self
    }

    pub fn with_delay_ms(mut self, delay_ms: u64) -> Self {
        self.delay_ms = delay_ms;
        self
    }

    pub fn with_method(mut self, method: impl Into<String>) -> Self {
        self.method = Some(method.into().to_ascii_uppercase());
        self
    }

    pub fn with_ignore_params(mut self, params: Vec<String>) -> Self {
        self.ignore_params = params;
        self
    }

    pub fn matches(&self, url: &str) -> bool {
        self.matches_url(url)
    }

    pub fn matches_request(&self, method: &str, url: &str) -> bool {
        self.matches_request_with_body(method, url, None)
    }

    pub fn matches_request_with_body(&self, method: &str, url: &str, body: Option<&[u8]>) -> bool {
        if let Some(ref want_m) = self.method
            && !method.is_empty()
            && !want_m.eq_ignore_ascii_case(method)
        {
            return false;
        }
        if let Some(needle) = &self.body_contains
            && !body.is_some_and(|b| {
                needle.is_empty()
                    || b.windows(needle.len())
                        .any(|part| part == needle.as_bytes())
            })
        {
            return false;
        }
        if self.graphql_operation.is_some() || self.graphql_variables.is_some() {
            let body = body.and_then(|bytes| std::str::from_utf8(bytes).ok());
            let Some((operation, variables)) = crate::cassette::extract_graphql_signature(body)
            else {
                return false;
            };
            if self
                .graphql_operation
                .as_ref()
                .is_some_and(|expected| expected != &operation)
                || self
                    .graphql_variables
                    .as_ref()
                    .is_some_and(|expected| expected != &variables)
            {
                return false;
            }
        }
        self.matches_url(url)
    }

    /// Match anchored URL globs. For compatibility, "*" matches every URL,
    /// "/path/*" and "*/path/*" match against the URL path and query,
    /// and relative literal patterns without wildcards also accept URL suffixes.
    fn matches_url(&self, url: &str) -> bool {
        let norm_url = if self.ignore_params.is_empty() {
            url.to_string()
        } else {
            strip_ignored_query_params(url, &self.ignore_params)
        };
        let norm_pat = if self.ignore_params.is_empty() {
            self.url_pattern.clone()
        } else {
            strip_ignored_query_params(&self.url_pattern, &self.ignore_params)
        };
        if norm_pat.contains('*') {
            if norm_pat == "*" {
                return true;
            }
            let path_pattern = norm_pat
                .strip_prefix("*/")
                .map(|_| &norm_pat[1..])
                .or_else(|| norm_pat.starts_with('/').then_some(norm_pat.as_str()));
            if let Some(pattern) = path_pattern
                && let Ok(parsed) = Url::parse(&norm_url)
            {
                return wildcard_url_match(pattern, &parsed[url::Position::BeforePath..]);
            }
            wildcard_url_match(&norm_pat, &norm_url)
        } else {
            norm_url == norm_pat || (!norm_pat.contains("://") && norm_url.ends_with(&norm_pat))
        }
    }
}

fn wildcard_url_match(pattern: &str, url: &str) -> bool {
    // Dynamic programming keeps repeated wildcards bounded by pattern × URL length.
    let url = url.as_bytes();
    let mut matched = vec![false; url.len() + 1];
    matched[0] = true;
    let mut pattern = pattern.bytes().peekable();
    while let Some(token) = pattern.next() {
        if token == b'*' {
            let crosses_slash = pattern.peek() == Some(&b'*');
            if crosses_slash {
                pattern.next();
            }
            for (i, byte) in url.iter().enumerate() {
                matched[i + 1] |= matched[i] && (crosses_slash || *byte != b'/');
            }
        } else {
            for i in (0..url.len()).rev() {
                matched[i + 1] = matched[i] && url[i] == token;
            }
            matched[0] = false;
        }
    }
    matched[url.len()]
}

/// Remove volatile query parameters (supports exact names and prefix globs like `utm_*`).
pub fn strip_ignored_query_params(raw_url: &str, ignored: &[String]) -> String {
    if ignored.is_empty() {
        return raw_url.to_string();
    }
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    let kept: Vec<(String, String)> = parsed
        .query_pairs()
        .filter(|(k, _)| {
            !ignored.iter().any(|pat| {
                if let Some(prefix) = pat.strip_suffix('*') {
                    k.starts_with(prefix)
                } else {
                    k.eq_ignore_ascii_case(pat)
                }
            })
        })
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    if kept.is_empty() {
        parsed.set_query(None);
    } else {
        parsed.query_pairs_mut().clear().extend_pairs(kept);
    }
    parsed.to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetTransportConfig {
    pub proxy: Option<String>,
    pub proxy_bypass: Vec<String>,
    pub http_auth: Option<String>,
    pub http_auth_origin: Option<String>,
    pub ignore_https_errors: bool,
    pub client_certificates: Vec<ClientCertificate>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapturedExchange {
    pub id: u64,
    pub method: String,
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub http_version: String,
    pub content_type: Option<String>,
    pub request_headers: Vec<(String, String)>,
    pub request_body: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub mocked: bool,
    pub failed: bool,
    #[serde(default)]
    pub transport_failed: bool,
    pub duration_ms: u64,
}

impl CapturedExchange {
    fn capture_headers(&mut self, response: &reqwest::Response) {
        self.status = response.status().as_u16();
        self.http_version = format!("{:?}", response.version());
        self.final_url = redact_url_credentials(response.url().as_str());
        let headers: Vec<_> = response
            .headers()
            .iter()
            .map(|(key, value)| {
                (
                    key.as_str().to_string(),
                    value.to_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        self.headers.clear();
        merge_headers(&mut self.headers, &headers);
        self.content_type = content_type(&self.headers);
    }

    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    pub fn is_javascript(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|ct| ct.contains("javascript") || ct.contains("ecmascript"))
            || self.final_url.ends_with(".js")
            || self.final_url.ends_with(".mjs")
    }
}

#[derive(Debug, Clone)]
pub struct NetResponse {
    pub id: u64,
    pub url: String,
    pub final_url: String,
    pub status: u16,
    pub http_version: String,
    pub content_type: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub mocked: bool,
}

impl NetResponse {
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

/// Isolated per-session HTTP client with cookie jar, request log, HTTP policy, and mock interception.
#[derive(Clone)]
pub struct NetClient {
    http: Arc<RwLock<TransportClients>>,
    cookie_jar: Arc<reqwest::cookie::Jar>,
    next_id: Arc<AtomicU64>,
    in_flight: Arc<AtomicUsize>,
    history: Arc<RwLock<Vec<CapturedExchange>>>,
    evicted_history_count: Arc<AtomicU64>,
    interceptor: Arc<RwLock<RouteInterceptor>>,
    policy: Arc<RwLock<HttpPolicy>>,
    default_headers: Arc<RwLock<Vec<(String, String)>>>,
    extra_headers: Arc<RwLock<Vec<(String, String)>>>,
    offline: Arc<AtomicBool>,
    asset_cache: Arc<PublicAssetCache>,
}

impl NetClient {
    pub fn new() -> Result<Self, NetError> {
        Self::with_config(NetTransportConfig::default())
    }

    pub fn with_config(cfg: NetTransportConfig) -> Result<Self, NetError> {
        let policy = Arc::new(RwLock::new(HttpPolicy::default()));
        let cookie_jar = Arc::new(reqwest::cookie::Jar::default());
        let http = build_transport_clients(&cfg, Arc::clone(&cookie_jar))?;
        Ok(Self {
            http: Arc::new(RwLock::new(http)),
            cookie_jar,
            next_id: Arc::new(AtomicU64::new(1)),
            in_flight: Arc::new(AtomicUsize::new(0)),
            history: Arc::new(RwLock::new(Vec::new())),
            evicted_history_count: Arc::new(AtomicU64::new(0)),
            interceptor: Arc::new(RwLock::new(RouteInterceptor::new())),
            policy,
            default_headers: Arc::new(RwLock::new(Vec::new())),
            extra_headers: Arc::new(RwLock::new(Vec::new())),
            offline: Arc::new(AtomicBool::new(false)),
            asset_cache: Arc::new(PublicAssetCache::new()),
        })
    }

    /// Attach a dedicated [`PublicAssetCache`] instance.
    pub fn with_asset_cache(mut self, cache: Arc<PublicAssetCache>) -> Self {
        self.asset_cache = cache;
        self
    }

    fn asset_cache(&self) -> &PublicAssetCache {
        self.asset_cache.as_ref()
    }

    pub fn set_extra_headers(&self, headers: Vec<(String, String)>) {
        if let Ok(mut h) = self.extra_headers.write() {
            for (k, v) in headers {
                h.retain(|(ek, _)| !ek.eq_ignore_ascii_case(&k));
                h.push((k, v));
            }
        }
    }

    pub fn extra_headers(&self) -> Vec<(String, String)> {
        self.extra_headers
            .read()
            .map(|h| h.clone())
            .unwrap_or_default()
    }

    pub fn clear_extra_headers(&self) {
        if let Ok(mut h) = self.extra_headers.write() {
            h.clear();
        }
    }

    pub fn reconfigure(&self, cfg: NetTransportConfig) -> Result<(), NetError> {
        if self.transport_config() == cfg {
            return Ok(());
        }
        let client = build_transport_clients(&cfg, Arc::clone(&self.cookie_jar))?;
        if let Ok(mut h) = self.http.write() {
            *h = client;
            self.asset_cache().clear();
        }
        Ok(())
    }

    pub fn transport_config(&self) -> NetTransportConfig {
        self.http
            .read()
            .map(|t| t.config.clone())
            .unwrap_or_default()
    }

    pub fn set_policy(&self, policy: HttpPolicy) {
        if let Ok(mut p) = self.policy.write() {
            *p = policy;
        }
    }

    pub fn policy(&self) -> HttpPolicy {
        self.policy.read().map(|p| p.clone()).unwrap_or_default()
    }

    pub fn set_default_headers(&self, headers: Vec<(String, String)>) {
        if let Ok(mut h) = self.default_headers.write() {
            *h = headers;
        }
    }

    pub fn default_headers(&self) -> Vec<(String, String)> {
        self.default_headers
            .read()
            .map(|h| h.clone())
            .unwrap_or_default()
    }

    pub fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::SeqCst);
    }

    pub fn is_offline(&self) -> bool {
        self.offline.load(Ordering::SeqCst)
    }

    pub fn add_mock(&self, rule: MockRule) {
        if let Ok(mut ic) = self.interceptor.write() {
            ic.add_rule(rule);
        }
    }

    pub fn mocks(&self) -> Vec<MockRule> {
        self.interceptor
            .read()
            .map(|ic| ic.rules().to_vec())
            .unwrap_or_default()
    }

    pub fn clear_mocks(&self) {
        if let Ok(mut ic) = self.interceptor.write() {
            ic.clear();
        }
    }

    pub fn unroute(&self, url_pattern: Option<&str>) -> usize {
        self.interceptor
            .write()
            .map(|mut ic| ic.unroute(url_pattern))
            .unwrap_or(0)
    }

    pub fn record_route_hit(&self, pattern: &str) {
        if let Ok(mut ic) = self.interceptor.write() {
            ic.record_hit(pattern);
        }
    }

    pub fn route_hits(&self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
        self.interceptor
            .read()
            .map(|ic| ic.route_hits(url_pattern))
            .unwrap_or_default()
    }

    pub fn unmatched_requests(&self) -> Vec<String> {
        self.interceptor
            .read()
            .map(|ic| ic.unmatched_requests().to_vec())
            .unwrap_or_default()
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    pub fn history(&self) -> Vec<CapturedExchange> {
        self.history.read().map(|h| h.clone()).unwrap_or_default()
    }

    pub fn history_len(&self) -> usize {
        self.history.read().map(|h| h.len()).unwrap_or(0)
    }

    /// Return retained entries, the retention limit, and total evicted entries.
    pub fn history_stats(&self) -> (usize, usize, u64) {
        self.with_history(|h| {
            (
                h.len(),
                MAX_HISTORY_ENTRIES,
                self.evicted_history_count.load(Ordering::Relaxed),
            )
        })
    }

    pub fn history_body_bytes(&self) -> usize {
        self.history
            .read()
            .map(|h| h.iter().map(|e| e.body.len()).sum())
            .unwrap_or(0)
    }

    pub fn with_history<T>(&self, f: impl FnOnce(&[CapturedExchange]) -> T) -> T {
        match self.history.read() {
            Ok(h) => f(&h),
            Err(_) => f(&[]),
        }
    }

    pub fn map_history<T>(&self, f: impl FnMut(&CapturedExchange) -> T) -> Vec<T> {
        self.with_history(|slice| slice.iter().map(f).collect())
    }

    pub fn filter_map_history<T>(&self, f: impl FnMut(&CapturedExchange) -> Option<T>) -> Vec<T> {
        self.with_history(|slice| slice.iter().filter_map(f).collect())
    }

    pub fn get_exchange(&self, id: u64) -> Option<CapturedExchange> {
        self.history
            .read()
            .ok()?
            .iter()
            .find(|e| e.id == id)
            .cloned()
    }

    pub fn failed_requests(&self) -> Vec<CapturedExchange> {
        self.history
            .read()
            .map(|h| {
                h.iter()
                    .filter(|e| e.failed || e.status >= 400)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn captured_scripts(&self) -> Vec<CapturedExchange> {
        self.history
            .read()
            .map(|h| h.iter().filter(|e| e.is_javascript()).cloned().collect())
            .unwrap_or_default()
    }

    pub fn export_cookies_for_url(&self, url: &str) -> Vec<(String, String)> {
        let Ok(parsed) = Url::parse(url) else {
            return Vec::new();
        };
        let Some(hdr) = self.cookie_jar.cookies(&parsed) else {
            return Vec::new();
        };
        let Ok(raw) = hdr.to_str() else {
            return Vec::new();
        };
        raw.split(';')
            .filter_map(|pair| {
                let (k, v) = pair.trim().split_once('=')?;
                let k = k.trim();
                if k.is_empty() {
                    None
                } else {
                    Some((k.to_string(), v.trim().to_string()))
                }
            })
            .collect()
    }

    pub fn import_cookie(&self, url: &str, name: &str, value: &str) {
        if let Ok(parsed) = Url::parse(url) {
            self.cookie_jar
                .add_cookie_str(&format!("{name}={value}; Path=/"), &parsed);
        }
    }

    /// Import a browser cookie with its original scope, for HTTP commands in the same session.
    pub fn import_scoped_cookie(&self, url: &str, cookie: &str) {
        if let Ok(parsed) = Url::parse(url) {
            self.cookie_jar.add_cookie_str(cookie, &parsed);
        }
    }

    pub async fn get(&self, url: &str) -> Result<NetResponse, NetError> {
        self.fetch("GET", url, &[], None).await
    }

    fn record(&self, mut exchange: CapturedExchange) {
        const MAX_STORED_BODY_BYTES: usize = 2 * 1024 * 1024;
        if exchange.body.len() > MAX_STORED_BODY_BYTES {
            exchange.body.truncate(MAX_STORED_BODY_BYTES);
        }
        if let Ok(mut history) = self.history.write() {
            if history.len() >= MAX_HISTORY_ENTRIES {
                let overflow = history.len() + 1 - MAX_HISTORY_ENTRIES;
                history.drain(0..overflow);
                self.evicted_history_count
                    .fetch_add(overflow as u64, Ordering::Relaxed);
            }
            history.push(exchange);
        }
    }
}

/// Merge header overrides case-insensitively, preserving repeated non-singleton values.
pub(crate) fn merge_headers(headers: &mut Vec<(String, String)>, overrides: &[(String, String)]) {
    headers.retain(|(key, _)| {
        !overrides
            .iter()
            .any(|(name, _)| key.eq_ignore_ascii_case(name))
    });
    for (key, value) in overrides {
        if key.eq_ignore_ascii_case("content-type") {
            headers.retain(|(name, _)| !name.eq_ignore_ascii_case(key));
        }
        headers.push((key.clone(), value.clone()));
    }
}

pub(crate) fn merge_request_headers(
    headers: &mut Vec<(String, String)>,
    overrides: &[(String, String)],
) {
    for (key, value) in overrides {
        headers.retain(|(name, _)| !name.eq_ignore_ascii_case(key));
        headers.push((key.clone(), value.clone()));
    }
}

fn content_type(headers: &[(String, String)]) -> Option<String> {
    headers
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.clone())
}

fn body_text(body: Option<&[u8]>) -> Option<String> {
    body.map(|bytes| String::from_utf8_lossy(bytes).into_owned())
}

/// Apply RFC 7396 JSON Merge Patch to a JSON string (shared across all 4 engines).
pub fn apply_json_merge_patch(original: &str, patch_json: &str) -> Result<String, String> {
    let mut target: serde_json::Value = if original.trim().is_empty() {
        serde_json::Value::Object(serde_json::Map::new())
    } else {
        serde_json::from_str(original).map_err(|e| format!("invalid target JSON: {e}"))?
    };
    let patch: serde_json::Value =
        serde_json::from_str(patch_json).map_err(|e| format!("invalid patch JSON: {e}"))?;
    merge_json_value(&mut target, patch);
    serde_json::to_string(&target).map_err(|e| format!("encode patched JSON: {e}"))
}

fn merge_json_value(target: &mut serde_json::Value, patch: serde_json::Value) {
    match patch {
        serde_json::Value::Object(patch_map) => {
            if !target.is_object() {
                *target = serde_json::Value::Object(serde_json::Map::new());
            }
            if let serde_json::Value::Object(target_map) = target {
                for (k, v) in patch_map {
                    if v.is_null() {
                        target_map.remove(&k);
                    } else {
                        merge_json_value(target_map.entry(k).or_insert(serde_json::Value::Null), v);
                    }
                }
            }
        }
        other => *target = other,
    }
}

#[cfg(test)]
mod tests;
