//! Pure-Rust static JS AST scanner (`oxc_parser`) extracting API endpoints,
//! GraphQL operations, and client-side routes from inline scripts and captured bundles.

use oxc_allocator::Allocator;
use oxc_ast::ast::{
    Argument, CallExpression, Expression, ObjectPropertyKind, PropertyKey, TemplateLiteral,
};
use oxc_ast_visit::{Visit, walk};
use oxc_parser::Parser;
use oxc_span::SourceType;
use serde::{Deserialize, Serialize};
use farsite_net::NetClient;
use farsite_proto::ApiAction;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};
use url::Url;

const MAX_AST_CACHE_ENTRIES: usize = 512;

#[derive(Default)]
struct AstScanCache {
    entries: HashMap<u64, SingleScriptScan>,
    order: Vec<u64>,
}

#[derive(Clone, Default)]
struct SingleScriptScan {
    endpoints: Vec<DiscoveredEndpoint>,
    routes: Vec<String>,
    graphql_ops: Vec<String>,
}

static AST_CACHE: OnceLock<RwLock<AstScanCache>> = OnceLock::new();
static AST_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static AST_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

/// Return `(hits, misses)` for the content-hashed `oxc_parser` AST scan cache.
pub fn ast_scan_cache_stats() -> (u64, u64) {
    (
        AST_CACHE_HITS.load(Ordering::Relaxed),
        AST_CACHE_MISSES.load(Ordering::Relaxed),
    )
}

