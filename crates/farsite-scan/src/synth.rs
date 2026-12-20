//! Network exchange metadata and HTTP action synthesis.

use crate::ast::{DiscoveredEndpoint, JsScanReport, scan_js_sources};
use farsite_net::NetClient;
use farsite_proto::ApiAction;
use std::collections::{BTreeMap, BTreeSet};
use url::Url;

/// Scan inline page scripts plus all downloaded JS bundles captured in [`NetClient`].
pub fn scan_page_and_network(inline_scripts: &[String], net: &NetClient) -> JsScanReport {
    let captured: Vec<String> = net
        .captured_scripts()
        .into_iter()
        .map(|e| e.body_text())
        .collect();
    let refs: Vec<&str> = inline_scripts
        .iter()
        .map(String::as_str)
        .chain(captured.iter().map(String::as_str))
        .collect();
    scan_js_sources(refs)
}

/// Engine-agnostic HTTP exchange summary for Shadow-API synthesis across native, Chrome, and Firefox.
#[derive(Debug, Clone)]
pub struct CapturedApiExchange {
    pub method: String,
    pub url: String,
    pub content_type: Option<String>,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
}

/// *Beyond Browsing* / *Kuri* Shadow-API synthesizer over engine-agnostic exchanges + inline scripts.
pub fn synthesize_api_actions_from_exchanges(
    base_url: &str,
    inline_scripts: &[String],
    exchanges: &[CapturedApiExchange],
) -> Vec<ApiAction> {
    let report = scan_js_sources(inline_scripts.iter().map(String::as_str));
    synthesize_actions(base_url, report, exchanges)
}

fn synthesize_actions(
    base_url: &str,
    report: JsScanReport,
    exchanges: &[CapturedApiExchange],
) -> Vec<ApiAction> {
    let mut actions: BTreeMap<(String, String), ApiAction> = BTreeMap::new();
    let mut origin_csrf: BTreeMap<String, (String, String)> = BTreeMap::new();

    for ex in exchanges {
        let csrf = extract_csrf_header(&ex.request_headers)
            .or_else(|| extract_csrf_header(&ex.response_headers));
        if let (Some(tok), Ok(parsed)) = (&csrf, Url::parse(&ex.url)) {
            origin_csrf.insert(parsed.origin().ascii_serialization(), tok.clone());
        }

        if !is_api_exchange(ex) {
            continue;
        }

        let template = normalize_api_url(&ex.url);
        let key = (ex.method.to_ascii_uppercase(), template.clone());
        actions.insert(
            key,
            ApiAction {
                id: 0,
                method: ex.method.to_ascii_uppercase(),
                url_template: template,
                sample_url: ex.url.clone(),
                content_type: ex.content_type.clone(),
                csrf_header: csrf,
                source: "network".to_string(),
            },
        );
    }

    let base = Url::parse(base_url).ok();
    for ep in report.endpoints {
        let resolved = resolve_endpoint_url(base.as_ref(), &ep.path);
        let template = normalize_api_url(&resolved);
        let key = (ep.method.to_ascii_uppercase(), template.clone());
        actions.entry(key).or_insert_with(|| {
            let csrf = Url::parse(&resolved)
                .ok()
                .and_then(|u| origin_csrf.get(&u.origin().ascii_serialization()).cloned());
            ApiAction {
                id: 0,
                method: ep.method.to_ascii_uppercase(),
                url_template: template,
                sample_url: resolved,
                content_type: Some("application/json".to_string()),
                csrf_header: csrf,
                source: "js_ast".to_string(),
            }
        });
    }

    actions
        .into_values()
        .enumerate()
        .map(|(i, mut act)| {
            act.id = (i + 1) as u64;
            act
        })
        .collect()
}

