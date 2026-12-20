//! Unified in-process route interception, hit-counting, and response-mutation engine
//! shared across Native (`NetClient`), Chrome (`farsite-cdp`), and Firefox (`farsite-bidi`).

use crate::client::{MockRule, apply_json_merge_patch};
use farsite_proto::{InterceptAction, InterceptStage};
use std::collections::BTreeMap;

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
        self.strict_unmatched_abort = false;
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
        self.match_rule(InterceptStage::Request, method, url, None, body)
            .or_else(|| {
                if self.strict_unmatched_abort
                    || self
                        .rules
                        .iter()
                        .any(|r| r.stage == InterceptStage::Request && r.strict_unmatched_abort)
                {
                    Some(MockRule::new("*", 0, "", Vec::new()).with_action(InterceptAction::Abort))
                } else {
                    None
                }
            })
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

    /// Apply a matched response-stage rule deterministically to an upstream HTTP response.
    pub fn apply_response_mutation(
        rule: &MockRule,
        orig_status: u16,
        mut headers: Vec<(String, String)>,
        mut body: Vec<u8>,
    ) -> MutatedResponse {
        let status = rule.status_override.unwrap_or(orig_status);
        headers.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("content-length")
                && !rule
                    .extra_headers
                    .iter()
                    .any(|(ek, _)| ek.eq_ignore_ascii_case(k))
        });
        headers.extend(rule.extra_headers.clone());

        let mut body_modified = false;
        if let Some(ref rep) = rule.replace_body {
            body = rep.as_bytes().to_vec();
            body_modified = true;
        } else if !rule.body.is_empty() && rule.patch_json.is_none() {
            body = rule.body.clone();
            body_modified = true;
        }
        if let Some(ref patch) = rule.patch_json {
            let orig_str = String::from_utf8_lossy(&body);
            if let Ok(patched) = apply_json_merge_patch(&orig_str, patch) {
                body = patched.into_bytes();
                body_modified = true;
            }
        }
        MutatedResponse {
            status,
            headers,
            body,
            body_modified,
        }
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
}
