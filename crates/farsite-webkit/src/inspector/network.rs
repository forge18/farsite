use super::{Page, events::headers_object};
use crate::session::WebKitNetworkEntry;
use base64::Engine;
use farsite_net::RouteInterceptor;
use farsite_proto::{InterceptAction, InterceptStage};
use serde_json::{Value, json};
use std::collections::BTreeSet;

pub(super) fn headers(value: &Value) -> Vec<(String, String)> {
    value
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
        .collect()
}

fn needs_upstream(rule: &farsite_net::MockRule) -> bool {
    rule.patch_json.is_some() || (rule.replace_body.is_none() && rule.body.is_empty())
}

pub(super) fn response_patterns(routes: &RouteInterceptor) -> BTreeSet<String> {
    routes
        .rules()
        .iter()
        .filter(|r| r.stage == InterceptStage::Response && !needs_upstream(r))
        .map(|r| {
            // MockRule matches a suffix or ordered wildcard segments. Keep intersection
            // with the inspector broad enough for ignored query parameters.
            let pattern = if r.ignore_params.is_empty() {
                r.url_pattern.as_str()
            } else {
                r.url_pattern.split('?').next().unwrap_or("")
            };
            let mut regex = String::from(".*");
            for ch in pattern.chars() {
                if ch == '*' {
                    regex.push_str(".*");
                } else {
                    if ".+?()[]{}^$|\\".contains(ch) {
                        regex.push('\\');
                    }
                    regex.push(ch);
                }
            }
            if r.ignore_params.is_empty() && !pattern.ends_with('*') {
                regex.push('$');
            }
            regex
        })
        .collect()
}

impl Page {
    pub async fn change_response_patterns(
        &self,
        before: &RouteInterceptor,
        after: &RouteInterceptor,
    ) -> Result<(), crate::transport::WebKitError> {
        let old = response_patterns(before);
        let new = response_patterns(after);
        for pattern in new.difference(&old) {
            self.target(
                "Network.addInterception",
                json!({"url":pattern,"stage":"response","isRegex":true,"caseSensitive":true}),
            )
            .await?;
        }
        for pattern in old.difference(&new) {
            self.target(
                "Network.removeInterception",
                json!({"url":pattern,"stage":"response","isRegex":true,"caseSensitive":true}),
            )
            .await?;
        }
        Ok(())
    }

    pub(super) fn network_event(
        self: &std::sync::Arc<Self>,
        target: &str,
        method: &str,
        params: &Value,
    ) {
        let key = (
            target.to_string(),
            params["requestId"].as_str().unwrap_or("").to_string(),
        );
        let id = {
            let mut state = self.state.lock().unwrap();
            if method == "Network.requestWillBeSent" {
                let id = state.next_request;
                state.next_request += 1;
                state.request_ids.insert(key.clone(), id);
                state.request_documents.insert(
                    key.clone(),
                    params["documentURL"].as_str().unwrap_or("").to_string(),
                );
                let req = &params["request"];
                state.requests.insert(
                    id,
                    WebKitNetworkEntry {
                        id,
                        url: req["url"].as_str().unwrap_or("").to_string(),
                        method: req["method"].as_str().unwrap_or("GET").to_string(),
                        status: 0,
                        mime_type: None,
                        request_headers: headers(&req["headers"]),
                        request_body: req["postData"].as_str().map(str::to_string),
                        response_headers: Vec::new(),
                        failed: false,
                        body: None,
                    },
                );
            }
            let Some(id) = state.request_ids.get(&key).copied() else {
                return;
            };
            let Some(entry) = state.requests.get_mut(&id) else {
                return;
            };
            if method == "Network.responseReceived" {
                let response = &params["response"];
                entry.status = response["status"].as_u64().unwrap_or(0) as u16;
                entry.mime_type = response["mimeType"].as_str().map(str::to_string);
                entry.response_headers = headers(&response["headers"]);
            } else if method == "Network.loadingFailed" {
                entry.failed = true;
            }
            id
        };
        if method == "Network.loadingFinished" {
            let page = self.clone();
            tokio::spawn(async move {
                let result = page
                    .pipe
                    .target(
                        &page.id,
                        &key.0,
                        "Network.getResponseBody",
                        json!({"requestId":key.1}),
                    )
                    .await;
                if let Ok(body) = result
                    && let Some(text) = body["body"].as_str()
                {
                    let mut state = page.state.lock().unwrap();
                    if let Some(entry) = state.requests.get_mut(&id) {
                        entry.body = Some(text.to_string());
                    }
                }
            });
        }
    }

