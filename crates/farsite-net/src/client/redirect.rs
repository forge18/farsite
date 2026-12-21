//! HTTP redirect traversal and cross-origin header scoping.

use super::{
    CapturedExchange, NetClient, NetError, TransportClients, body_text, redact_headers,
    redact_url_credentials,
};
use reqwest::Method;
use std::sync::atomic::Ordering;
use std::time::Instant;
use url::Url;

impl NetClient {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn send_following_redirects(
        &self,
        clients: &TransportClients,
        mut method: Method,
        mut url: Url,
        mut headers: Vec<(String, String)>,
        mut body: Option<Vec<u8>>,
        exchange: &mut CapturedExchange,
    ) -> Result<(reqwest::Response, bool), NetError> {
        for hop in 0..=10 {
            let start = Instant::now();
            exchange.url = redact_url_credentials(url.as_str());
            exchange.final_url.clone_from(&exchange.url);
            exchange.method = method.to_string();
            if hop > 0 {
                exchange.request_headers = redact_headers(&headers);
                exchange.request_body = body_text(body.as_deref());
            }
            self.policy()
                .check(method.as_str(), &redact_url_credentials(url.as_str()))
                .map_err(NetError::PolicyBlocked)?;
            let client = clients.for_url(&url);
            let response = self
                .send_with_auth(
                    &client,
                    &method,
                    &url,
                    &headers,
                    body.as_deref(),
                    clients.auth_proxy.as_ref(),
                )
                .await?;
            let status = response.status().as_u16();
            if !matches!(status, 301 | 302 | 303 | 307 | 308) {
                return Ok((response, hop > 0));
            }
            let Some(location) = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                return Ok((response, hop > 0));
            };
            let Ok(next_url) = url.join(location) else {
                return Ok((response, hop > 0));
            };
            // Record followed redirects before dispatching or rejecting the next hop.
            exchange.capture_headers(&response);
            exchange.duration_ms = start.elapsed().as_millis() as u64;
            self.record(exchange.clone());
            exchange.id = self.next_id.fetch_add(1, Ordering::SeqCst);
            exchange.status = 0;
            exchange.http_version = "ERROR".into();
            exchange.headers.clear();
            exchange.content_type = None;
            exchange.final_url = redact_url_credentials(next_url.as_str());
            if hop == 10 {
                return Err(NetError::Redirect("too many redirects".into()));
            }
            if !matches!(next_url.scheme(), "http" | "https") {
                return Err(NetError::Redirect("non-HTTP redirect".into()));
            }
            if (matches!(status, 301 | 302) && method == Method::POST)
                || (status == 303 && method != Method::HEAD)
            {
                method = Method::GET;
                body = None;
                headers.retain(|(k, _)| {
                    !matches!(
                        k.to_ascii_lowercase().as_str(),
                        "content-type"
                            | "content-length"
                            | "transfer-encoding"
                            | "content-encoding"
                    )
                });
            }
            if next_url.origin() != url.origin() {
                strip_cross_origin_headers(&mut headers);
            }
            url = next_url;
        }
        unreachable!("redirect loop is bounded")
    }
}

pub(crate) fn strip_cross_origin_headers(headers: &mut Vec<(String, String)>) {
    headers.retain(|(k, _)| {
        matches!(
            k.to_ascii_lowercase().as_str(),
            "accept"
                | "accept-language"
                | "accept-encoding"
                | "user-agent"
                | "content-type"
                | "content-length"
                | "content-encoding"
                | "transfer-encoding"
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_credentials_but_keeps_safe_headers_case_insensitively() {
        let mut headers = vec![("Authorization".into(), "secret".into()), ("cOoKiE".into(), "sid".into()), ("Accept".into(), "text".into())];
        strip_cross_origin_headers(&mut headers);
        assert_eq!(headers, vec![("Accept".into(), "text".into())]);
    }
}
