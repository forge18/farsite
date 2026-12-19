//! Postman-inspired API workflow helpers: `{{var}}` interpolation, inline response
//! assertions (`status=200`, `$.path=val`, `header.x~y`, `body~sub`), and safe `curl` export.

use serde::{Deserialize, Serialize};
use farsite_net::CapturedExchange;
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssertionResult {
    pub expr: String,
    pub passed: bool,
    pub detail: String,
}

/// Replace `{{key}}` placeholders with session environment variables.
/// Unknown placeholders are left untouched so callers can spot typos immediately.
pub fn interpolate_vars(input: &str, vars: &BTreeMap<String, String>) -> String {
    if vars.is_empty() || !input.contains("{{") {
        return input.to_string();
    }
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        if let Some(end) = after.find("}}") {
            let key = after[..end].trim();
            if let Some(val) = vars.get(key) {
                out.push_str(val);
            } else {
                out.push_str("{{");
                out.push_str(&after[..end]);
                out.push_str("}}");
            }
            rest = &after[end + 2..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    out
}

/// Parse a `.env` or JSON key/value file into environment variables.
pub fn parse_env_file(raw: &str) -> Result<BTreeMap<String, String>, String> {
    let trimmed = raw.trim();
    if trimmed.starts_with('{') {
        let val: serde_json::Value =
            serde_json::from_str(trimmed).map_err(|e| format!("invalid JSON env file: {e}"))?;
        let obj = val
            .as_object()
            .ok_or_else(|| "JSON env file must be a flat object".to_string())?;
        let mut out = BTreeMap::new();
        for (k, v) in obj {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            out.insert(k.clone(), s);
        }
        return Ok(out);
    }

    let mut out = BTreeMap::new();
    for line in raw.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let l = l.strip_prefix("export ").unwrap_or(l).trim();
        let Some((k, v)) = l.split_once('=') else {
            continue;
        };
        let key = k.trim().to_string();
        let val = v
            .trim()
            .trim_matches('"')
            .trim_matches('\'')
            .to_string();
        if !key.is_empty() {
            out.insert(key, val);
        }
    }
    Ok(out)
}

/// Evaluate declarative response assertions:
/// - `status=200`, `status>=200`, `status<400`
/// - `header.<name>=<val>`, `header.<name>~<substr>`
/// - `body~<substr>`
/// - `$.a.b.0=<val>`, `$.a.b.0~<substr>`, `$.a.b` (existence check)
pub fn evaluate_assertions(
    status: u16,
    headers: &[(String, String)],
    body: &str,
    assertions: &[String],
) -> Vec<AssertionResult> {
    let parsed_json: Option<serde_json::Value> = serde_json::from_str(body).ok();
    assertions
        .iter()
        .map(|expr| eval_one(expr.trim(), status, headers, body, parsed_json.as_ref()))
        .collect()
}

fn eval_one(
    expr: &str,
    status: u16,
    headers: &[(String, String)],
    body: &str,
    json: Option<&serde_json::Value>,
) -> AssertionResult {
    if let Some(rest) = expr.strip_prefix("status") {
        let (passed, detail) = if let Some(n) = rest.strip_prefix(">=").and_then(|s| s.trim().parse::<u16>().ok()) {
            (status >= n, format!("status={status} (expected >={n})"))
        } else if let Some(n) = rest.strip_prefix("<=").and_then(|s| s.trim().parse::<u16>().ok()) {
            (status <= n, format!("status={status} (expected <={n})"))
        } else if let Some(n) = rest.strip_prefix('>').and_then(|s| s.trim().parse::<u16>().ok()) {
            (status > n, format!("status={status} (expected >{n})"))
        } else if let Some(n) = rest.strip_prefix('<').and_then(|s| s.trim().parse::<u16>().ok()) {
            (status < n, format!("status={status} (expected <{n})"))
        } else if let Some(n) = rest.strip_prefix('=').and_then(|s| s.trim().parse::<u16>().ok()) {
            (status == n, format!("status={status} (expected ={n})"))
        } else {
            (false, format!("invalid status assertion '{expr}'"))
        };
        return AssertionResult {
            expr: expr.to_string(),
            passed,
            detail,
        };
    }

    if let Some(sub) = expr.strip_prefix("body~") {
        let passed = body.contains(sub);
        return AssertionResult {
            expr: expr.to_string(),
            passed,
            detail: if passed {
                format!("body contains '{sub}'")
            } else {
                format!("body did not contain '{sub}'")
            },
        };
    }

    if let Some(rest) = expr.strip_prefix("header.") {
        if let Some((name, expected)) = rest.split_once('~') {
            let actual = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name.trim()))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            let passed = actual.to_ascii_lowercase().contains(&expected.trim().to_ascii_lowercase());
            return AssertionResult {
                expr: expr.to_string(),
                passed,
                detail: format!("header.{name}='{actual}'"),
            };
        }
        if let Some((name, expected)) = rest.split_once('=') {
            let actual = headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(name.trim()))
                .map(|(_, v)| v.as_str())
                .unwrap_or("");
            let passed = actual.eq_ignore_ascii_case(expected.trim());
            return AssertionResult {
                expr: expr.to_string(),
                passed,
                detail: format!("header.{name}='{actual}' (expected '{}')", expected.trim()),
            };
        }
    }

    if let Some(rest) = expr.strip_prefix("$.") {
        let Some(root) = json else {
            return AssertionResult {
                expr: expr.to_string(),
                passed: false,
                detail: "response body is not valid JSON".to_string(),
            };
        };
        if let Some((path, expected)) = rest.split_once('~') {
            let actual = resolve_json_path(root, path).map(json_scalar_str);
            let passed = actual.as_deref().is_some_and(|a| a.contains(expected));
            return AssertionResult {
                expr: expr.to_string(),
                passed,
                detail: format!("$.{path}={actual:?}"),
            };
        }
        if let Some((path, expected)) = rest.split_once('=') {
            let actual = resolve_json_path(root, path).map(json_scalar_str);
            let passed = actual.as_deref() == Some(expected.trim());
            return AssertionResult {
                expr: expr.to_string(),
                passed,
                detail: format!("$.{path}={actual:?} (expected '{}')", expected.trim()),
            };
        }
        let exists = resolve_json_path(root, rest).is_some();
        return AssertionResult {
            expr: expr.to_string(),
            passed: exists,
            detail: if exists {
                format!("$.{rest} exists")
            } else {
                format!("$.{rest} missing")
            },
        };
    }

    AssertionResult {
        expr: expr.to_string(),
        passed: false,
        detail: format!("unsupported assertion syntax '{expr}'"),
    }
}

