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

