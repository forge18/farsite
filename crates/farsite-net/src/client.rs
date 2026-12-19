//! Per-session HTTP client with cookie isolation, request capture, and mocking.

use crate::asset_cache::PublicAssetCache;
use crate::intercept::RouteInterceptor;
use base64::Engine as _;
use farsite_proto::{HttpPolicy, InterceptAction, InterceptStage};
use reqwest::Method;
use reqwest::cookie::CookieStore as _;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Instant;
use thiserror::Error;
use url::Url;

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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MockRule {
    pub url_pattern: String,
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub method: Option<String>,
    pub ignore_params: Vec<String>,
    pub action: InterceptAction,
    pub stage: InterceptStage,
    pub patch_json: Option<String>,
    pub replace_body: Option<String>,
    pub extra_headers: Vec<(String, String)>,
    pub delay_ms: u64,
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
            content_type: content_type.into(),
            body: body.into(),
            method: None,
            ignore_params: Vec::new(),
            action: InterceptAction::Fulfill,
            stage: InterceptStage::Request,
            patch_json: None,
            replace_body: None,
            extra_headers: Vec::new(),
            delay_ms: 0,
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
        self.matches_request("", url)
    }

    pub fn matches_request(&self, method: &str, url: &str) -> bool {
        if let Some(ref want_m) = self.method
            && !method.is_empty()
            && !want_m.eq_ignore_ascii_case(method)
        {
            return false;
        }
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
            wildcard_url_match(&norm_pat, &norm_url)
        } else {
            norm_url == norm_pat || norm_url.ends_with(&norm_pat)
        }
    }
}

fn wildcard_url_match(pattern: &str, url: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rest = url;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == parts.len() - 1 && !pattern.ends_with('*') {
            return rest.ends_with(part);
        }
        let Some(pos) = rest.find(part) else {
            return false;
        };
        rest = &rest[pos + part.len()..];
    }
    true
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

/// Scrub embedded `user:pass@` credentials from any URL before logging or export.
pub fn redact_url_credentials(raw_url: &str) -> String {
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("REDACTED");
        let _ = parsed.set_password(Some("REDACTED"));
    }
    parsed.to_string()
}

/// Redact sensitive authentication/session headers before storing in history or HAR.
pub fn redact_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            let low = k.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
            ) {
                (k.clone(), "[REDACTED]".to_string())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetTransportConfig {
    pub proxy: Option<String>,
    pub proxy_bypass: Vec<String>,
    pub http_auth: Option<String>,
    pub http_auth_origin: Option<String>,
    pub ignore_https_errors: bool,
}

#[derive(Debug, Clone)]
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
    pub duration_ms: u64,
}

impl CapturedExchange {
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
    http: Arc<RwLock<reqwest::Client>>,
    cookie_jar: Arc<reqwest::cookie::Jar>,
    transport: Arc<RwLock<NetTransportConfig>>,
    next_id: Arc<AtomicU64>,
    in_flight: Arc<AtomicUsize>,
    history: Arc<RwLock<Vec<CapturedExchange>>>,
    interceptor: Arc<RwLock<RouteInterceptor>>,
    policy: Arc<RwLock<HttpPolicy>>,
    default_headers: Arc<RwLock<Vec<(String, String)>>>,
    extra_headers: Arc<RwLock<Vec<(String, String)>>>,
    offline: Arc<AtomicBool>,
    asset_cache: Option<Arc<PublicAssetCache>>,
}

impl NetClient {
    pub fn new() -> Result<Self, NetError> {
        Self::with_config(NetTransportConfig::default())
    }

    pub fn with_config(cfg: NetTransportConfig) -> Result<Self, NetError> {
        let policy = Arc::new(RwLock::new(HttpPolicy::default()));
        let cookie_jar = Arc::new(reqwest::cookie::Jar::default());
        let http = build_reqwest_client(&cfg, Arc::clone(&policy), Arc::clone(&cookie_jar))?;
        Ok(Self {
            http: Arc::new(RwLock::new(http)),
            cookie_jar,
            transport: Arc::new(RwLock::new(cfg)),
            next_id: Arc::new(AtomicU64::new(1)),
            in_flight: Arc::new(AtomicUsize::new(0)),
            history: Arc::new(RwLock::new(Vec::new())),
            interceptor: Arc::new(RwLock::new(RouteInterceptor::new())),
            policy,
            default_headers: Arc::new(RwLock::new(Vec::new())),
            extra_headers: Arc::new(RwLock::new(Vec::new())),
            offline: Arc::new(AtomicBool::new(false)),
            asset_cache: None,
        })
    }

