//! Reqwest transport configuration and HTTP authentication.

use super::{
    CapturedExchange, MockRule, NetClient, NetError, NetResponse, NetTransportConfig, body_text,
    content_type, merge_headers, merge_request_headers, redact_headers, redact_url_credentials,
    strip_cross_origin_headers,
};
use crate::intercept::RouteInterceptor;
use base64::Engine as _;
use farsite_proto::{InterceptAction, InterceptStage};
use reqwest::{Method, cookie::CookieStore as _};
use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Instant;
use url::Url;

impl NetClient {
    pub async fn fetch(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
    ) -> Result<NetResponse, NetError> {
        self.fetch_inner(method, url, headers, body, true).await
    }

    pub async fn fetch_single_hop(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<&[u8]>,
    ) -> Result<NetResponse, NetError> {
        self.fetch_inner(method, url, headers, body.map(<[u8]>::to_vec), false)
            .await
    }

    async fn fetch_inner(
        &self,
        method: &str,
        url: &str,
        headers: &[(String, String)],
        body: Option<Vec<u8>>,
        follow_redirects: bool,
    ) -> Result<NetResponse, NetError> {
        let mut parsed = Url::parse(url).map_err(|e| NetError::InvalidUrl(url.to_string(), e))?;
        let mut req_method = Method::from_bytes(method.as_bytes())
            .map_err(|_| NetError::InvalidMethod(method.to_string()))?;

        let mut body = body;
        let original_url = parsed.clone();
        let original_method = req_method.clone();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let start = Instant::now();

        // Merge default headers, session extra headers (`net headers set`), and per-request headers.
        let mut merged_req_headers = Vec::new();
        merge_headers(&mut merged_req_headers, &self.default_headers());
        merge_request_headers(&mut merged_req_headers, &self.extra_headers());
        merge_request_headers(&mut merged_req_headers, headers);
        // Inject configured HTTP Basic auth ONLY for the pinned target origin so credentials
        // never leak to third-party subresources or cross-origin endpoints.
        let req_origin = parsed.origin().ascii_serialization();
        let has_auth_header = merged_req_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"));
        let clients = {
            let mut clients = self.http.write().expect("http client lock");
            if clients.config.http_auth.is_some()
                && !has_auth_header
                && clients
                    .config
                    .http_auth_origin
                    .as_deref()
                    .is_none_or(str::is_empty)
            {
                clients.config.http_auth_origin = Some(req_origin.clone());
            }
            clients.clone()
        };
        let tcfg = &clients.config;
        let configured_auth = &tcfg.http_auth;
        if let Some(creds) = configured_auth
            && !has_auth_header
            && tcfg
                .http_auth_origin
                .as_ref()
                .is_some_and(|origin| origin.eq_ignore_ascii_case(&req_origin))
        {
            let b64 = base64::engine::general_purpose::STANDARD.encode(creds.as_bytes());
            merged_req_headers.push(("Authorization".to_string(), format!("Basic {b64}")));
        }
        let mut exchange = CapturedExchange {
            id,
            method: req_method.to_string(),
            url: redact_url_credentials(parsed.as_str()),
            final_url: redact_url_credentials(parsed.as_str()),
            status: 0,
            http_version: "ERROR".into(),
            content_type: None,
            request_headers: if configured_auth.is_some() || !self.extra_headers().is_empty() {
                redact_headers(&merged_req_headers)
            } else {
                merged_req_headers.clone()
            },
            request_body: body_text(body.as_deref()),
            headers: Vec::new(),
            body: Vec::new(),
            mocked: false,
            failed: false,
            transport_failed: false,
            duration_ms: 0,
        };

        // Policy applies both before interception and after every request rewrite.
        if let Err(reason) = self
            .policy()
            .check(req_method.as_str(), &exchange.final_url)
        {
            return self.fail_exchange(exchange, start, NetError::PolicyBlocked(reason));
        }

        let chain = self
            .interceptor
            .write()
            .map(|mut ic| ic.request_chain(req_method.as_str(), parsed.as_str(), body.as_deref()))
            .unwrap_or_default();
        for rule in chain {
            if rule.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
            }
            if rule.fallback || rule.action == InterceptAction::Continue {
                let result = apply_request_rewrite(
                    &rule,
                    &mut parsed,
                    &mut req_method,
                    &mut merged_req_headers,
                    &mut body,
                );
                exchange.method = req_method.to_string();
                exchange.final_url = redact_url_credentials(parsed.as_str());
                exchange.request_headers = redact_headers(&merged_req_headers);
                exchange.request_body = body_text(body.as_deref());
                if let Err(err) = result {
                    return self.fail_exchange(exchange, start, err);
                }
                if let Err(reason) = self
                    .policy()
                    .check(req_method.as_str(), &exchange.final_url)
                {
                    return self.fail_exchange(exchange, start, NetError::PolicyBlocked(reason));
                }
                continue;
            }
            exchange.mocked = true;
            match rule.action {
                InterceptAction::Abort => {
                    exchange.http_version = "ABORTED".into();
                    return self.fail_exchange(exchange, start, aborted(&rule));
                }
                InterceptAction::Fulfill => {
                    if let Err(err) = self.fulfill(&rule, &parsed, &mut exchange) {
                        return self.fail_exchange(exchange, start, err);
                    }
                    return Ok(self.finish_exchange(exchange, start, &original_url));
                }
                InterceptAction::Continue => unreachable!("continue handled above"),
            }
        }

