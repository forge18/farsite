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
        && opts.client_certificates.is_empty()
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
    for cert in &opts.client_certificates {
        let mut cert = cert.clone();
        if let Some(origin) = canonical_http_origin(&cert.origin) {
            cert.origin = origin;
        }
        config
            .client_certificates
            .retain(|existing| existing.origin != cert.origin);
        config.client_certificates.push(cert);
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
    tab_extra_headers(net, target_url, net.extra_headers())
}

pub(crate) fn tab_extra_headers(
    net: &farsite_net::NetClient,
    target_url: &str,
    mut hdrs: Vec<(String, String)>,
) -> Vec<(String, String)> {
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
            if let Some(u) = req.get("url").and_then(Value::as_str) {
                let clean = redact_url_credentials(u);
                req["url"] = Value::String(if scrub_pii {
                    scrub_sensitive_query_values(&clean)
                } else {
                    clean
                });
            }
            sanitize_har_fields(req, scrub_pii);
            if scrub_pii && let Some(post) = req.get_mut("postData") {
                scrub_har_text(post);
                if let Some(params) = post.get_mut("params").and_then(Value::as_array_mut) {
                    scrub_named_values(params);
                }
            }
            if scrub_pii
                && let Some(query) = req.get_mut("queryString").and_then(Value::as_array_mut)
            {
                scrub_named_values(query);
            }
        }
        if let Some(resp) = entry.get_mut("response") {
            sanitize_har_fields(resp, scrub_pii);
            if scrub_pii && let Some(content) = resp.get_mut("content") {
                scrub_har_text(content);
            }
        }
    }
    crate::redact::scrub_json_value(har, &crate::vault::known_secret_values());
}

fn sanitize_har_fields(message: &mut Value, scrub_pii: bool) {
    if let Some(headers) = message.get_mut("headers").and_then(Value::as_array_mut) {
        for header in headers {
            let name = header["name"].as_str().unwrap_or("").to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
            ) {
                header["value"] = Value::String("[REDACTED]".into());
            } else if scrub_pii && let Some(value) = header["value"].as_str() {
                header["value"] = Value::String(scrub_pii_text(value));
            }
        }
    }
    if let Some(cookies) = message.get_mut("cookies").and_then(Value::as_array_mut) {
        for cookie in cookies {
            cookie["value"] = Value::String("[REDACTED]".into());
        }
    }
}

fn scrub_har_text(content: &mut Value) {
    let Some(text) = content["text"].as_str() else {
        return;
    };
    let scrubbed = if content["encoding"]
        .as_str()
        .is_some_and(|e| e.eq_ignore_ascii_case("base64"))
    {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(text) else {
            return;
        };
        let Ok(decoded) = String::from_utf8(bytes) else {
            return;
        };
        base64::engine::general_purpose::STANDARD.encode(scrub_body_text(&decoded))
    } else {
        scrub_body_text(text)
    };
    content["text"] = Value::String(scrubbed);
}

fn scrub_body_text(text: &str) -> String {
    fn scrub_json(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (name, field) in fields {
                    if sensitive_query_name(name) {
                        *field = Value::String("[REDACTED]".into());
                    } else {
                        scrub_json(field);
                    }
                }
            }
            Value::Array(items) => items.iter_mut().for_each(scrub_json),
            Value::String(text) => *text = scrub_pii_text(text),
            _ => {}
        }
    }
    if let Ok(mut value) = serde_json::from_str::<Value>(text) {
        let original = value.clone();
        scrub_json(&mut value);
        if value == original {
            text.to_owned()
        } else {
            value.to_string()
        }
    } else {
        scrub_pii_text(text)
    }
}

fn scrub_named_values(values: &mut [Value]) {
    for pair in values {
        if let (Some(name), Some(value)) = (pair["name"].as_str(), pair["value"].as_str()) {
            pair["value"] = Value::String(if sensitive_query_name(name) {
                "REDACTED".into()
            } else {
                scrub_pii_text(value)
            });
        }
    }
}