fn resolve_json_path<'a>(root: &'a serde_json::Value, path: &str) -> Option<&'a serde_json::Value> {
    let mut cur = root;
    for seg in path.split('.') {
        if seg.is_empty() {
            continue;
        }
        if let Ok(idx) = seg.parse::<usize>() {
            cur = cur.get(idx)?;
        } else {
            cur = cur.get(seg)?;
        }
    }
    Some(cur)
}

fn json_scalar_str(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Convert a captured network exchange into a shell-escaped `curl` command.
/// Redacts auth/cookie/CSRF headers by default unless `include_auth` is true.
pub fn format_exchange_as_curl(ex: &CapturedExchange, include_auth: bool) -> String {
    let mut parts = vec![format!("curl -X {} {}", ex.method, shell_quote(&ex.url))];
    for (k, v) in &ex.request_headers {
        let low = k.to_ascii_lowercase();
        let is_sensitive = matches!(
            low.as_str(),
            "authorization"
                | "cookie"
                | "proxy-authorization"
                | "x-api-key"
                | "x-csrf-token"
                | "x-xsrf-token"
                | "csrf-token"
        );
        let value = if is_sensitive && !include_auth {
            "<REDACTED>"
        } else {
            v.as_str()
        };
        parts.push(format!("-H {}", shell_quote(&format!("{k}: {value}"))));
    }
    parts.join(" \\\n  ")
}

fn shell_quote(s: &str) -> String {
    let escaped = s.replace('\'', "'\\''");
    format!("'{escaped}'")
}
