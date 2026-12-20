//! A single upstream request for body-dependent response mutations and origin
//! restrictions. The inspector does not pause automatic HTTP redirects.

use super::{
    Page,
    network::{fulfillment, headers, mutate_response, request_body},
};
use crate::{pipe::transport, transport::WebKitError};
use farsite_proto::{HttpPolicy, InterceptAction};
use reqwest::{Client, Method, Url};
use serde_json::{Value, json};

impl Page {
    async fn add_context_cookies(
        &self,
        target: &str,
        rid: &str,
        url: &str,
        headers: &mut Value,
    ) -> Result<(), crate::transport::WebKitError> {
        if headers
            .as_object()
            .is_some_and(|m| m.keys().any(|k| k.eq_ignore_ascii_case("cookie")))
        {
            return Ok(());
        }
        let url = reqwest::Url::parse(url).map_err(|e| crate::pipe::transport(e.to_string()))?;
        let same_origin = {
            let state = self.state.lock().unwrap();
            let same = |document: &str| {
                reqwest::Url::parse(document).is_ok_and(|u| u.origin() == url.origin())
            };
            same(&state.document_url)
                && state
                    .request_documents
                    .get(&(target.to_string(), rid.to_string()))
                    .is_some_and(|d| same(d))
        };
        // The inspector omits network-process cookies in paused requests.
        // Route-fetch can share the active context's first-party cookie jar;
        // never synthesize third-party or partitioned credentials.
        if !same_origin {
            return Ok(());
        }
        let result = self
            .context_call("Playwright.getAllCookies", json!({}))
            .await?;
        let mut cookies = result["cookies"].as_array().cloned().unwrap_or_default();
        cookies.retain(|c| cookie_matches(c, &url, 1000.0));
        cookies.sort_by_key(|c| std::cmp::Reverse(c["path"].as_str().unwrap_or("/").len()));
        let cookie = cookies
            .iter()
            .filter_map(|c| Some(format!("{}={}", c["name"].as_str()?, c["value"].as_str()?)))
            .collect::<Vec<_>>()
            .join("; ");
        if !cookie.is_empty() {
            headers["Cookie"] = json!(cookie);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fetch_upstream(
        &self,
        client: &Client,
        policy: &HttpPolicy,
        target: &str,
        rid: &str,
        req: &Value,
        original_url: &str,
    ) -> Result<Value, WebKitError> {
        let mut request_headers = req["headers"].clone();
        if let Some(headers) = request_headers.as_object_mut() {
            headers.retain(|name, _| !name.eq_ignore_ascii_case("proxy-authorization"));
        }
        let mut method = req["method"]
            .as_str()
            .unwrap_or("GET")
            .parse::<Method>()
            .map_err(|e| transport(e.to_string()))?;
        let mut url = Url::parse(
            req["url"]
                .as_str()
                .ok_or_else(|| transport("intercepted URL missing"))?,
        )
        .map_err(|e| transport(e.to_string()))?;
        let mut data = request_body(req);
        if data.is_none()
            && headers(&request_headers)
                .iter()
                .any(|(key, value)| key.eq_ignore_ascii_case("content-length") && value != "0")
        {
            return Err(transport(
                "inspector did not expose intercepted request body",
            ));
        }
        if self.state.lock().unwrap().settings.emulation.offline == Some(true) {
            return Err(transport("WebKit is offline"));
        }
        for hop in 0..=10 {
            policy
                .check(method.as_str(), url.as_str())
                .map_err(transport)?;
            self.add_context_cookies(target, rid, url.as_str(), &mut request_headers)
                .await?;
            let mut request = client.request(method.clone(), url.clone());
            for (key, value) in headers(&request_headers) {
                if ![
                    "content-length",
                    "connection",
                    "transfer-encoding",
                    "accept-encoding",
                    "host",
                ]
                .iter()
                .any(|h| key.eq_ignore_ascii_case(h))
                {
                    request = request.header(key, value);
                }
            }
            if let Some(data) = &data {
                request = request.body(data.clone());
            }
            let response = request.send().await.map_err(|e| transport(e.to_string()))?;
            let status = response.status().as_u16();
            let protocol = match response.version() {
                reqwest::Version::HTTP_09 => "HTTP/0.9",
                reqwest::Version::HTTP_10 => "HTTP/1.0",
                reqwest::Version::HTTP_11 => "HTTP/1.1",
                reqwest::Version::HTTP_2 => "HTTP/2",
                reqwest::Version::HTTP_3 => "HTTP/3",
                _ => "unknown",
            };
            if matches!(status, 301 | 302 | 303 | 307 | 308)
                && let Some(location) = response.headers().get("location")
            {
                if hop == 10 {
                    return Err(transport("intercepted request exceeded redirect limit"));
                }
                let next = url
                    .join(location.to_str().map_err(|e| transport(e.to_string()))?)
                    .map_err(|e| transport(e.to_string()))?;
                if matches!(status, 301 | 302) && method == Method::POST
                    || status == 303 && method != Method::HEAD
                {
                    method = Method::GET;
                    data = None;
                }
                if let Some(map) = request_headers.as_object_mut() {
                    map.retain(|key, _| {
                        !key.eq_ignore_ascii_case("cookie")
                            && !key.eq_ignore_ascii_case("proxy-authorization")
                            && !(url.origin() != next.origin()
                                && ["authorization", "proxy-authorization", "referer"]
                                    .iter()
                                    .any(|h| key.eq_ignore_ascii_case(h)))
                            && !(data.is_none() && key.eq_ignore_ascii_case("content-type"))
                    });
                }
                url = next;
                continue;
            }
            let mut final_request = req.clone();
            if let Some(headers) = final_request["headers"].as_object_mut() {
                headers.retain(|name, _| !name.eq_ignore_ascii_case("proxy-authorization"));
            }
            final_request["method"] = json!(method.as_str());
            final_request["url"] = json!(url.as_str());
            let rule = self.match_upstream_response(&final_request, url.as_str(), original_url);
            if let Some(rule) = &rule {
                if rule.delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
                }
                if rule.action == InterceptAction::Abort {
                    return Err(transport("response route aborted"));
                }
            }
            let mime = response
                .headers()
                .get("content-type")
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream")
                .to_string();
            let hdrs: Vec<_> = response
                .headers()
                .iter()
                .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
                .filter(|(k, _)| !k.eq_ignore_ascii_case("content-length"))
                .collect();
            let bytes = response
                .bytes()
                .await
                .map_err(|e| transport(e.to_string()))?
                .to_vec();
            let (status, hdrs, bytes) = if let Some(rule) = rule {
                let mutated = mutate_response(&rule, status, hdrs, bytes);
                (mutated.status, mutated.headers, mutated.body)
            } else {
                (status, hdrs, bytes)
            };
            {
                let mut state = self.state.lock().unwrap();
                if let Some(id) = state
                    .request_ids
                    .get(&(target.to_string(), rid.to_string()))
                    .copied()
                    && let Some(entry) = state.requests.get_mut(&id)
                {
                    entry.http_version = protocol.to_string();
                }
            }
            return Ok(fulfillment(status, &mime, &hdrs, &bytes));
        }
        Err(transport("intercepted request exceeded redirect limit"))
    }
}

pub(crate) fn cookie_matches(cookie: &Value, url: &reqwest::Url, expiry_scale: f64) -> bool {
    let host = url.host_str().unwrap_or("");
    let domain = cookie["domain"].as_str().unwrap_or("");
    let domain_match = if let Some(domain) = domain.strip_prefix('.') {
        host.eq_ignore_ascii_case(domain)
            || host
                .to_ascii_lowercase()
                .ends_with(&format!(".{}", domain.to_ascii_lowercase()))
    } else {
        host.eq_ignore_ascii_case(domain)
    };
    let path = cookie["path"].as_str().unwrap_or("/");
    let path_match = url.path() == path
        || url
            .path()
            .strip_prefix(path)
            .is_some_and(|rest| path.ends_with('/') || rest.starts_with('/'));
    let expires = cookie["expires"]
        .as_f64()
        .or_else(|| cookie["expiry"].as_f64())
        .unwrap_or(-1.0);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
        * expiry_scale;
    domain_match
        && path_match
        && (cookie["secure"] != true || url.scheme() == "https")
        && (cookie["session"] == true || expires < 0.0 || expires > now)
        && cookie["partitionKey"].is_null()
}