/// Scrub emails, phone numbers, bearer credentials and JWT-like tokens from text.
pub fn scrub_pii_text(input: &str) -> String {
    fn word_char(c: char) -> bool {
        c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '+' | '@')
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    let mut bearer = false;
    while let Some(c) = rest.chars().next() {
        if bearer && c.is_whitespace() {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        }
        if bearer && (word_char(c) || matches!(c, '/' | '=' | '~')) {
            let end = rest
                .find(|c: char| !word_char(c) && !matches!(c, '/' | '=' | '~'))
                .unwrap_or(rest.len());
            out.push_str("[REDACTED_BEARER]");
            rest = &rest[end..];
            bearer = false;
            continue;
        }
        bearer = false;
        if c.is_ascii_digit() || matches!(c, '+' | '(') {
            let end = rest
                .find(|ch: char| {
                    !ch.is_ascii_digit() && !matches!(ch, '+' | '(' | ')' | '-' | '.' | ' ')
                })
                .unwrap_or(rest.len());
            let candidate = rest[..end].trim_end_matches([' ', '.', '-']);
            let digits = candidate.bytes().filter(u8::is_ascii_digit).count();
            if (7..=15).contains(&digits)
                && (candidate.contains(['+', '(', ')', '-', '.', ' ']) || digits >= 10)
                && rest[candidate.len()..]
                    .chars()
                    .next()
                    .is_none_or(|ch| !word_char(ch) || ch == ' ')
            {
                out.push_str("[REDACTED_PHONE]");
                rest = &rest[candidate.len()..];
                continue;
            }
        }
        if word_char(c) {
            let end = rest.find(|c: char| !word_char(c)).unwrap_or(rest.len());
            let word = &rest[..end];
            let trimmed = word.trim_end_matches('.');
            if looks_like_email(trimmed) {
                out.push_str("[REDACTED_EMAIL]");
                out.push_str(&word[trimmed.len()..]);
            } else if looks_like_jwt(trimmed) {
                out.push_str("[REDACTED_JWT]");
                out.push_str(&word[trimmed.len()..]);
            } else {
                out.push_str(word);
                bearer = word.eq_ignore_ascii_case("bearer");
            }
            rest = &rest[end..];
        } else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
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

fn sensitive_query_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "token"
            | "access_token"
            | "api_key"
            | "apikey"
            | "secret"
            | "password"
            | "auth"
            | "key"
            | "email"
            | "phone"
            | "authorization"
            | "refresh_token"
            | "ssn"
            | "credit_card"
            | "session_id"
    )
}