    /// Attach a dedicated [`PublicAssetCache`] instance (e.g. for isolated tests without mutating the process global).
    pub fn with_asset_cache(mut self, cache: Arc<PublicAssetCache>) -> Self {
        self.asset_cache = Some(cache);
        self
    }

    fn asset_cache(&self) -> &PublicAssetCache {
        match &self.asset_cache {
            Some(c) => c.as_ref(),
            None => PublicAssetCache::global(),
        }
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
        let current = self.transport.read().ok().map(|t| t.clone());
        if current.as_ref() == Some(&cfg) {
            return Ok(());
        }
        let client =
            build_reqwest_client(&cfg, Arc::clone(&self.policy), Arc::clone(&self.cookie_jar))?;
        if let Ok(mut h) = self.http.write() {
            *h = client;
        }
        if let Ok(mut t) = self.transport.write() {
            *t = cfg;
        }
        Ok(())
    }

    pub fn transport_config(&self) -> NetTransportConfig {
        self.transport
            .read()
            .map(|t| t.clone())
            .unwrap_or_default()
    }

    pub fn set_policy(&self, policy: HttpPolicy) {
        if let Ok(mut p) = self.policy.write() {
            *p = policy;
        }
    }

    pub fn policy(&self) -> HttpPolicy {
        self.policy
            .read()
            .map(|p| p.clone())
            .unwrap_or_default()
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

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.load(Ordering::SeqCst)
    }

    pub fn history(&self) -> Vec<CapturedExchange> {
        self.history
            .read()
            .map(|h| h.clone())
            .unwrap_or_default()
    }