fn hash_script(src: &str) -> u64 {
    let mut h = DefaultHasher::new();
    src.hash(&mut h);
    h.finish()
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DiscoveredEndpoint {
    pub method: String,
    pub path: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsScanReport {
    pub scripts_scanned: usize,
    pub endpoints: Vec<DiscoveredEndpoint>,
    pub routes: Vec<String>,
    pub graphql_ops: Vec<String>,
}

impl JsScanReport {
    pub fn filtered(&self, endpoints: bool, routes: bool, graphql: bool) -> Self {
        let all = !endpoints && !routes && !graphql;
        Self {
            scripts_scanned: self.scripts_scanned,
            endpoints: if all || endpoints {
                self.endpoints.clone()
            } else {
                Vec::new()
            },
            routes: if all || routes {
                self.routes.clone()
            } else {
                Vec::new()
            },
            graphql_ops: if all || graphql {
                self.graphql_ops.clone()
            } else {
                Vec::new()
            },
        }
    }
}

/// Scan an iterator of JavaScript source strings using `oxc_parser` with content-hash caching.
pub fn scan_js_sources<'a>(sources: impl IntoIterator<Item = &'a str>) -> JsScanReport {
    let mut endpoints = BTreeSet::new();
    let mut routes = BTreeSet::new();
    let mut graphql_ops = BTreeSet::new();
    let mut scripts_scanned = 0;

    let cache_lock = AST_CACHE.get_or_init(|| RwLock::new(AstScanCache::default()));

    for src in sources {
        if src.trim().is_empty() {
            continue;
        }
        scripts_scanned += 1;
        let digest = hash_script(src);

        if let Ok(cache) = cache_lock.read()
            && let Some(hit) = cache.entries.get(&digest)
        {
            AST_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
            endpoints.extend(hit.endpoints.iter().cloned());
            routes.extend(hit.routes.iter().cloned());
            graphql_ops.extend(hit.graphql_ops.iter().cloned());
            continue;
        }

        AST_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
        let mut local_ep = BTreeSet::new();
        let mut local_rt = BTreeSet::new();
        let mut local_gql = BTreeSet::new();

        let allocator = Allocator::default();
        let source_type = SourceType::mjs();
        let parsed = Parser::new(&allocator, src, source_type).parse();

        let mut visitor = JsScanner {
            endpoints: &mut local_ep,
            routes: &mut local_rt,
            graphql_ops: &mut local_gql,
        };
        visitor.visit_program(&parsed.program);

        let entry = SingleScriptScan {
            endpoints: local_ep.into_iter().collect(),
            routes: local_rt.into_iter().collect(),
            graphql_ops: local_gql.into_iter().collect(),
        };
        endpoints.extend(entry.endpoints.iter().cloned());
        routes.extend(entry.routes.iter().cloned());
        graphql_ops.extend(entry.graphql_ops.iter().cloned());

        if let Ok(mut cache) = cache_lock.write() {
            if !cache.entries.contains_key(&digest) {
                if cache.entries.len() >= MAX_AST_CACHE_ENTRIES && !cache.order.is_empty() {
                    let oldest = cache.order.remove(0);
                    cache.entries.remove(&oldest);
                }
                cache.order.push(digest);
            }
            cache.entries.insert(digest, entry);
        }
    }

    JsScanReport {
        scripts_scanned,
        endpoints: endpoints.into_iter().collect(),
        routes: routes.into_iter().collect(),
        graphql_ops: graphql_ops.into_iter().collect(),
    }
}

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
    let mut actions: BTreeMap<(String, String), ApiAction> = BTreeMap::new();
    let mut origin_csrf: BTreeMap<String, (String, String)> = BTreeMap::new();

    for ex in exchanges {
        let is_js = ex
            .content_type
            .as_deref()
            .is_some_and(|ct| ct.contains("javascript"))
            || ex.url.ends_with(".js");
        let is_api_like = ex.method != "GET"
            || ex.content_type
                .as_deref()
                .is_some_and(|ct| ct.contains("json") || ct.contains("graphql"))
            || ex.url.contains("/api/")
            || ex.url.contains("/graphql");

        let csrf = extract_csrf_header(&ex.request_headers)
            .or_else(|| extract_csrf_header(&ex.response_headers));
        if let (Some(tok), Ok(parsed)) = (&csrf, Url::parse(&ex.url)) {
            origin_csrf.insert(parsed.origin().ascii_serialization(), tok.clone());
        }

        if !is_api_like || is_js {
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
    let report = scan_js_sources(inline_scripts.iter().map(String::as_str));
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
    let mut actions: BTreeMap<(String, String), ApiAction> = BTreeMap::new();
    let mut origin_csrf: BTreeMap<String, (String, String)> = BTreeMap::new();

    for ex in net.history() {
        let is_api_like = ex.method != "GET"
            || ex.content_type
                .as_deref()
                .is_some_and(|ct| ct.contains("json") || ct.contains("graphql"))
            || ex.final_url.contains("/api/")
            || ex.final_url.contains("/graphql");

        let csrf = extract_csrf_header(&ex.request_headers)
            .or_else(|| extract_csrf_header(&ex.headers));
        if let (Some(tok), Ok(parsed)) = (&csrf, Url::parse(&ex.final_url)) {
            origin_csrf.insert(parsed.origin().ascii_serialization(), tok.clone());
        }

        if !is_api_like || ex.is_javascript() {
            continue;
        }

        let template = normalize_api_url(&ex.final_url);
        let key = (ex.method.to_ascii_uppercase(), template.clone());
        actions.insert(
            key,
            ApiAction {
                id: 0,
                method: ex.method.to_ascii_uppercase(),
                url_template: template,
                sample_url: ex.final_url,
                content_type: ex.content_type,
                csrf_header: csrf,
                source: "network".to_string(),
            },
        );
    }

    let base = Url::parse(base_url).ok();
    let report = scan_page_and_network(inline_scripts, net);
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

struct JsScanner<'a> {
    endpoints: &'a mut BTreeSet<DiscoveredEndpoint>,
    routes: &'a mut BTreeSet<String>,
    graphql_ops: &'a mut BTreeSet<String>,
}

impl<'a> Visit<'a> for JsScanner<'_> {
    fn visit_call_expression(&mut self, expr: &CallExpression<'a>) {
        self.inspect_call(expr);
        walk::walk_call_expression(self, expr);
    }

    fn visit_object_property(&mut self, prop: &oxc_ast::ast::ObjectProperty<'a>) {
        if let PropertyKey::StaticIdentifier(ident) = &prop.key
            && ident.name.as_str() == "path"
            && let Some(val) = extract_string_expr(&prop.value)
            && val.starts_with('/')
        {
            self.routes.insert(val);
        }
        walk::walk_object_property(self, prop);
    }

    fn visit_string_literal(&mut self, lit: &oxc_ast::ast::StringLiteral<'a>) {
        if let Some(s) = lit.value.as_str() {
            self.inspect_graphql_text(s);
        }
    }

    fn visit_template_literal(&mut self, tpl: &TemplateLiteral<'a>) {
        let joined = template_to_pattern(tpl);
        self.inspect_graphql_text(&joined);
        walk::walk_template_literal(self, tpl);
    }
}

impl JsScanner<'_> {
    fn inspect_call(&mut self, call: &CallExpression<'_>) {
        match &call.callee {
            Expression::Identifier(ident) if ident.name.as_str() == "fetch" => {
                if let Some(url) = call.arguments.first().and_then(extract_arg_string) {
                    let method = call
                        .arguments
                        .get(1)
                        .and_then(extract_method_from_options)
                        .unwrap_or_else(|| "GET".to_string());
                    self.endpoints.insert(DiscoveredEndpoint { method, path: url });
                }
            }
            Expression::StaticMemberExpression(member) => {
                let prop = member.property.name.as_str();
                match prop {
                    "get" | "post" | "put" | "patch" | "delete" => {
                        if let Expression::Identifier(obj) = &member.object
                            && matches!(obj.name.as_str(), "axios" | "http" | "api" | "client")
                            && let Some(url) = call.arguments.first().and_then(extract_arg_string)
                        {
                            self.endpoints.insert(DiscoveredEndpoint {
                                method: prop.to_ascii_uppercase(),
                                path: url,
                            });
                        }
                    }
                    "open" => {
                        if let (Some(method), Some(url)) = (
                            call.arguments.first().and_then(extract_arg_string),
                            call.arguments.get(1).and_then(extract_arg_string),
                        ) && matches!(
                            method.to_ascii_uppercase().as_str(),
                            "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD"
                        ) {
                            self.endpoints.insert(DiscoveredEndpoint {
                                method: method.to_ascii_uppercase(),
                                path: url,
                            });
                        }
                    }
                    "pushState" | "replaceState" => {
                        if let Some(route) = call.arguments.get(2).and_then(extract_arg_string)
                            && (route.starts_with('/') || route.starts_with('#'))
                        {
                            self.routes.insert(route);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn inspect_graphql_text(&mut self, text: &str) {
        let trimmed = text.trim();
        for kw in ["query ", "mutation ", "subscription "] {
            if let Some(rest) = trimmed.strip_prefix(kw) {
                let name: String = rest
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                if !name.is_empty() {
                    self.graphql_ops.insert(format!("{} {name}", kw.trim()));
                }
            }
        }
    }
}

fn extract_arg_string(arg: &Argument<'_>) -> Option<String> {
    arg.as_expression().and_then(extract_string_expr)
}

fn extract_string_expr(expr: &Expression<'_>) -> Option<String> {
    match expr {
        Expression::StringLiteral(s) => s.value.as_str().map(ToString::to_string),
        Expression::TemplateLiteral(tpl) => Some(template_to_pattern(tpl)),
        _ => None,
    }
}

fn template_to_pattern(tpl: &TemplateLiteral<'_>) -> String {
    let mut out = String::new();
    for (i, q) in tpl.quasis.iter().enumerate() {
        out.push_str(q.value.raw.as_str());
        if i < tpl.expressions.len() {
            out.push_str(":param");
        }
    }
    out
}

fn extract_method_from_options(arg: &Argument<'_>) -> Option<String> {
    let Expression::ObjectExpression(obj) = arg.as_expression()? else {
        return None;
    };
    for prop in &obj.properties {
        if let ObjectPropertyKind::ObjectProperty(p) = prop
            && let PropertyKey::StaticIdentifier(ident) = &p.key
            && ident.name.as_str() == "method"
            && let Some(m) = extract_string_expr(&p.value)
        {
            return Some(m.to_ascii_uppercase());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_endpoints_routes_and_graphql_from_minified_and_template_js() {
        let bundle = r#"
            const routes = [{ path: "/dashboard" }, { path: "/settings/billing" }];
            async function load(id) {
                await fetch(`/api/v2/invoices/${id}`, { method: "DELETE" });
                await axios.post("/api/v2/checkout", {});
                const x = new XMLHttpRequest();
                x.open("PUT", "/api/v2/profile");
                history.pushState({}, "", "/orders/complete");
                const q = `query GetInvoices { invoices { id amount } }`;
                const m = "mutation DeleteWorkspace { deleteWorkspace { ok } }";
            }
        "#;

        let report = scan_js_sources([bundle]);
        assert_eq!(report.scripts_scanned, 1);
        assert!(report.endpoints.contains(&DiscoveredEndpoint {
            method: "DELETE".into(),
            path: "/api/v2/invoices/:param".into(),
        }));
        assert!(report.endpoints.contains(&DiscoveredEndpoint {
            method: "POST".into(),
            path: "/api/v2/checkout".into(),
        }));
        assert!(report.endpoints.contains(&DiscoveredEndpoint {
            method: "PUT".into(),
            path: "/api/v2/profile".into(),
        }));
        assert!(report.routes.contains(&"/dashboard".to_string()));
        assert!(report.routes.contains(&"/settings/billing".to_string()));
        assert!(report.routes.contains(&"/orders/complete".to_string()));
        assert!(report.graphql_ops.contains(&"query GetInvoices".to_string()));
        assert!(report.graphql_ops.contains(&"mutation DeleteWorkspace".to_string()));
    }
}