        if self.is_offline() {
            exchange.http_version = "OFFLINE".into();
            return self.fail_exchange(
                exchange,
                start,
                NetError::Offline(redact_url_credentials(parsed.as_str())),
            );
        }

        let cache_allowed = self.cookie_jar.cookies(&parsed).is_none()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && configured_auth.is_none()
            && tcfg.proxy.is_none()
            && body.is_none()
            && tcfg.client_certificates.is_empty()
            && self
                .interceptor
                .read()
                .is_ok_and(|ic| !ic.has_response_rules())
            && original_url == parsed
            && original_method == req_method;
        if cache_allowed
            && let Some(cached) =
                self.asset_cache()
                    .get(req_method.as_str(), parsed.as_str(), &merged_req_headers)
        {
            exchange.status = 200;
            exchange.http_version = "CACHE".into();
            exchange.headers = cached.headers;
            exchange
                .headers
                .push(("x-farsite-cache".into(), "HIT".into()));
            exchange.body = cached.body;
            return Ok(self.finish_exchange(exchange, start, &original_url));
        }

        self.in_flight.fetch_add(1, Ordering::SeqCst);
        let _in_flight = InFlight(&self.in_flight);
        let result = if follow_redirects {
            self.send_following_redirects(
                &clients,
                req_method.clone(),
                parsed.clone(),
                merged_req_headers.clone(),
                body.clone(),
                &mut exchange,
            )
            .await
        } else {
            let response = self
                .send_with_auth(
                    &clients.for_url(&parsed),
                    &req_method,
                    &parsed,
                    &merged_req_headers,
                    body.as_deref(),
                    clients.auth_proxy.as_ref(),
                )
                .await;
            response.map(|response| (response, false))
        };
        let (resp, redirected) = match result {
            Ok(result) => result,
            Err(err) => return self.fail_exchange(exchange, start, err),
        };
        let response_url = resp.url().clone();
        exchange.capture_headers(&resp);