    pub fn history_len(&self) -> usize {
        self.history.read().map(|h| h.len()).unwrap_or(0)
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
            .map(|h| h.iter().filter(|e| e.failed || e.status >= 400).cloned().collect())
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

    pub async fn fetch(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
    ) -> Result<NetResponse, NetError> {
        let parsed = Url::parse(url).map_err(|e| NetError::InvalidUrl(url.to_string(), e))?;
        let req_method = Method::from_bytes(method.as_bytes())
            .map_err(|_| NetError::InvalidMethod(method.to_string()))?;

        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let start = Instant::now();

        // Merge default headers, session extra headers (`net headers set`), and per-request headers.
        let mut merged_req_headers = self.default_headers();
        for (k, v) in self.extra_headers() {
            merged_req_headers.retain(|(ek, _)| !ek.eq_ignore_ascii_case(&k));
            merged_req_headers.push((k, v));
        }
        for (k, v) in headers {
            merged_req_headers.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
            merged_req_headers.push((k.clone(), v.clone()));
        }
        // Inject configured HTTP Basic auth ONLY for the pinned target origin so credentials
        // never leak to third-party subresources or cross-origin endpoints.
        let tcfg = self.transport_config();
        let configured_auth = tcfg.http_auth;
        if let Some(ref creds) = configured_auth
            && !merged_req_headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
        {
            let req_origin = parsed.origin().ascii_serialization();
            let allowed_origin = match tcfg.http_auth_origin {
                Some(ref orig) if !orig.is_empty() => orig.clone(),
                _ => {
                    if let Ok(mut guard) = self.transport.write() {
                        guard.http_auth_origin = Some(req_origin.clone());
                    }
                    req_origin.clone()
                }
            };
            if req_origin.eq_ignore_ascii_case(&allowed_origin) {
                let b64 = base64::engine::general_purpose::STANDARD.encode(creds.as_bytes());
                merged_req_headers.push(("Authorization".to_string(), format!("Basic {b64}")));
            }
        }
        let has_extra_headers = !self.extra_headers().is_empty();
        let redacted_req_headers = if configured_auth.is_some() || has_extra_headers {
            redact_headers(&merged_req_headers)
        } else {
            merged_req_headers.clone()
        };
        let req_body_text = body
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned());
        let safe_url = redact_url_credentials(parsed.as_str());

        // Enforce ceLLMate HTTP-layer capability policy before any mock or transport dispatch.
        if let Err(reason) = self.policy().check(req_method.as_str(), parsed.as_str()) {
            let duration_ms = start.elapsed().as_millis() as u64;
            self.record(CapturedExchange {
                id,
                method: req_method.to_string(),
                url: safe_url.clone(),
                final_url: safe_url,
                status: 0,
                http_version: "BLOCKED".to_string(),
                content_type: None,
                request_headers: redacted_req_headers,
                request_body: req_body_text.clone(),
                headers: vec![("x-farsite-policy".to_string(), reason.clone())],
                body: Vec::new(),
                mocked: false,
                failed: true,
                duration_ms,
            });
            return Err(NetError::PolicyBlocked(reason));
        }

        // Check request-stage mock rules via unified RouteInterceptor (newest match wins)
        let matched_req_mock = self
            .interceptor
            .write()
            .ok()
            .and_then(|mut ic| ic.match_request(req_method.as_str(), parsed.as_str()));

        if let Some(mock) = matched_req_mock {
            if mock.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(mock.delay_ms)).await;
            }
            match mock.action {
                InterceptAction::Abort => {
                    let duration_ms = start.elapsed().as_millis() as u64;
                    self.record(CapturedExchange {
                        id,
                        method: req_method.to_string(),
                        url: safe_url.clone(),
                        final_url: safe_url,
                        status: 0,
                        http_version: "ABORTED".to_string(),
                        content_type: None,
                        request_headers: redacted_req_headers,
                request_body: req_body_text.clone(),
                        headers: Vec::new(),
                        body: Vec::new(),
                        mocked: true,
                        failed: true,
                        duration_ms,
                    });
                    return Err(NetError::Offline(format!(
                        "aborted by net intercept rule '{}'",
                        mock.url_pattern
                    )));
                }
                InterceptAction::Continue => {
                    for (k, v) in mock.extra_headers {
                        merged_req_headers.retain(|(ek, _)| !ek.eq_ignore_ascii_case(&k));
                        merged_req_headers.push((k, v));
                    }
                }
                InterceptAction::Fulfill => {
                    let duration_ms = start.elapsed().as_millis() as u64;
                    let mut resp_headers =
                        vec![("content-type".to_string(), mock.content_type.clone())];
                    resp_headers.extend(mock.extra_headers.clone());
                    let exchange = CapturedExchange {
                        id,
                        method: req_method.to_string(),
                        url: safe_url.clone(),
                        final_url: safe_url.clone(),
                        status: mock.status,
                        http_version: "MOCK".to_string(),
                        content_type: Some(mock.content_type.clone()),
                        request_headers: redacted_req_headers,
                request_body: req_body_text.clone(),
                        headers: resp_headers.clone(),
                        body: mock.body.clone(),
                        mocked: true,
                        failed: mock.status >= 400,
                        duration_ms,
                    };
                    self.record(exchange);
                    return Ok(NetResponse {
                        id,
                        url: safe_url.clone(),
                        final_url: safe_url,
                        status: mock.status,
                        http_version: "MOCK".to_string(),
                        content_type: Some(mock.content_type),
                        headers: resp_headers,
                        body: mock.body,
                        mocked: true,
                    });
                }
            }
        }

        if self.is_offline() {
            let duration_ms = start.elapsed().as_millis() as u64;
            self.record(CapturedExchange {
                id,
                method: req_method.to_string(),
                url: safe_url.clone(),
                final_url: safe_url,
                status: 0,
                http_version: "OFFLINE".to_string(),
                content_type: None,
                request_headers: redacted_req_headers,
                request_body: req_body_text.clone(),
                headers: Vec::new(),
                body: Vec::new(),
                mocked: false,
                failed: true,
                duration_ms,
            });
            return Err(NetError::Offline(parsed.to_string()));
        }

        let has_jar_cookies = self.cookie_jar.cookies(&parsed).is_some();
        if !has_jar_cookies
            && let Some(cached) = self.asset_cache().get(
                req_method.as_str(),
                parsed.as_str(),
                &merged_req_headers,
            )
        {
            let duration_ms = start.elapsed().as_millis() as u64;
            let mut resp_headers = cached.headers;
            resp_headers.push(("x-farsite-cache".to_string(), "HIT".to_string()));
            let exchange = CapturedExchange {
                id,
                method: req_method.to_string(),
                url: safe_url.clone(),
                final_url: safe_url.clone(),
                status: 200,
                http_version: "CACHE".to_string(),
                content_type: cached.content_type.clone(),
                request_headers: redacted_req_headers,
                request_body: req_body_text.clone(),
                headers: resp_headers.clone(),
                body: cached.body.clone(),
                mocked: false,
                failed: false,
                duration_ms,
            };
            self.record(exchange);
            return Ok(NetResponse {
                id,
                url: safe_url.clone(),
                final_url: safe_url,
                status: 200,
                http_version: "CACHE".to_string(),
                content_type: cached.content_type,
                headers: resp_headers,
                body: cached.body,
                mocked: false,
            });
        }

        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let client = self
            .http
            .read()
            .expect("http client lock")
            .clone();
        let mut builder = client.request(req_method.clone(), parsed.clone());
        for (k, v) in &merged_req_headers {
            builder = builder.header(k, v);
        }
        if let Some(payload) = body {
            builder = builder.body(payload);
        }

        let result = builder.send().await;
        self.in_flight.fetch_sub(1, Ordering::SeqCst);

        match result {
            Ok(resp) => {
                let mut status = resp.status().as_u16();
                let http_version = format!("{:?}", resp.version());
                let final_url = redact_url_credentials(resp.url().as_str());
                let content_type = resp
                    .headers()
                    .get(reqwest::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .map(ToString::to_string);
                let mut resp_headers: Vec<(String, String)> = resp
                    .headers()
                    .iter()
                    .map(|(k, v)| (k.as_str().to_string(), v.to_str().unwrap_or("").to_string()))
                    .collect();
                let mut bytes = resp.bytes().await?.to_vec();
                let mut response_modified = false;

                // Apply response-stage intercept rules via unified RouteInterceptor.
                let matched_resp_rule = self.interceptor.write().ok().and_then(|mut ic| {
                    ic.match_response(req_method.as_str(), &final_url, Some(parsed.as_str()))
                });
                if let Some(rule) = matched_resp_rule {
                    if rule.delay_ms > 0 {
                        tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
                    }
                    let mutated = RouteInterceptor::apply_response_mutation(
                        &rule,
                        status,
                        resp_headers,
                        bytes,
                    );
                    status = mutated.status;
                    resp_headers = mutated.headers;
                    bytes = mutated.body;
                    response_modified = mutated.body_modified;
                }
                let duration_ms = start.elapsed().as_millis() as u64;

                if !response_modified && !has_jar_cookies {
                    self.asset_cache().maybe_store(
                        req_method.as_str(),
                        &final_url,
                        status,
                        &merged_req_headers,
                        &resp_headers,
                        content_type.clone(),
                        &bytes,
                    );
                }

                let exchange = CapturedExchange {
                    id,
                    method: req_method.to_string(),
                    url: safe_url.clone(),
                    final_url: final_url.clone(),
                    status,
                    http_version: http_version.clone(),
                    content_type: content_type.clone(),
                    request_headers: redacted_req_headers,
                request_body: req_body_text.clone(),
                    headers: resp_headers.clone(),
                    body: bytes.clone(),
                    mocked: false,
                    failed: status >= 400,
                    duration_ms,
                };
                self.record(exchange);

                Ok(NetResponse {
                    id,
                    url: safe_url,
                    final_url,
                    status,
                    http_version,
                    content_type,
                    headers: resp_headers,
                    body: bytes,
                    mocked: false,
                })
            }
            Err(err) => {
                let duration_ms = start.elapsed().as_millis() as u64;
                let err_chain = error_chain_string(&err);
                let is_policy = err_chain.contains("HTTP policy");
                self.record(CapturedExchange {
                    id,
                    method: req_method.to_string(),
                    url: safe_url.clone(),
                    final_url: safe_url,
                    status: 0,
                    http_version: if is_policy { "BLOCKED" } else { "ERROR" }.to_string(),
                    content_type: None,
                    request_headers: redacted_req_headers,
                    request_body: req_body_text.clone(),
                    headers: if is_policy {
                        vec![("x-farsite-policy".to_string(), err_chain.clone())]
                    } else {
                        Vec::new()
                    },
                    body: Vec::new(),
                    mocked: false,
                    failed: true,
                    duration_ms,
                });
                if is_policy {
                    Err(NetError::PolicyBlocked(err_chain))
                } else {
                    Err(NetError::Transport(err))
                }
            }
        }
    }

    fn record(&self, mut exchange: CapturedExchange) {
        const MAX_HISTORY_ENTRIES: usize = 500;
        const MAX_STORED_BODY_BYTES: usize = 2 * 1024 * 1024;
        if exchange.body.len() > MAX_STORED_BODY_BYTES {
            exchange.body.truncate(MAX_STORED_BODY_BYTES);
        }
        if let Ok(mut history) = self.history.write() {
            if history.len() >= MAX_HISTORY_ENTRIES {
                let overflow = history.len() + 1 - MAX_HISTORY_ENTRIES;
                history.drain(0..overflow);
            }
            history.push(exchange);
        }
    }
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
                        merge_json_value(
                            target_map.entry(k).or_insert(serde_json::Value::Null),
                            v,
                        );
                    }
                }
            }
        }
        other => *target = other,
    }
}