    pub(super) async fn intercept(&self, target: &str, method: &str, params: &Value, proxy: bool) {
        let rid = &params["requestId"];
        let request_stage = method == "Network.requestIntercepted";
        let stage = if request_stage { "request" } else { "response" };
        let mut command = "Network.interceptContinue";
        let mut body = json!({"requestId":rid,"stage":stage});
        if request_stage {
            let req = &params["request"];
            let url = req["url"].as_str().unwrap_or("");
            let method = req["method"].as_str().unwrap_or("GET");
            let (allowed, rule, auth) = {
                let mut state = self.state.lock().unwrap();
                let allowed = state.settings.policy.check(method, url).is_ok();
                let rule = if allowed {
                    state.settings.routes.match_request(method, url)
                } else {
                    None
                };
                let auth = state
                    .settings
                    .auth_origin
                    .as_ref()
                    .filter(|origin| {
                        reqwest::Url::parse(url)
                            .is_ok_and(|u| u.origin().ascii_serialization() == **origin)
                    })
                    .and_then(|_| {
                        state
                            .settings
                            .headers
                            .iter()
                            .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                    })
                    .map(|(_, v)| v.clone());
                (allowed, rule, auth)
            };
            if !allowed {
                command = "Network.interceptRequestWithError";
                body = json!({"requestId":rid,"errorType":"AccessControl"});
            } else if let Some(rule) = rule {
                if rule.delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
                }
                match rule.action {
                    InterceptAction::Abort => {
                        command = "Network.interceptRequestWithError";
                        body = json!({"requestId":rid,"errorType":"Cancellation"});
                    }
                    InterceptAction::Fulfill => {
                        command = "Network.interceptRequestWithResponse";
                        let mut hdrs = headers_object(&rule.extra_headers);
                        hdrs["Content-Type"] = json!(rule.content_type);
                        body = json!({"requestId":rid,"content":base64::engine::general_purpose::STANDARD.encode(rule.body),
                            "base64Encoded":true,"mimeType":rule.content_type,"status":rule.status,
                            "statusText":reqwest::StatusCode::from_u16(rule.status).ok().and_then(|s| s.canonical_reason()).unwrap_or("OK"),
                            "headers":hdrs});
                    }
                    InterceptAction::Continue => {}
                }
            }
            if command == "Network.interceptContinue"
                && let Some(auth) = auth
            {
                let mut hdrs = headers(&req["headers"]);
                hdrs.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
                hdrs.push(("Authorization".into(), auth));
                command = "Network.interceptWithRequest";
                body = json!({"requestId":rid,"headers":headers_object(&hdrs)});
            }
            // WebKit pauses responses before their body is available. For mutations
            // that depend on the original body, fetch the intercepted request once
            // and fulfill it with the mutated response instead of replaying a request.
            if matches!(
                command,
                "Network.interceptContinue" | "Network.interceptWithRequest"
            ) {
                let upstream = {
                    let mut state = self.state.lock().unwrap();
                    let policy = state.settings.policy.clone();
                    let guarded =
                        !policy.allow_origins.is_empty() || !policy.block_origins.is_empty();
                    let rule = state
                        .settings
                        .routes
                        .rules()
                        .iter()
                        .rev()
                        .find(|r| {
                            r.stage == InterceptStage::Response && r.matches_request(method, url)
                        })
                        .filter(|r| guarded || needs_upstream(r))
                        .cloned();
                    if let Some(rule) = &rule {
                        state.settings.routes.record_hit(&rule.url_pattern);
                    }
                    (guarded || rule.is_some())
                        .then(|| (state.settings.upstream.clone(), policy, rule))
                };
                if let Some((client, policy, rule)) = upstream {
                    let req_headers = if command == "Network.interceptWithRequest" {
                        body["headers"].clone()
                    } else {
                        req["headers"].clone()
                    };
                    let result = self
                        .fetch_upstream(
                            &client,
                            &policy,
                            rule.as_ref(),
                            target,
                            rid.as_str().unwrap_or(""),
                            req,
                            req_headers,
                        )
                        .await;
                    match result {
                        Ok(response) => {
                            command = "Network.interceptRequestWithResponse";
                            body = response;
                            body["requestId"] = rid.clone();
                        }
                        Err(_) => {
                            // Never continue after an upstream attempt: it may already
                            // have applied a non-idempotent request.
                            command = "Network.interceptRequestWithError";
                            body = json!({"requestId":rid,"errorType":"General"});
                        }
                    }
                }
            }
        } else {
            let resp = &params["response"];
            let url = resp["url"].as_str().unwrap_or("");
            let rule = {
                let mut state = self.state.lock().unwrap();
                let key = (target.to_string(), rid.as_str().unwrap_or("").to_string());
                let method = state
                    .request_ids
                    .get(&key)
                    .and_then(|id| state.requests.get(id))
                    .map(|e| e.method.clone())
                    .unwrap_or_else(|| "GET".into());
                state.settings.routes.match_response(&method, url, None)
            };
            if let Some(rule) = rule {
                if rule.delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
                }
                let bytes = if rule.patch_json.is_none()
                    && (rule.replace_body.is_some() || !rule.body.is_empty())
                {
                    Some(Vec::new())
                } else {
                    self.pipe
                        .target(
                            &self.id,
                            target,
                            "Network.getResponseBody",
                            json!({"requestId":rid}),
                        )
                        .await
                        .ok()
                        .and_then(|v| {
                            let text = v["body"].as_str()?;
                            if v["base64Encoded"] == true {
                                base64::engine::general_purpose::STANDARD.decode(text).ok()
                            } else {
                                Some(text.as_bytes().to_vec())
                            }
                        })
                };
                if let Some(bytes) = bytes {
                    let mutated = RouteInterceptor::apply_response_mutation(
                        &rule,
                        resp["status"].as_u64().unwrap_or(200) as u16,
                        headers(&resp["headers"]),
                        bytes,
                    );
                    command = "Network.interceptWithResponse";
                    body = json!({"requestId":rid,"content":base64::engine::general_purpose::STANDARD.encode(mutated.body),"base64Encoded":true,
                        "mimeType":resp["mimeType"],"status":mutated.status,"statusText":reqwest::StatusCode::from_u16(mutated.status).ok().and_then(|s|s.canonical_reason()).unwrap_or("OK"),
                        "headers":headers_object(&mutated.headers)});
                }
            }
        }
        let result = if proxy {
            self.proxy(command, body).await
        } else {
            self.pipe.target(&self.id, target, command, body).await
        };
        if result.is_err() && request_stage && command == "Network.interceptRequestWithResponse" {
            let fallback = json!({"requestId":rid,"errorType":"General"});
            let _ = if proxy {
                self.proxy("Network.interceptRequestWithError", fallback)
                    .await
            } else {
                self.pipe
                    .target(
                        &self.id,
                        target,
                        "Network.interceptRequestWithError",
                        fallback,
                    )
                    .await
            };
        } else if result.is_err() && command != "Network.interceptContinue" {
            let fallback = json!({"requestId":rid,"stage":stage});
            // Fail closed for rejected requests. A failed abort must not release the request.
            if command != "Network.interceptRequestWithError" {
                let _ = if proxy {
                    self.proxy("Network.interceptContinue", fallback).await
                } else {
                    self.pipe
                        .target(&self.id, target, "Network.interceptContinue", fallback)
                        .await
                };
            }
        }
    }
}