        let matched_resp_rule = self.interceptor.write().ok().and_then(|mut ic| {
            ic.match_response_with_body(
                req_method.as_str(),
                &exchange.final_url,
                Some(original_url.as_str()),
                body.as_deref(),
            )
        });
        if let Some(rule) = &matched_resp_rule {
            if rule.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
            }
            match rule.action {
                InterceptAction::Abort => {
                    exchange.status = 0;
                    exchange.http_version = "ABORTED".into();
                    exchange.headers.clear();
                    exchange.mocked = true;
                    return self.fail_exchange(exchange, start, aborted(rule));
                }
                InterceptAction::Fulfill => {
                    if let Err(err) = self.fulfill(rule, &response_url, &mut exchange) {
                        return self.fail_exchange(exchange, start, err);
                    }
                    return Ok(self.finish_exchange(exchange, start, &original_url));
                }
                InterceptAction::Continue => {}
            }
        }

        exchange.body = match resp.bytes().await {
            Ok(bytes) => bytes.to_vec(),
            Err(err) => return self.fail_exchange(exchange, start, err.into()),
        };
        if let Some(rule) = matched_resp_rule {
            let mutated = RouteInterceptor::try_apply_response_mutation(
                &rule,
                exchange.status,
                exchange.headers.clone(),
                exchange.body.clone(),
            );
            match mutated {
                Ok(mutated) => {
                    exchange.status = mutated.status;
                    exchange.headers = mutated.headers;
                    exchange.body = mutated.body;
                    self.apply_mock_cookies(&response_url, &rule.extra_headers);
                }
                Err(err) => {
                    return self.fail_exchange(exchange, start, NetError::Interception(err));
                }
            }
        } else if !redirected
            && cache_allowed
            && exchange.final_url == parsed.as_str()
            && let Ok(current) = self.http.read()
            && current.config == *tcfg
        {
            self.asset_cache().maybe_store(
                req_method.as_str(),
                &exchange.final_url,
                exchange.status,
                &merged_req_headers,
                &exchange.headers,
                content_type(&exchange.headers),
                &exchange.body,
            );
        }
        Ok(self.finish_exchange(exchange, start, &original_url))
    }

    fn fulfill(
        &self,
        rule: &MockRule,
        url: &Url,
        exchange: &mut CapturedExchange,
    ) -> Result<(), NetError> {
        let mut headers = vec![("content-type".to_string(), rule.content_type.clone())];
        let status = rule.status_override.unwrap_or(rule.status);
        if rule.stage == InterceptStage::Response {
            let response = RouteInterceptor::try_apply_response_mutation(
                rule,
                status,
                headers,
                rule.body.clone(),
            )
            .map_err(NetError::Interception)?;
            exchange.status = response.status;
            exchange.headers = response.headers;
            exchange.body = response.body;
        } else {
            merge_headers(&mut headers, &rule.extra_headers);
            exchange.status = status;
            exchange.headers = headers;
            exchange.body.clone_from(&rule.body);
        }
        exchange.http_version = "MOCK".into();
        exchange.mocked = true;
        self.apply_mock_cookies(url, &exchange.headers);
        Ok(())
    }

    fn apply_mock_cookies(&self, url: &Url, headers: &[(String, String)]) {
        for (key, value) in headers {
            if key.eq_ignore_ascii_case("set-cookie") {
                self.cookie_jar.add_cookie_str(value, url);
            }
        }
    }

    fn finish_exchange(
        &self,
        mut exchange: CapturedExchange,
        start: Instant,
        original_url: &Url,
    ) -> NetResponse {
        exchange.content_type = content_type(&exchange.headers);
        exchange.failed = exchange.status >= 400;
        exchange.duration_ms = start.elapsed().as_millis() as u64;
        let response = NetResponse {
            id: exchange.id,
            url: redact_url_credentials(original_url.as_str()),
            final_url: exchange.final_url.clone(),
            status: exchange.status,
            http_version: exchange.http_version.clone(),
            content_type: exchange.content_type.clone(),
            headers: exchange.headers.clone(),
            body: exchange.body.clone(),
            mocked: exchange.mocked,
        };
        self.record(exchange);
        response
    }

    fn fail_exchange(
        &self,
        mut exchange: CapturedExchange,
        start: Instant,
        err: NetError,
    ) -> Result<NetResponse, NetError> {
        if let NetError::PolicyBlocked(reason) = &err {
            exchange.http_version = "BLOCKED".into();
            exchange.headers = vec![("x-farsite-policy".into(), reason.clone())];
        }
        exchange.content_type = content_type(&exchange.headers);
        exchange.failed = true;
        exchange.transport_failed = true;
        exchange.duration_ms = start.elapsed().as_millis() as u64;
        self.record(exchange);
        Err(err)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_with_auth(
        &self,
        client: &reqwest::Client,
        method: &Method,
        url: &Url,
        headers: &[(String, String)],
        body: Option<&[u8]>,
        proxy: Option<&Url>,
    ) -> Result<reqwest::Response, NetError> {
        let mut headers = headers.to_vec();
        let mut request_url = url.clone();
        if let Some(credentials) = url_credentials(url) {
            let _ = request_url.set_username("");
            let _ = request_url.set_password(None);
            if !headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            {
                let encoded = base64::engine::general_purpose::STANDARD.encode(credentials);
                headers.push(("authorization".into(), format!("Basic {encoded}")));
            }
        }
        // A proxy Digest header must travel only to the explicitly configured HTTP proxy.
        let proxy = proxy.filter(|_| url.scheme() == "http");
        if proxy.is_none() {
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case("proxy-authorization"));
        }
        let mut origin_retried = false;
        let mut proxy_retried = false;
        loop {
            self.policy()
                .check(method.as_str(), &redact_url_credentials(url.as_str()))
                .map_err(NetError::PolicyBlocked)?;
            let mut request = client.request(method.clone(), request_url.clone());
            for (key, value) in &headers {
                request = request.header(key, value);
            }
            if let Some(payload) = body {
                request = request.body(payload.to_vec());
            }
            let response = request.send().await?;
            let (auth, challenge, credentials, uri) = match response.status().as_u16() {
                401 if !origin_retried => {
                    origin_retried = true;
                    let mut uri = url.path().to_string();
                    if let Some(query) = url.query() {
                        uri.push('?');
                        uri.push_str(query);
                    }
                    (
                        "authorization",
                        "www-authenticate",
                        basic_credentials(&headers, "authorization")
                            .or_else(|| url_credentials(url)),
                        uri,
                    )
                }
                407 if !proxy_retried && proxy.is_some() => {
                    proxy_retried = true;
                    let credentials = basic_credentials(&headers, "proxy-authorization")
                        .or_else(|| proxy.and_then(url_credentials));
                    let mut target = url.clone();
                    let _ = target.set_username("");
                    let _ = target.set_password(None);
                    target.set_fragment(None);
                    (
                        "proxy-authorization",
                        "proxy-authenticate",
                        credentials,
                        target.to_string(),
                    )
                }
                _ => return Ok(response),
            };
            let Some(credentials) = credentials else {
                return Ok(response);
            };
            let values = response.headers().get_all(challenge);
            let Some(authorization) = crate::digest::authorization(
                values.iter().filter_map(|v| v.to_str().ok()),
                &credentials,
                method.as_str(),
                &uri,
                body.unwrap_or_default(),
            ) else {
                return Ok(response);
            };
            headers.retain(|(k, _)| !k.eq_ignore_ascii_case(auth));
            headers.push((auth.into(), authorization));
        }
    }
}