fn error_chain_string(err: &(dyn std::error::Error + 'static)) -> String {
    let mut out = err.to_string();
    let mut cur = err.source();
    while let Some(src) = cur {
        out.push_str(": ");
        out.push_str(&src.to_string());
        cur = src.source();
    }
    out
}

fn build_reqwest_client(
    cfg: &NetTransportConfig,
    policy: Arc<RwLock<HttpPolicy>>,
    cookie_jar: Arc<reqwest::cookie::Jar>,
) -> Result<reqwest::Client, NetError> {
    let redirect_policy = reqwest::redirect::Policy::custom(move |attempt| {
        if attempt.previous().len() >= 10 {
            return attempt.error("too many redirects");
        }
        let target_url = attempt.url().as_str();
        if let Ok(pol) = policy.read()
            && let Err(reason) = pol.check("GET", target_url)
        {
            return attempt.error(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                reason,
            ));
        }
        attempt.follow()
    });
    let mut builder = reqwest::Client::builder()
        .cookie_provider(cookie_jar)
        .redirect(redirect_policy);
    if cfg.ignore_https_errors {
        builder = builder.danger_accept_invalid_certs(true);
    }
    if let Some(ref proxy_url) = cfg.proxy {
        let mut proxy = reqwest::Proxy::all(proxy_url)?;
        if !cfg.proxy_bypass.is_empty() {
            let bypass = cfg.proxy_bypass.join(",");
            proxy = proxy.no_proxy(reqwest::NoProxy::from_string(&bypass));
        }
        builder = builder.proxy(proxy);
    } else if !has_env_proxy() {
        // Avoid repeated OS system-proxy IPC probes (e.g. macOS SCDynamicStore) per session
        // when neither `--proxy` nor standard proxy environment variables are set.
        builder = builder.no_proxy();
    }
    Ok(builder.build()?)
}