fn scrub_sensitive_query_values(raw_url: &str) -> String {
    let Ok(parsed) = url::Url::parse(raw_url) else {
        return scrub_pii_text(raw_url);
    };
    let Some(query) = parsed.query() else {
        return raw_url.to_owned();
    };
    let pairs = query.split('&').map(|pair| {
        let Some((raw_key, _)) = pair.split_once('=') else {
            return pair.to_owned();
        };
        let Some((key, value)) = url::form_urlencoded::parse(pair.as_bytes()).next() else {
            return pair.to_owned();
        };
        if sensitive_query_name(&key) {
            return format!("{raw_key}=REDACTED");
        }
        let clean = scrub_pii_text(&value);
        if clean == value {
            return pair.to_owned();
        }
        let encoded: String = url::form_urlencoded::byte_serialize(clean.as_bytes()).collect();
        format!("{raw_key}={encoded}")
    }).collect::<Vec<_>>();
    let mut parsed = parsed;
    parsed.set_query(Some(&pairs.join("&")));
    parsed.into()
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
    // Explicit replay of an imported HAR may require its original response
    // cookies. Export still always redacts secrets, and scrub mode redacts
    // imported archives as well.
    if scrub_pii {
        sanitize_har_json(&mut har, true);
    }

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
        let Some(status) = entry["response"]["status"].as_u64()
            .and_then(|status| u16::try_from(status).ok())
            .filter(|status| (100..=599).contains(status))
        else {
            skipped += 1;
            continue;
        };
        let mime = entry["response"]["content"]["mimeType"]
            .as_str()
            .filter(|s| !s.is_empty())
            .or_else(|| entry["response"]["headers"].as_array()?.iter()
                .find(|header| header["name"].as_str().is_some_and(|name| name.eq_ignore_ascii_case("content-type")))?
                ["value"].as_str())
            .unwrap_or("application/octet-stream")
            .to_string();
        let content = &entry["response"]["content"];
        let text = match content["text"].as_str() {
            Some(text) => text,
            None if method == "HEAD"
                || matches!(status, 100..=199 | 204 | 205 | 304)
                || content["size"].as_u64().or_else(|| entry["response"]["bodySize"].as_u64()) == Some(0) => "",
            None => {
                skipped += 1;
                continue;
            }
        };
        let encoding = entry["response"]["content"]["encoding"]
            .as_str()
            .unwrap_or("");
        let body = if encoding.eq_ignore_ascii_case("base64") {
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(text) else {
                skipped += 1;
                continue;
            };
            bytes
        } else {
            text.as_bytes().to_vec()
        };
        let headers = entry["response"]["headers"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|header| {
                let name = header["name"].as_str()?;
                let value = header["value"].as_str()?;
                // The payload has been decoded (and possibly scrubbed). Let
                // the transport generate its own framing and content type.
                if matches!(
                    name.to_ascii_lowercase().as_str(),
                    "content-length" | "content-encoding" | "transfer-encoding" |
                    "content-type" | "connection" | "keep-alive" | "upgrade" |
                    "proxy-authenticate" | "proxy-authorization" | "te" | "trailer"
                ) || value == "[REDACTED]" {
                    return None;
                }
                Some((name.to_owned(), value.to_owned()))
            })
            .collect();
        let request = &entry["request"];
        let request_body = request["postData"]["text"].as_str();
        let has_body_header = request["headers"].as_array().is_some_and(|headers| {
            headers.iter().any(|header| {
                header["name"].as_str().is_some_and(|name| {
                    name.eq_ignore_ascii_case("content-length")
                        && header["value"].as_str().and_then(|value| value.parse::<u64>().ok())
                            .is_some_and(|size| size > 0)
                    || name.eq_ignore_ascii_case("transfer-encoding")
                })
            })
        });
        if request_body.is_none()
            && (request["bodySize"].as_u64().is_some_and(|size| size > 0)
                || request["postData"]["params"].as_array().is_some_and(|params| !params.is_empty())
                || request["_farsiteRequestBodyUnavailable"] == true
                || has_body_header)
        {
            skipped += 1;
            continue;
        }
        let mut rule = MockRule::new(redact_url_credentials(url), status, mime, body)
            .with_method(method)
            .with_extra_headers(headers)
            .with_ignore_params(ignore_params.to_vec());
        rule.body_contains = request_body.map(str::to_owned);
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
    #[test]
    fn scrub_encoded_query_names_and_freeform_pii() {
        let url = scrub_sensitive_query_values(
            "https://app.test/?%74oken=hidden&contact=alice%40example.com",
        );
        assert!(!url.contains("hidden"));
        assert!(!url.contains("alice"));
        let text = scrub_pii_text(
            "email=alice@example.com, call +1 (312) 555-0123 or use Bearer abcDEF_123=",
        );
        for secret in ["alice@example.com", "555-0123", "abcDEF_123"] {
            assert!(!text.contains(secret));
        }
    }

    #[test]
    fn json_body_scrubbing_redacts_nested_sensitive_fields() {
        let input = r#"{"nested":[{"password":"my-pass","credit_card":42,"session_id":false}],"profile":{"access_token":"abc","display":"Alice"}}"#;
        let result: Value = serde_json::from_str(&scrub_body_text(input)).unwrap();
        for key in ["password", "credit_card", "session_id"] {
            assert_eq!(result["nested"][0][key], "[REDACTED]");
        }
        assert_eq!(result["profile"]["access_token"], "[REDACTED]");
        assert_eq!(result["profile"]["display"], "Alice");
    }

    #[test]
    fn replay_preserves_headers_and_matches_body_but_skips_missing_payload() {
        let sandbox = farsite_testkit::TestSandbox::new("har-replay-payload");
        let path = sandbox.path().join("capture.har");
        let archive = json!({"log":{"entries":[
            {"request":{"method":"POST","url":"https://example.test/export","postData":{"text":"a=1"}},
              "response":{"status":302,"headers":[{"name":"Location","value":"/next"},{"name":"Set-Cookie","value":"sid=abc"},{"name":"Content-Length","value":"3"}],
              "content":{"text":"abc"}}},
            {"request":{"method":"GET","url":"https://example.test/missing"},
              "response":{"status":200,"content":{"size":42}}}
        ]}});
        std::fs::write(&path, archive.to_string()).unwrap();
        let (rules, skipped) = parse_har_to_mocks(&path, &[], false).unwrap();
        assert_eq!((rules.len(), skipped), (1, 1));
        assert_eq!(rules[0].extra_headers, [("Location".into(), "/next".into()), ("Set-Cookie".into(), "sid=abc".into())]);
        assert!(rules[0].matches_request_with_body("POST", "https://example.test/export", Some(b"a=1")));
        assert!(!rules[0].matches_request_with_body("POST", "https://example.test/export", Some(b"a=2")));
    }
}