/// *Beyond Browsing* / *Kuri* Shadow-API synthesizer: merges live captured JSON/API exchanges
/// (with CSRF headers + content types) and `oxc_parser` static JS endpoints into callable [`ApiAction`]s.
pub fn synthesize_api_actions(
    base_url: &str,
    inline_scripts: &[String],
    net: &NetClient,
) -> Vec<ApiAction> {
    let report = scan_page_and_network(inline_scripts, net);
    let exchanges: Vec<_> = net.map_history(|ex| CapturedApiExchange {
        method: ex.method.clone(),
        url: ex.final_url.clone(),
        content_type: ex.content_type.clone(),
        request_headers: ex.request_headers.clone(),
        response_headers: ex.headers.clone(),
    });
    synthesize_actions(base_url, report, &exchanges)
}

/// Scan supplied JavaScript and discover observed HTTP API endpoints from exchange metadata.
/// CapturedApiExchange carries headers and URLs; supply downloaded JS source in
/// inline_scripts when AST discovery from bundles is needed.
pub fn scan_page_and_exchanges(
    inline_scripts: &[String],
    exchanges: &[CapturedApiExchange],
) -> JsScanReport {
    let mut report = scan_js_sources(inline_scripts.iter().map(String::as_str));
    let mut endpoints: BTreeSet<_> = report.endpoints.into_iter().collect();
    endpoints.extend(exchanges.iter().filter(|ex| is_api_exchange(ex)).map(|ex| {
        DiscoveredEndpoint {
            method: ex.method.to_ascii_uppercase(),
            path: ex.url.clone(),
        }
    }));
    report.endpoints = endpoints.into_iter().collect();
    report
}

fn is_api_exchange(ex: &CapturedApiExchange) -> bool {
    let is_js = ex
        .content_type
        .as_deref()
        .is_some_and(|ct| ct.contains("javascript") || ct.contains("ecmascript"))
        || ex.url.ends_with(".js")
        || ex.url.ends_with(".mjs");
    !is_js
        && (ex.method != "GET"
            || ex
                .content_type
                .as_deref()
                .is_some_and(|ct| ct.contains("json") || ct.contains("graphql"))
            || ex.url.contains("/api/")
            || ex.url.contains("/graphql"))
}

fn extract_csrf_header(headers: &[(String, String)]) -> Option<(String, String)> {
    for (k, v) in headers {
        let low = k.to_ascii_lowercase();
        if matches!(
            low.as_str(),
            "x-csrf-token" | "x-xsrf-token" | "csrf-token" | "x-csrftoken"
        ) && !v.trim().is_empty()
        {
            return Some((k.clone(), v.clone()));
        }
    }
    None
}

fn resolve_endpoint_url(base: Option<&Url>, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        return path.to_string();
    }
    if let Some(b) = base
        && let Ok(joined) = b.join(path)
    {
        return joined.to_string();
    }
    path.to_string()
}

fn normalize_api_url(raw: &str) -> String {
    let Ok(parsed) = Url::parse(raw) else {
        return raw.to_string();
    };
    let origin = parsed.origin().ascii_serialization();
    let normalized_path = parsed
        .path()
        .split('/')
        .map(|seg| {
            if seg.is_empty() || seg.starts_with(':') {
                seg.to_string()
            } else if seg.chars().all(|c| c.is_ascii_digit()) {
                ":id".to_string()
            } else if seg.len() == 36
                && seg.chars().filter(|&c| c == '-').count() == 4
                && seg.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
            {
                ":uuid".to_string()
            } else {
                seg.to_string()
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("{origin}{normalized_path}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exchange_scan_combines_inline_and_observed_endpoints_without_net_client() {
        let exchanges = [CapturedApiExchange {
            method: "POST".into(),
            url: "https://shop.test/api/orders".into(),
            content_type: Some("application/json".into()),
            request_headers: vec![],
            response_headers: vec![],
        }];
        let report = scan_page_and_exchanges(&["fetch('/api/profile')".into()], &exchanges);
        assert_eq!(report.scripts_scanned, 1);
        assert_eq!(
            report.endpoints,
            vec![
                DiscoveredEndpoint {
                    method: "GET".into(),
                    path: "/api/profile".into()
                },
                DiscoveredEndpoint {
                    method: "POST".into(),
                    path: "https://shop.test/api/orders".into()
                },
            ]
        );
    }
}