fn has_env_proxy() -> bool {
    [
        "HTTP_PROXY",
        "http_proxy",
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
    ]
    .iter()
    .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    async fn spawn_cookie_and_redirect_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let cookie_hdr = req
                        .lines()
                        .find(|l| l.to_ascii_lowercase().starts_with("cookie:"))
                        .map(|l| l.split_once(':').map(|x| x.1.trim()).unwrap_or(""))
                        .unwrap_or("");

                    let resp = match path {
                        "/set-cookie" => "HTTP/1.1 200 OK\r\nSet-Cookie: sid=alpha; Path=/\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_string(),
                        "/echo-cookie" => format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            cookie_hdr.len(),
                            cookie_hdr
                        ),
                        "/old" => "HTTP/1.1 302 Found\r\nLocation: /new\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
                        "/new" => "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 7\r\nConnection: close\r\n\r\narrived".to_string(),
                        _ => "HTTP/1.1 404 Not Found\r\nContent-Length: 4\r\nConnection: close\r\n\r\nmiss".to_string(),
                    };
                    let _ = stream.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn isolated_cookie_jars_and_redirect_tracking() {
        let base = spawn_cookie_and_redirect_server().await;
        let session_a = NetClient::new().unwrap();
        let session_b = NetClient::new().unwrap();

        session_a.get(&format!("{base}/set-cookie")).await.unwrap();
        let a_cookie = session_a
            .get(&format!("{base}/echo-cookie"))
            .await
            .unwrap()
            .text();
        let b_cookie = session_b
            .get(&format!("{base}/echo-cookie"))
            .await
            .unwrap()
            .text();
        assert!(a_cookie.contains("sid=alpha"));
        assert!(b_cookie.is_empty(), "session B must not inherit session A cookies");

        let redir = session_a.get(&format!("{base}/old")).await.unwrap();
        assert_eq!(redir.status, 200);
        assert_eq!(redir.final_url, format!("{base}/new"));
        assert_eq!(redir.text(), "arrived");
        assert_eq!(session_a.history().len(), 3);
    }

    #[tokio::test]
    async fn mock_interception_and_failed_request_tracking() {
        let client = NetClient::new().unwrap();
        client.add_mock(MockRule::new(
            "/api/items*",
            200,
            "application/json",
            b"{\"items\":[1,2,3]}".to_vec(),
        ));
        client.add_mock(MockRule::new(
            "/api/boom",
            500,
            "application/json",
            b"{\"err\":\"boom\"}".to_vec(),
        ));

        let ok = client.get("https://example.test/api/items?p=1").await.unwrap();
        assert!(ok.mocked);
        assert_eq!(ok.status, 200);
        assert_eq!(ok.text(), "{\"items\":[1,2,3]}");

        let fail = client.get("https://example.test/api/boom").await.unwrap();
        assert_eq!(fail.status, 500);
        assert_eq!(client.failed_requests().len(), 1);
        assert_eq!(client.get_exchange(fail.id).unwrap().status, 500);
    }
}