fn basic_credentials(headers: &[(String, String)], name: &str) -> Option<String> {
    let value = &headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))?
        .1;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(encoded.trim())
            .ok()?,
    )
    .ok()
}

fn url_credentials(url: &Url) -> Option<String> {
    if url.username().is_empty() {
        return None;
    }
    let decode = |value: &str| {
        // form_urlencoded decodes percent escapes; preserve literal separators in userinfo.
        let escaped = value.replace('+', "%2B").replace('&', "%26");
        url::form_urlencoded::parse(format!("v={escaped}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_default()
    };
    Some(format!(
        "{}:{}",
        decode(url.username()),
        decode(url.password().unwrap_or_default())
    ))
}

#[derive(Clone)]
pub(super) struct TransportClients {
    pub(super) config: NetTransportConfig,
    default: reqwest::Client,
    identities: BTreeMap<String, reqwest::Client>,
    pub(super) auth_proxy: Option<Url>,
}

impl TransportClients {
    pub(super) fn for_url(&self, url: &Url) -> reqwest::Client {
        self.identities
            .get(&url.origin().ascii_serialization())
            .unwrap_or(&self.default)
            .clone()
    }
}

pub(super) fn build_transport_clients(
    cfg: &NetTransportConfig,
    cookie_jar: Arc<reqwest::cookie::Jar>,
) -> Result<TransportClients, NetError> {
    let default = build_reqwest_client(cfg, Arc::clone(&cookie_jar), None)?;
    let mut identities = BTreeMap::new();
    for cert in &cfg.client_certificates {
        let origin = Url::parse(&cert.origin)
            .map_err(|_| NetError::ClientCertificate("invalid origin".into()))?;
        if origin.scheme() != "https" || origin.host_str().is_none() {
            return Err(NetError::ClientCertificate("expected HTTPS origin".into()));
        }
        let read = |path: &str| {
            std::fs::read(farsite_proto::normalize_os_path(path))
                .map_err(|e| NetError::ClientCertificate(format!("cannot read identity file: {e}")))
        };
        let pem = if let Some(path) = &cert.pfx_path {
            pkcs12_to_pem(path, cert.passphrase.as_deref().unwrap_or_default())?
        } else {
            let cert_path = cert
                .cert_path
                .as_deref()
                .ok_or_else(|| NetError::ClientCertificate("missing certificate path".into()))?;
            let mut pem = read(cert_path)?;
            if let Some(key_path) = &cert.key_path {
                pem.push(b'\n');
                pem.extend(read(key_path)?);
            }
            pem
        };
        let identity = reqwest::Identity::from_pem(&pem)
            .map_err(|e| NetError::ClientCertificate(format_error_chain("invalid PEM identity", &e)))?;
        let client = build_reqwest_client(cfg, Arc::clone(&cookie_jar), Some(identity))
            .map_err(|e| NetError::ClientCertificate(format_error_chain("invalid TLS client identity", &e)))?;
        identities.insert(origin.origin().ascii_serialization(), client);
    }
    let auth_proxy = cfg
        .proxy
        .as_deref()
        .and_then(|p| Url::parse(p).ok())
        .filter(|p| matches!(p.scheme(), "http" | "https") && cfg.proxy_bypass.is_empty());
    Ok(TransportClients {
        config: cfg.clone(),
        default,
        identities,
        auth_proxy,
    })
}

fn format_error_chain(prefix: &str, err: &dyn std::error::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut current = err.source();
    while let Some(src) = current {
        parts.push(src.to_string());
        current = src.source();
    }
    format!("{prefix}: {}", parts.join(": "))
}

/// The workspace uses rustls, which accepts PEM identities only. Decode PKCS#12
/// using OpenSSL when installed, keeping both password and private key off disk.
fn pkcs12_to_pem(path: &str, passphrase: &str) -> Result<Vec<u8>, NetError> {
    use std::io::Write as _;
    use std::process::{Command, Stdio};

    if passphrase.contains(['\r', '\n']) {
        return Err(NetError::ClientCertificate(
            "PKCS#12 password contains a line break".into(),
        ));
    }
    let mut child = Command::new("openssl")
        .args(["pkcs12", "-nodes", "-passin", "stdin", "-in"])
        .arg(farsite_proto::normalize_os_path(path))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| {
            NetError::ClientCertificate("PKCS#12 conversion requires OpenSSL on PATH".into())
        })?;
    let write_result = child
        .stdin
        .take()
        .expect("piped stdin")
        .write_all(format!("{passphrase}\n").as_bytes());
    let result = child
        .wait_with_output()
        .map_err(|_| NetError::ClientCertificate("PKCS#12 conversion failed".into()))?;
    if !result.status.success() || write_result.is_err() {
        return Err(NetError::ClientCertificate(
            "invalid PKCS#12 identity or password".into(),
        ));
    }
    Ok(result.stdout)
}

fn build_reqwest_client(
    cfg: &NetTransportConfig,
    cookie_jar: Arc<reqwest::cookie::Jar>,
    identity: Option<reqwest::Identity>,
) -> Result<reqwest::Client, NetError> {
    let mut builder = reqwest::Client::builder()
        .cookie_provider(cookie_jar)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(identity) = identity {
        builder = builder.identity(identity);
    }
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

struct InFlight<'a>(&'a AtomicUsize);

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn aborted(rule: &MockRule) -> NetError {
    NetError::Offline(format!(
        "aborted by net intercept rule '{}'",
        rule.url_pattern
    ))
}

fn apply_request_rewrite(
    rule: &MockRule,
    url: &mut Url,
    method: &mut Method,
    headers: &mut Vec<(String, String)>,
    body: &mut Option<Vec<u8>>,
) -> Result<(), NetError> {
    if let Some(rewrite) = &rule.rewrite_url {
        let rewritten = url
            .join(rewrite)
            .map_err(|e| NetError::InvalidUrl(rewrite.clone(), e))?;
        if rewritten.origin() != url.origin() {
            strip_cross_origin_headers(headers);
        }
        *url = rewritten;
    }
    if let Some(rewrite) = &rule.rewrite_method {
        *method = Method::from_bytes(rewrite.as_bytes())
            .map_err(|_| NetError::InvalidMethod(rewrite.clone()))?;
    }
    if let Some(data) = &rule.rewrite_post_data {
        *body = Some(data.as_bytes().to_vec());
        headers.retain(|(key, _)| !key.eq_ignore_ascii_case("content-length"));
    }
    merge_request_headers(headers, &rule.extra_headers);
    Ok(())
}
