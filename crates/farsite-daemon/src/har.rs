//! HAR 1.2 sanitization, PII scrubbing, mock replay, and enterprise HTTP transport configuration.

use base64::Engine as _;
use farsite_net::{MockRule, NetTransportConfig, redact_url_credentials};
use farsite_proto::{ActionDiagnostic, DiagnosticCode, IpcCommand, IpcRequest};
use serde_json::Value;
use std::path::Path;

pub fn transport_config_from_options(
    net: &farsite_net::NetClient,
    req: &IpcRequest,
) -> Option<NetTransportConfig> {
    let opts = &req.options;
    if opts.proxy.is_none()
        && opts.proxy_bypass.is_empty()
        && opts.http_auth.is_none()
        && !opts.ignore_https_errors
        && !matches!(req.command, IpcCommand::Open { .. })
    {
        return None;
    }
    let mut config = net.transport_config();
    if opts.proxy.is_some() {
        config.proxy = opts.proxy.clone();
    }
    if !opts.proxy_bypass.is_empty() {
        config.proxy_bypass = opts.proxy_bypass.clone();
    }
    config.ignore_https_errors |= opts.ignore_https_errors;
    if config.http_auth_origin.is_none()
        && let IpcCommand::Open { url, .. } = &req.command
    {
        config.http_auth_origin = canonical_http_origin(url);
    }
    if config.http_auth_origin.is_some() && opts.http_auth.is_some() {
        config.http_auth = opts.http_auth.clone();
    }
    Some(config)
}

fn canonical_http_origin(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
}

/// Only hand credentials to an engine tab whose initial URL matches their pinned origin.
pub fn merged_tab_extra_headers(
    net: &farsite_net::NetClient,
    target_url: &str,
) -> Vec<(String, String)> {
    let mut hdrs = net.extra_headers();
    let config = net.transport_config();
    if canonical_http_origin(target_url)
        .is_some_and(|origin| config.http_auth_origin.as_deref() == Some(origin.as_str()))
        && let Some(creds) = config.http_auth.as_deref()
        && !creds.is_empty()
        && !hdrs
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
    {
        let encoded = base64::engine::general_purpose::STANDARD.encode(creds.as_bytes());
        hdrs.push(("Authorization".to_string(), format!("Basic {encoded}")));
    }
    hdrs
}

/// Always redact auth/cookie/proxy secrets from a HAR 1.2 JSON object; when `scrub_pii` is true,
/// also scrub emails, JWT bearer tokens, and sensitive query parameters from URLs and bodies.
pub fn sanitize_har_json(har: &mut Value, scrub_pii: bool) {
    let Some(entries) = har
        .get_mut("log")
        .and_then(|l| l.get_mut("entries"))
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    for entry in entries {
        if let Some(req) = entry.get_mut("request") {
            if let Some(u) = req.get("url").and_then(Value::as_str).map(ToString::to_string) {
                let mut clean = redact_url_credentials(&u);
                if scrub_pii {
                    clean = scrub_sensitive_query_values(&clean);
                }
                req["url"] = Value::String(clean);
            }
            if let Some(hdrs) = req.get_mut("headers").and_then(Value::as_array_mut) {
                redact_har_header_array(hdrs);
            }
        }
        if let Some(resp) = entry.get_mut("response") {
            if let Some(hdrs) = resp.get_mut("headers").and_then(Value::as_array_mut) {
                redact_har_header_array(hdrs);
            }
            if scrub_pii
                && let Some(content) = resp.get_mut("content")
                && let Some(txt) = content.get("text").and_then(Value::as_str).map(ToString::to_string)
            {
                content["text"] = Value::String(scrub_pii_text(&txt));
            }
        }
    }
}

fn redact_har_header_array(hdrs: &mut [Value]) {
    for h in hdrs {
        let name = h["name"].as_str().unwrap_or("").to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
        ) {
            h["value"] = Value::String("[REDACTED]".to_string());
        }
    }
}

/// Scrub emails and JWT-like tokens (`eyJ...`) from freeform text/JSON.
pub fn scrub_pii_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for token in input.split_inclusive(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ']')) {
        let sep_len = token
            .chars()
            .last()
            .filter(|c| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}' | ']'))
            .map(char::len_utf8)
            .unwrap_or(0);
        let word = &token[..token.len() - sep_len];
        let sep = &token[token.len() - sep_len..];
        if looks_like_email(word) {
            out.push_str("[REDACTED_EMAIL]");
        } else if looks_like_jwt(word) {
            out.push_str("[REDACTED_JWT]");
        } else {
            out.push_str(word);
        }
        out.push_str(sep);
    }
    out
}

