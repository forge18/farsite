//! Unified in-process route interception, hit-counting, and response-mutation engine
//! shared across Native (`NetClient`), Chrome (`farsite-cdp`), and Firefox (`farsite-bidi`).

use crate::client::{MockRule, apply_json_merge_patch};
use farsite_proto::InterceptStage;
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
}

impl RouteInterceptor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn from_rules(rules: Vec<MockRule>) -> Self {
        Self {
            rules,
            hits: BTreeMap::new(),
        }
    }

    pub fn add_rule(&mut self, rule: MockRule) {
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
    }

    pub fn unroute(&mut self, url_pattern: Option<&str>) -> usize {
        let before = self.rules.len();
        match url_pattern {
            Some(pat) if !pat.is_empty() => {
                self.rules.retain(|r| r.url_pattern != pat);
                self.hits.remove(pat);
            }
            _ => {
                self.rules.clear();
                self.hits.clear();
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
        let matched = self
            .rules
            .iter()
            .rev()
            .find(|r| r.stage == InterceptStage::Request && r.matches_request(method, url))
            .cloned();
        if let Some(ref rule) = matched {
            self.record_hit(&rule.url_pattern);
        }
        matched
    }

    /// Match the newest response-stage rule (checking `final_url` then optional `orig_url`)
    /// and increment its hit counter.
    pub fn match_response(
        &mut self,
        method: &str,
        final_url: &str,
        orig_url: Option<&str>,
    ) -> Option<MockRule> {
        let matched = self
            .rules
            .iter()
            .rev()
            .find(|r| {
                r.stage == InterceptStage::Response
                    && (r.matches_request(method, final_url)
                        || orig_url.is_some_and(|u| r.matches_request(method, u)))
            })
            .cloned();
        if let Some(ref rule) = matched {
            self.record_hit(&rule.url_pattern);
        }
        matched
    }

    /// Apply a matched response-stage rule deterministically to an upstream HTTP response.
    pub fn apply_response_mutation(
        rule: &MockRule,
        orig_status: u16,
        mut headers: Vec<(String, String)>,
        mut body: Vec<u8>,
    ) -> MutatedResponse {
        let status = if rule.status > 0 && rule.status != 200 {
            rule.status
        } else {
            orig_status
        };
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
