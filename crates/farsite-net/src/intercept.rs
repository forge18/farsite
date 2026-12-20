//! Unified in-process route interception, hit-counting, and response-mutation engine
//! shared across Native (`NetClient`), Chrome (`farsite-cdp`), and Firefox (`farsite-bidi`).

use crate::client::{
    MockRule, apply_json_merge_patch, merge_headers, merge_request_headers,
    strip_cross_origin_headers,
};
use farsite_proto::{InterceptAction, InterceptStage};
use std::collections::BTreeMap;
use url::Url;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MutatedResponse {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub body_modified: bool,
}

/// Deep in-process interception store owning rules, newest-match precedence, hit counts,
/// and deterministic response-stage JSON merge-patch / body / header mutations.
#[derive(Debug, Clone, Default)]
pub struct RouteInterceptor {
    rules: Vec<MockRule>,
    hits: BTreeMap<String, usize>,
    unmatched_requests: Vec<String>,
    pub strict_unmatched_abort: bool,
}

impl RouteInterceptor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_rules(rules: Vec<MockRule>) -> Self {
        let mut interceptor = Self::new();
        for rule in rules {
            interceptor.add_rule(rule);
        }
        interceptor
    }

    pub fn add_rule(&mut self, mut rule: MockRule) {
        rule.remaining_times = rule.remaining_times.or(rule.times);
        self.rules.push(rule);
    }

    pub fn rules(&self) -> &[MockRule] {
        &self.rules
    }

    pub fn is_empty(&self) -> bool {
        self.rules.is_empty()
    }

    pub fn has_response_rules(&self) -> bool {
        self.rules
            .iter()
            .any(|r| r.stage == InterceptStage::Response)
    }

    pub fn clear(&mut self) {
        self.rules.clear();
        self.hits.clear();
        self.unmatched_requests.clear();
        self.strict_unmatched_abort = false;
    }

    pub fn unmatched_requests(&self) -> &[String] {
        &self.unmatched_requests
    }

    pub fn unroute(&mut self, url_pattern: Option<&str>) -> usize {
        let before = self.rules.len();
        match url_pattern {
            Some(pat) if !pat.is_empty() => {
                self.rules.retain(|r| r.url_pattern != pat);
                self.hits.remove(pat);
            }
            _ => {
                self.clear();
            }
        }
        before.saturating_sub(self.rules.len())
    }

    pub fn record_hit(&mut self, pattern: &str) {
        *self.hits.entry(pattern.to_string()).or_insert(0) += 1;
    }

    pub fn route_hits(&self, url_pattern: Option<&str>) -> BTreeMap<String, usize> {
        match url_pattern {
            Some(pat) if !pat.is_empty() => {
                let mut single = BTreeMap::new();
                single.insert(pat.to_string(), self.hits.get(pat).copied().unwrap_or(0));
                single
            }
            _ => self.hits.clone(),
        }
    }

    /// Match the newest request-stage rule and increment its hit counter.
    pub fn match_request(&mut self, method: &str, url: &str) -> Option<MockRule> {
        self.match_request_with_body(method, url, None)
    }

    pub fn match_request_with_body(
        &mut self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
    ) -> Option<MockRule> {
        let mut chain = self.request_chain(method, url, body);
        let mut terminal = chain.pop()?;
        if chain.is_empty() {
            return Some(terminal);
        }
        let mut accumulated = MockRule::new("", 200, "", Vec::new());
        let mut effective_url = Url::parse(url).ok();
        for rule in chain.iter().chain(std::iter::once(&terminal)) {
            if !rule.fallback && rule.action != InterceptAction::Continue {
                break;
            }
            if let Some(rewrite) = &rule.rewrite_url {
                if let Some(current) = &effective_url
                    && let Ok(next) = current.join(rewrite)
                {
                    if current.origin() != next.origin() {
                        strip_cross_origin_headers(&mut accumulated.extra_headers);
                    }
                    accumulated.rewrite_url = Some(next.to_string());
                    effective_url = Some(next);
                } else {
                    accumulated.rewrite_url = Some(rewrite.clone());
                }
            }
            if rule.rewrite_method.is_some() {
                accumulated.rewrite_method.clone_from(&rule.rewrite_method);
            }
            if rule.rewrite_post_data.is_some() {
                accumulated
                    .rewrite_post_data
                    .clone_from(&rule.rewrite_post_data);
                accumulated
                    .extra_headers
                    .retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
            }
            merge_request_headers(&mut accumulated.extra_headers, &rule.extra_headers);
        }
        terminal.rewrite_url = accumulated.rewrite_url;
        terminal.rewrite_method = accumulated.rewrite_method;
        terminal.rewrite_post_data = accumulated.rewrite_post_data;
        if terminal.action == InterceptAction::Continue {
            terminal.extra_headers = accumulated.extra_headers;
        }
        terminal.delay_ms = chain.iter().fold(terminal.delay_ms, |delay, rule| {
            delay.saturating_add(rule.delay_ms)
        });
        Some(terminal)
    }

    /// Return the matched fallback rules and terminal action in execution order.
    /// Each fallback updates the URL, method and body used to match older rules.
    pub(crate) fn request_chain(
        &mut self,
        method: &str,
        url: &str,
        body: Option<&[u8]>,
    ) -> Vec<MockRule> {
        let mut method = method.to_string();
        let mut url = url.to_string();
        let mut body = body.map(<[u8]>::to_vec);
        let mut chain = Vec::new();
        for rule in self.rules.iter_mut().rev() {
            if rule.stage != InterceptStage::Request
                || rule.remaining_times == Some(0)
                || !rule.matches_request_with_body(&method, &url, body.as_deref())
            {
                continue;
            }
            if let Some(remaining) = &mut rule.remaining_times {
                *remaining -= 1;
            }
            *self.hits.entry(rule.url_pattern.clone()).or_insert(0) += 1;
            chain.push(rule.clone());
            if !rule.fallback {
                return chain;
            }
            if let Some(rewrite) = &rule.rewrite_url {
                url = Url::parse(&url)
                    .and_then(|base| base.join(rewrite))
                    .map(|next| next.to_string())
                    .unwrap_or_else(|_| rewrite.clone());
            }
            if let Some(rewrite) = &rule.rewrite_method {
                method.clone_from(rewrite);
            }
            if let Some(rewrite) = &rule.rewrite_post_data {
                body = Some(rewrite.as_bytes().to_vec());
            }
        }
        if self.strict_unmatched_abort
            || self
                .rules
                .iter()
                .any(|r| r.stage == InterceptStage::Request && r.strict_unmatched_abort)
        {
            if self.unmatched_requests.len() == 200 {
                self.unmatched_requests.remove(0);
            }
            self.unmatched_requests.push(format!("{method} {url}"));
            chain.push(MockRule::new("*", 0, "", Vec::new()).with_action(InterceptAction::Abort));
        } else if !chain.is_empty() {
            chain.push(
                MockRule::new("*", 200, "", Vec::new()).with_action(InterceptAction::Continue),
            );
        }
        chain
    }

    /// Match the newest response-stage rule (checking the final and original URLs).
    pub fn match_response(
        &mut self,
        method: &str,
        final_url: &str,
        orig_url: Option<&str>,
    ) -> Option<MockRule> {
        self.match_response_with_body(method, final_url, orig_url, None)
    }

    pub fn match_response_with_body(
        &mut self,
        method: &str,
        final_url: &str,
        orig_url: Option<&str>,
        body: Option<&[u8]>,
    ) -> Option<MockRule> {
        self.match_rule(InterceptStage::Response, method, final_url, orig_url, body)
    }

    fn match_rule(
        &mut self,
        stage: InterceptStage,
        method: &str,
        url: &str,
        orig_url: Option<&str>,
        body: Option<&[u8]>,
    ) -> Option<MockRule> {
        for rule in self.rules.iter_mut().rev() {
            if rule.stage != stage
                || rule.remaining_times == Some(0)
                || !(rule.matches_request_with_body(method, url, body)
                    || orig_url.is_some_and(|u| rule.matches_request_with_body(method, u, body)))
            {
                continue;
            }
            if let Some(remaining) = &mut rule.remaining_times {
                *remaining -= 1;
            }
            *self.hits.entry(rule.url_pattern.clone()).or_insert(0) += 1;
            if !rule.fallback {
                return Some(rule.clone());
            }
        }
        None
    }

    /// Compatibility adapter for engines using the original infallible API.
    /// Use the checked variant to report invalid target or patch JSON.
    pub fn apply_response_mutation(
        rule: &MockRule,
        orig_status: u16,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> MutatedResponse {
        match Self::try_apply_response_mutation(rule, orig_status, headers.clone(), body.clone()) {
            Ok(response) => response,
            Err(_) => MutatedResponse {
                status: orig_status,
                headers,
                body,
                body_modified: false,
            },
        }
    }

    /// Apply response rewrites, returning an error for invalid JSON merge patches.
    pub fn try_apply_response_mutation(
        rule: &MockRule,
        orig_status: u16,
        mut headers: Vec<(String, String)>,
        mut body: Vec<u8>,
    ) -> Result<MutatedResponse, String> {
        let status = rule.status_override.unwrap_or(orig_status);
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        merge_headers(&mut headers, &rule.extra_headers);

        let mut body_modified = false;
        if let Some(ref rep) = rule.replace_body {
            body = rep.as_bytes().to_vec();
            body_modified = true;
        } else if !rule.body.is_empty() && rule.patch_json.is_none() {
            body = rule.body.clone();
            body_modified = true;
        }
        if let Some(ref patch) = rule.patch_json {
            let orig_str =
                std::str::from_utf8(&body).map_err(|e| format!("invalid target JSON: {e}"))?;
            body = apply_json_merge_patch(orig_str, patch)?.into_bytes();
            body_modified = true;
        }
        Ok(MutatedResponse {
            status,
            headers,
            body,
            body_modified,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn response_status_override_can_restore_success() {
        let mut rule = MockRule::new("*", 200, "text/plain", Vec::new());
        rule.status_override = Some(200);
        let result = RouteInterceptor::apply_response_mutation(&rule, 404, vec![], vec![]);
        assert_eq!(result.status, 200);
        rule.status_override = None;
        assert_eq!(
            RouteInterceptor::apply_response_mutation(&rule, 404, vec![], vec![]).status,
            404
        );
    }

    #[test]
    fn bounded_rules_expire_and_fallback_reaches_older_rules() {
        let older = MockRule::new("*", 201, "text/plain", vec![]);
        let mut newest = MockRule::new("*", 202, "text/plain", vec![]);
        newest.times = Some(1);
        let mut fallback = MockRule::new("*", 203, "text/plain", vec![]);
        fallback.fallback = true;
        fallback.times = Some(1);
        let mut routes = RouteInterceptor::from_rules(vec![older, newest, fallback]);
        assert_eq!(
            routes
                .match_request("GET", "https://x.test")
                .unwrap()
                .status,
            202
        );
        assert_eq!(
            routes
                .match_request("GET", "https://x.test")
                .unwrap()
                .status,
            201
        );
        assert_eq!(routes.route_hits(None)["*"], 3);
    }

    #[test]
    fn graphql_routes_match_method_and_request_body() {
        let mut rule =
            MockRule::new("*/graphql", 200, "application/json", vec![]).with_method("POST");
        rule.body_contains = Some("GetUser".into());
        let mut routes = RouteInterceptor::from_rules(vec![rule]);
        let url = "https://x.test/graphql";
        let query = br#"{"query":"query GetUser { user { id } }"}"#;
        assert!(
            routes
                .match_request_with_body("GET", url, Some(query))
                .is_none()
        );
        assert!(
            routes
                .match_request_with_body("POST", url, Some(b"Other"))
                .is_none()
        );
        assert!(routes.match_request("POST", url).is_none());
        assert!(
            routes
                .match_request_with_body("POST", url, Some(query))
                .is_some()
        );
    }

    #[test]
    fn route_interceptor_tracks_hits_and_mutates_responses() {
        let mut ic = RouteInterceptor::new();
        ic.add_rule(
            MockRule::new("*/api/user*", 201, "application/json", Vec::new())
                .with_stage(InterceptStage::Response)
                .with_patch_json(Some(r#"{"role":"admin","drop":null}"#.into()))
                .with_extra_headers(vec![("x-mod".into(), "1".into())]),
        );
        assert!(ic.has_response_rules());
        assert!(ic.match_request("GET", "https://x.test/api/user").is_none());
        let rule = ic
            .match_response("GET", "https://x.test/api/user", None)
            .expect("match response");
        assert_eq!(ic.route_hits(Some("*/api/user*"))["*/api/user*"], 1);

        let out = RouteInterceptor::apply_response_mutation(
            &rule,
            200,
            vec![("content-length".into(), "30".into())],
            br#"{"name":"a","role":"user","drop":1}"#.to_vec(),
        );
        assert_eq!(out.status, 201);
        assert!(out.body_modified);
        let parsed: serde_json::Value = serde_json::from_slice(&out.body).unwrap();
        assert_eq!(parsed["role"], "admin");
        assert!(parsed.get("drop").is_none());
        assert!(out.headers.iter().any(|(k, v)| k == "x-mod" && v == "1"));
        assert!(!out.headers.iter().any(|(k, _)| k == "content-length"));
        assert_eq!(ic.unroute(Some("*/api/user*")), 1);
        assert_eq!(ic.route_hits(Some("*/api/user*"))["*/api/user*"], 0);
    }

    #[test]
    fn malformed_merge_patch_returns_a_concrete_error() {
        let rule = MockRule::new("*", 200, "application/json", vec![])
            .with_patch_json(Some("invalid json".into()));
        let error =
            RouteInterceptor::try_apply_response_mutation(&rule, 200, vec![], b"{}".to_vec())
                .unwrap_err();
        assert!(error.contains("invalid patch JSON"));
    }

    #[test]
    fn multiple_fallbacks_compose_into_older_continue_rule() {
        let mut first = MockRule::new("/start", 200, "", vec![]);
        first.fallback = true;
        first.rewrite_url = Some("/middle/path".into());
        first.rewrite_method = Some("POST".into());
        first.extra_headers = vec![
            ("X-First".into(), "yes".into()),
            ("X-Override".into(), "old".into()),
        ];
        let mut second = MockRule::new("/middle/path", 200, "", vec![]).with_method("POST");
        second.fallback = true;
        second.rewrite_url = Some("target".into());
        second.rewrite_post_data = Some("changed".into());
        second.extra_headers = vec![("x-override".into(), "new".into())];
        let mut terminal =
            MockRule::new("/middle/target", 200, "", vec![]).with_action(InterceptAction::Continue);
        terminal.body_contains = Some("changed".into());
        let mut routes = RouteInterceptor::from_rules(vec![terminal, second, first]);
        let rule = routes.match_request("GET", "https://x.test/start").unwrap();
        assert_eq!(
            rule.rewrite_url.as_deref(),
            Some("https://x.test/middle/target")
        );
        assert_eq!(rule.rewrite_method.as_deref(), Some("POST"));
        assert_eq!(rule.rewrite_post_data.as_deref(), Some("changed"));
        assert_eq!(
            rule.extra_headers,
            vec![
                ("X-First".into(), "yes".into()),
                ("x-override".into(), "new".into())
            ]
        );
        assert_eq!(routes.route_hits(None).values().sum::<usize>(), 3);
    }
}