fn looks_like_email(word: &str) -> bool {
    let Some((local, domain)) = word.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+'))
        && domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
}

fn looks_like_jwt(word: &str) -> bool {
    let mut parts = word.split('.');
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(a), Some(b), Some(c), None) => {
            a.starts_with("eyJ") && a.len() >= 8 && b.len() >= 8 && c.len() >= 8
        }
        _ => false,
    }
}

fn scrub_sensitive_query_values(raw_url: &str) -> String {
    let Some((base, query)) = raw_url.split_once('?') else {
        return raw_url.to_string();
    };
    let (q_part, frag) = match query.split_once('#') {
        Some((q, f)) => (q, Some(f)),
        None => (query, None),
    };
    let pairs: Vec<String> = q_part
        .split('&')
        .map(|pair| {
            let Some((k, _v)) = pair.split_once('=') else {
                return pair.to_string();
            };
            let low = k.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "token" | "access_token" | "api_key" | "apikey" | "secret" | "password" | "auth" | "key"
            ) {
                format!("{k}=REDACTED")
            } else {
                pair.to_string()
            }
        })
        .collect();
    match frag {
        Some(f) => format!("{base}?{}#{f}", pairs.join("&")),
        None => format!("{base}?{}", pairs.join("&")),
    }
}

/// Parse a HAR 1.2 file into parameter-resilient [`MockRule`]s (optional PII scrubbing).
pub fn parse_har_to_mocks(
    path: &Path,
    ignore_params: &[String],
    scrub_pii: bool,
) -> Result<(Vec<MockRule>, usize), ActionDiagnostic> {
    let raw = std::fs::read_to_string(path).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("failed to read HAR '{}': {e}", path.display()),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    let mut har: Value = serde_json::from_str(&raw).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("invalid HAR JSON '{}': {e}", path.display()),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    sanitize_har_json(&mut har, scrub_pii);

    let entries = har["log"]["entries"]
        .as_array()
        .ok_or_else(|| ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: "HAR archive missing `log.entries` array".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        })?;

    let mut rules = Vec::new();
    let mut skipped = 0usize;
    for entry in entries {
        let method = entry["request"]["method"]
            .as_str()
            .unwrap_or("GET")
            .to_ascii_uppercase();
        let Some(url) = entry["request"]["url"].as_str() else {
            skipped += 1;
            continue;
        };
        let status = entry["response"]["status"].as_u64().unwrap_or(200) as u16;
        if status == 0 {
            skipped += 1;
            continue;
        }
        let mime = entry["response"]["content"]["mimeType"]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or("application/octet-stream")
            .to_string();
        let text = entry["response"]["content"]["text"].as_str().unwrap_or("");
        let encoding = entry["response"]["content"]["encoding"]
            .as_str()
            .unwrap_or("");
        let body = if encoding.eq_ignore_ascii_case("base64") {
            base64::engine::general_purpose::STANDARD
                .decode(text)
                .unwrap_or_else(|_| text.as_bytes().to_vec())
        } else {
            text.as_bytes().to_vec()
        };
        let rule = MockRule::new(url, status, mime, body)
            .with_method(method)
            .with_ignore_params(ignore_params.to_vec());
        rules.push(rule);
    }
    Ok((rules, skipped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sanitize_har_redacts_secrets_and_scrubs_pii() {
        let mut har = json!({
            "log": {
                "entries": [{
                    "request": {
                        "method": "GET",
                        "url": "https://user:pass@api.test/me?token=abc123&page=1",
                        "headers": [
                            {"name": "Authorization", "value": "Bearer supersecret"},
                            {"name": "Accept", "value": "application/json"}
                        ]
                    },
                    "response": {
                        "status": 200,
                        "headers": [{"name": "Set-Cookie", "value": "sid=xyz"}],
                        "content": {
                            "mimeType": "application/json",
                            "text": "{\"email\":\"alice@example.com\",\"jwt\":\"eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxMjM0NTY3OCJ9.abcdefghijkl\"}"
                        }
                    }
                }]
            }
        });
        sanitize_har_json(&mut har, true);
        let req = &har["log"]["entries"][0]["request"];
        assert!(!req["url"].as_str().unwrap().contains("pass"));
        assert!(req["url"].as_str().unwrap().contains("token=REDACTED"));
        assert_eq!(req["headers"][0]["value"], "[REDACTED]");
        assert_eq!(har["log"]["entries"][0]["response"]["headers"][0]["value"], "[REDACTED]");
        let body = har["log"]["entries"][0]["response"]["content"]["text"]
            .as_str()
            .unwrap();
        assert!(!body.contains("alice@example.com"));
        assert!(!body.contains("eyJhbGci"));
    }
}
