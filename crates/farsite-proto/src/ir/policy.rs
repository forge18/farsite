//! HTTP capability policy (*ceLLMate*), emulation, dialog, intercept, and window wire contracts.

use serde::{Deserialize, Serialize};
use url::Url;

/// *ceLLMate*-style HTTP-layer capability policy enforced at the network boundary.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HttpPolicy {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allow_origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub block_origins: Vec<String>,
    #[serde(default)]
    pub read_only_http: bool,
    #[serde(default)]
    pub gate_mutations: bool,
}

impl HttpPolicy {
    pub fn is_empty(&self) -> bool {
        self.allow_origins.is_empty()
            && self.block_origins.is_empty()
            && !self.read_only_http
            && !self.gate_mutations
    }

    /// Monotonically merge `other` into `self` so restrictions can only tighten, never weaken.
    pub fn restrict_with(&mut self, other: &Self) {
        self.read_only_http |= other.read_only_http;
        self.gate_mutations |= other.gate_mutations;
        for origin in &other.block_origins {
            if !self.block_origins.iter().any(|o| o.eq_ignore_ascii_case(origin)) {
                self.block_origins.push(origin.clone());
            }
        }
        if other.allow_origins.is_empty() {
            return;
        }
        if self.allow_origins.is_empty() {
            self.allow_origins = other.allow_origins.clone();
            return;
        }
        let mut intersection = Vec::new();
        for a in &self.allow_origins {
            let a_host = Url::parse(a).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_else(|| a.clone());
            if other.allow_origins.iter().any(|b| origin_matches(b, a, &a_host))
                && !intersection.iter().any(|o: &String| o.eq_ignore_ascii_case(a))
            {
                intersection.push(a.clone());
            }
        }
        for b in &other.allow_origins {
            let b_host = Url::parse(b).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_else(|| b.clone());
            if self.allow_origins.iter().any(|a| origin_matches(a, b, &b_host))
                && !intersection.iter().any(|o: &String| o.eq_ignore_ascii_case(b))
            {
                intersection.push(b.clone());
            }
        }
        if intersection.is_empty() {
            // Two disjoint non-empty allowlists fail closed instead of reverting to allow-all.
            intersection.push("https://disjoint-policy.invalid".to_string());
        }
        self.allow_origins = intersection;
    }

    /// Deterministically validate an outbound HTTP request against this capability policy.
    pub fn check(&self, method: &str, raw_url: &str) -> Result<(), String> {
        let upper_method = method.to_ascii_uppercase();
        let is_mutating = matches!(
            upper_method.as_str(),
            "POST" | "PUT" | "PATCH" | "DELETE"
        );

        if self.read_only_http && is_mutating {
            return Err(format!(
                "HTTP policy (read_only_http) blocked {upper_method} {raw_url}"
            ));
        }

        if self.gate_mutations && is_mutating {
            return Err(format!(
                "HTTP policy (confirm_writes) gated mutating {upper_method} {raw_url}"
            ));
        }

        let has_origin_rules = !self.allow_origins.is_empty() || !self.block_origins.is_empty();
        match Url::parse(raw_url) {
            Ok(parsed) => {
                if has_origin_rules && !matches!(parsed.scheme(), "http" | "https") {
                    return Err(format!(
                        "HTTP policy blocked non-HTTP scheme '{}' in {raw_url}",
                        parsed.scheme()
                    ));
                }
                let origin = parsed.origin().ascii_serialization();
                let host = parsed.host_str().unwrap_or("");

                if self
                    .block_origins
                    .iter()
                    .any(|b| origin_matches(b, &origin, host))
                {
                    return Err(format!(
                        "HTTP policy (block_origins) blocked {upper_method} {raw_url}"
                    ));
                }

                if !self.allow_origins.is_empty()
                    && !self
                        .allow_origins
                        .iter()
                        .any(|a| origin_matches(a, &origin, host))
                {
                    return Err(format!(
                        "HTTP policy (allow_origins) blocked cross-origin {upper_method} {raw_url} (origin={origin})"
                    ));
                }
            }
            Err(_) if has_origin_rules => {
                return Err(format!(
                    "HTTP policy rejected unparseable URL '{raw_url}'"
                ));
            }
            Err(_) => {}
        }

        Ok(())
    }
}

fn origin_matches(pattern: &str, origin: &str, host: &str) -> bool {
    let p = pattern.trim().trim_end_matches('/');
    if p.eq_ignore_ascii_case(origin) || p.eq_ignore_ascii_case(host) {
        return true;
    }
    if let Some(suffix) = p.strip_prefix("*.") {
        return host.eq_ignore_ascii_case(suffix)
            || host
                .to_ascii_lowercase()
                .ends_with(&format!(".{}", suffix.to_ascii_lowercase()));
    }
    false
}


/// Callable session-authenticated Shadow API discovered from network traffic + JS scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiAction {
    pub id: u64,
    pub method: String,
    pub url_template: String,
    pub sample_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub csrf_header: Option<(String, String)>,
    pub source: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EmulateConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub viewport: Option<(u32, u32)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dpr: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_mobile: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub has_touch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geolocation: Option<(f64, f64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offline: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub landscape: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color_scheme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reduced_motion: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub throttle: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grant_permissions: Vec<String>,
    #[serde(default)]
    pub clear_permissions: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefers_contrast: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forced_colors: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cpu_throttle: Option<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DialogAction {
    Accept,
    Dismiss,
}


#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterceptAction {
    #[default]
    Fulfill,
    Abort,
    Continue,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterceptStage {
    #[default]
    Request,
    Response,
}


#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum WindowOp {
    Get,
    Maximize,
    Minimize,
    Fullscreen,
    Restore,
    SetRect {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        width: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        height: Option<u32>,
    },
}

#[cfg(test)]
mod tests {
    use super::HttpPolicy;

    #[test]
    fn http_policy_restrict_with_is_monotonic_and_fails_closed_on_disjoint_allowlists() {
        let mut p = HttpPolicy {
            allow_origins: vec!["https://a.test".into()],
            block_origins: vec!["https://bad.test".into()],
            read_only_http: true,
            gate_mutations: false,
        };
        p.restrict_with(&HttpPolicy {
            allow_origins: vec!["https://b.test".into()],
            block_origins: vec!["https://worse.test".into()],
            read_only_http: false,
            gate_mutations: true,
        });
        assert!(p.read_only_http && p.gate_mutations);
        assert!(p.check("GET", "https://a.test/").is_err());
        assert!(p.check("GET", "https://b.test/").is_err());
        assert!(p.check("GET", "https://worse.test/").is_err());
    }
}

