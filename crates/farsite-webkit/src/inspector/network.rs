use super::{Page, events::headers_object};
use crate::launcher::redact_proxy_authorization;
use crate::{pipe::transport, session::WebKitNetworkEntry, transport::WebKitError};
use base64::Engine;
use farsite_net::{MockRule, RouteInterceptor};
use farsite_proto::{HttpPolicy, InterceptAction, InterceptStage};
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

pub(super) fn merge_headers(headers: &mut Vec<(String, String)>, additions: &[(String, String)]) {
    headers.retain(|(k, _)| {
        !additions
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case(k))
    });
    headers.extend_from_slice(additions);
}

fn needs_upstream(rule: &MockRule) -> bool {
    let headers_or_status = rule.status_override.is_some() || !rule.extra_headers.is_empty();
    match rule.action {
        InterceptAction::Abort => true,
        InterceptAction::Continue => headers_or_status,
        InterceptAction::Fulfill => {
            rule.patch_json.is_some()
                || (rule.replace_body.is_none() && rule.body.is_empty() && headers_or_status)
        }
    }
}

pub(super) fn response_patterns(routes: &RouteInterceptor) -> BTreeSet<String> {
    // Match final and original URLs, including rewritten and redirected requests.
    routes
        .has_response_rules()
        .then(|| ".*".to_string())
        .into_iter()
        .collect()
}

pub(super) fn request_body(req: &Value) -> Option<Vec<u8>> {
    let raw = req["postData"].as_str()?;
    base64::engine::general_purpose::STANDARD.decode(raw).ok()
}

fn request_body_utf8(req: &Value) -> Option<String> {
    request_body(req).and_then(|bytes| String::from_utf8(bytes).ok())
}

fn select_response(
    routes: &mut RouteInterceptor,
    req: &Value,
    url: &str,
    original_url: &str,
) -> Option<MockRule> {
    let body = request_body(req);
    routes
        .match_response_with_body(
            req["method"].as_str().unwrap_or("GET"),
            url,
            Some(original_url),
            body.as_deref(),
        )
        .or_else(|| {
            routes
                .rules()
                .iter()
                .any(|r| r.stage == InterceptStage::Response && r.strict_unmatched_abort)
                .then(|| MockRule::new("*", 0, "", vec![]).with_action(InterceptAction::Abort))
        })
}

fn requires_upstream(routes: &RouteInterceptor) -> bool {
    // The inspector can replace a paused response, but cannot read its body or
    // abort it. Fetch once before fulfillment while such rules are active so a
    // redirect can be matched against its final URL as well as its original URL.
    routes.rules().iter().any(|r| {
        r.stage == InterceptStage::Response
            && (r.strict_unmatched_abort
                || (r.remaining_times != Some(0) && !r.fallback && needs_upstream(r)))
    })
}

fn rewritten_request(
    req: &Value,
    rule: Option<&MockRule>,
    policy: &HttpPolicy,
    auth: Option<(&str, &str)>,
) -> Result<(Value, Value), WebKitError> {
    let mut effective = req.clone();
    let url = req["url"].as_str().unwrap_or("");
    let mut params = json!({});
    let mut hdrs = headers(&req["headers"]);
    let mut changed = false;
    if let Some(rule) = rule {
        if let Some(rewrite) = &rule.rewrite_url {
            let rewritten = reqwest::Url::parse(url)
                .and_then(|base| base.join(rewrite))
                .map_err(|e| transport(e.to_string()))?;
            if farsite_runtime::url_origin(url) != farsite_runtime::url_origin(rewritten.as_str()) {
                hdrs.retain(|(k, _)| {
                    matches!(
                        k.to_ascii_lowercase().as_str(),
                        "accept"
                            | "accept-language"
                            | "accept-encoding"
                            | "user-agent"
                            | "content-type"
                            | "content-length"
                            | "content-encoding"
                            | "transfer-encoding"
                    )
                });
                changed = true;
            }
            params["url"] = json!(rewritten.as_str());
            effective["url"] = params["url"].clone();
        }
        if let Some(method) = &rule.rewrite_method {
            params["method"] = json!(method);
            effective["method"] = params["method"].clone();
        }
        if let Some(data) = &rule.rewrite_post_data {
            let encoded = base64::engine::general_purpose::STANDARD.encode(data);
            params["postData"] = json!(encoded);
            effective["postData"] = json!(encoded);
            hdrs.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
            changed = true;
        }
        merge_headers(&mut hdrs, &rule.extra_headers);
        changed |= !rule.extra_headers.is_empty();
    }
    let effective_url = effective["url"].as_str().unwrap_or("");
    policy
        .check(effective["method"].as_str().unwrap_or("GET"), effective_url)
        .map_err(transport)?;
    if let Some((origin, value)) = auth
        && farsite_runtime::url_origin(effective_url) == origin
        && !hdrs
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
    {
        hdrs.push(("Authorization".into(), value.into()));
        changed = true;
    }
    if changed {
        params["headers"] = headers_object(&hdrs);
        effective["headers"] = params["headers"].clone();
    }
    Ok((effective, params))
}

pub(super) fn fulfillment(
    status: u16,
    mime: &str,
    headers: &[(String, String)],
    bytes: &[u8],
) -> Value {
    let mime = headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map_or(mime, |(_, v)| v.as_str());
    json!({"content":base64::engine::general_purpose::STANDARD.encode(bytes),"base64Encoded":true,
        "mimeType":mime,"status":status,"statusText":reqwest::StatusCode::from_u16(status).ok().and_then(|s|s.canonical_reason()).unwrap_or("OK"),
        "headers":headers_object(headers)})
}

pub(super) fn mutate_response(
    rule: &MockRule,
    status: u16,
    hdrs: Vec<(String, String)>,
    bytes: Vec<u8>,
) -> farsite_net::intercept::MutatedResponse {
    if rule.action == InterceptAction::Continue {
        let mut rule = rule.clone();
        rule.body.clear();
        rule.replace_body = None;
        rule.patch_json = None;
        return RouteInterceptor::apply_response_mutation(&rule, status, hdrs, bytes);
    }
    if rule.patch_json.is_some()
        && rule.replace_body.is_none()
        && std::str::from_utf8(&bytes).is_err()
    {
        // A JSON patch cannot be applied to invalid UTF-8. Preserve the upstream bytes.
        let mut rule = rule.clone();
        rule.patch_json = None;
        rule.body.clear();
        return RouteInterceptor::apply_response_mutation(&rule, status, hdrs, bytes);
    }
    RouteInterceptor::apply_response_mutation(rule, status, hdrs, bytes)
}

impl Page {
    pub async fn change_response_patterns(
        &self,
        before: &RouteInterceptor,
        after: &RouteInterceptor,
    ) -> Result<(), WebKitError> {
        let old = response_patterns(before);
        let new = response_patterns(after);
        let targets = self.state.lock().unwrap().targets.clone();
        for target in targets {
            for pattern in new.difference(&old) {
                self.pipe.target(&self.id, &target,
                "Network.addInterception",
                json!({"url":pattern,"stage":"response","isRegex":true,"caseSensitive":true}),
            )
            .await?;
            }
            for pattern in old.difference(&new) {
                self.pipe.target(&self.id, &target,
                "Network.removeInterception",
                json!({"url":pattern,"stage":"response","isRegex":true,"caseSensitive":true}),
            )
            .await?;
            }
        }
        Ok(())
    }

    pub(super) fn network_event(
        self: &std::sync::Arc<Self>,
        target: &str,
        method: &str,
        params: &Value,
    ) {
        let Some(rid) = params["requestId"].as_str() else {
            return;
        };
        let key = (target.to_string(), rid.to_string());
        let id = {
            let mut state = self.state.lock().unwrap();
            if method == "Network.requestWillBeSent" {
                let id = state.next_request;
                state.next_request += 1;
                if let Some(previous) = state.request_ids.insert(key.clone(), id)
                    && let Some(entry) = state.requests.get_mut(&previous)
                {
                    update_response(entry, &params["redirectResponse"]);
                }
                state.in_flight.insert(key.clone());
                state.request_documents.insert(
                    key.clone(),
                    params["documentURL"].as_str().unwrap_or("").to_string(),
                );
                let req = &params["request"];
                let request_body = request_body_utf8(req).or_else(|| {
                    state
                        .effective_requests
                        .get(&key)
                        .and_then(request_body_utf8)
                });
                state.requests.insert(
                    id,
                    WebKitNetworkEntry {
                        id,
                        url: req["url"].as_str().unwrap_or("").to_string(),
                        method: req["method"].as_str().unwrap_or("GET").to_string(),
                        status: 0,
                        http_version: "unknown".into(),
                        truncated: false,
                        mime_type: None,
                        request_headers: redacted_headers(&req["headers"]),
                        request_body,
                        response_headers: Vec::new(),
                        failed: false,
                        body: None,
                        body_base64: None,
                    },
                );
            }
            if matches!(method, "Network.loadingFinished" | "Network.loadingFailed") {
                state.in_flight.remove(&key);
                state.response_bypassed.remove(&key);
                state.effective_requests.remove(&key);
                state.request_documents.remove(&key);
            }
            let Some(id) = state.request_ids.get(&key).copied() else {
                return;
            };
            let Some(entry) = state.requests.get_mut(&id) else {
                return;
            };
            if method == "Network.responseReceived" {
                update_response(entry, &params["response"]);
            } else if method == "Network.loadingFailed" {
                entry.failed = true;
            } else if method == "Network.loadingFinished"
                && let Some(protocol) = params["metrics"]["protocol"]
                    .as_str()
                    .filter(|p| !p.is_empty())
                && entry.http_version == "unknown"
            {
                entry.http_version = protocol.to_string();
            }
            id
        };
        if method == "Network.loadingFinished" {
            let page = self.clone();
            tokio::spawn(async move {
                let _ = page.capture_response_body(id).await;
            });
        }
    }

    pub(crate) async fn capture_response_body(&self, id: u64) -> Result<(), WebKitError> {
        let key = {
            let state = self.state.lock().unwrap();
            if state
                .requests
                .get(&id)
                .is_some_and(|e| e.body.is_some() || e.body_base64.is_some())
            {
                return Ok(());
            }
            state
                .request_ids
                .iter()
                .find(|(_, entry_id)| **entry_id == id)
                .map(|(key, _)| key.clone())
                .ok_or_else(|| transport(format!("request {id} is unavailable")))?
        };
        let result = self
            .pipe
            .target(
                &self.id,
                &key.0,
                "Network.getResponseBody",
                json!({"requestId":key.1}),
            )
            .await?;
        let mut state = self.state.lock().unwrap();
        if state.request_ids.get(&key) == Some(&id)
            && let Some(entry) = state.requests.get_mut(&id)
        {
            store_response_body(entry, &result)?;
        }
        Ok(())
    }

    pub(super) async fn intercept(&self, target: &str, method: &str, params: &Value, proxy: bool) {
        let rid = &params["requestId"];
        let request_stage = method == "Network.requestIntercepted";
        let (command, mut body) = if request_stage {
            self.request_command(target, rid, &params["request"]).await
        } else {
            self.response_command(target, rid, &params["response"])
                .await
        };
        body["requestId"] = rid.clone();
        let response_override = (command == "Network.interceptWithResponse").then(|| body.clone());
        let result = if proxy {
            self.proxy(command, body).await
        } else {
            self.pipe.target(&self.id, target, command, body).await
        };
        if result.is_ok()
            && let Some(body) = response_override
        {
            self.remember_fulfillment(target, rid, &body, false);
        }
        if let Err(error) = result {
            self.state.lock().unwrap().error = Some(format!("{command}: {error}"));
            if command == "Network.interceptRequestWithError" || !request_stage {
                return;
            }

            // Never replay a request after fetching it upstream or failing a rewrite.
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
        }
    }

    async fn request_command(
        &self,
        target: &str,
        rid: &Value,
        req: &Value,
    ) -> (&'static str, Value) {
        let url = req["url"].as_str().unwrap_or("");
        let method = req["method"].as_str().unwrap_or("GET");
        let (settings, rule) = {
            let mut state = self.state.lock().unwrap();
            if state.settings.policy.check(method, url).is_err() {
                return abort("AccessControl");
            }
            let req_body = request_body(req);
            let rule =
                state
                    .settings
                    .routes
                    .match_request_with_body(method, url, req_body.as_deref());
            (state.settings.clone(), rule)
        };
        if let Some(rule) = &rule {
            delay(rule).await;
            match rule.action {
                InterceptAction::Abort => return abort("Cancellation"),
                InterceptAction::Fulfill => {
                    let mut hdrs = vec![
                        ("Content-Type".into(), rule.content_type.clone()),
                        ("Access-Control-Allow-Origin".into(), "*".into()),
                    ];
                    merge_headers(&mut hdrs, &rule.extra_headers);
                    let body = fulfillment(
                        rule.status_override.unwrap_or(rule.status),
                        &rule.content_type,
                        &hdrs,
                        &rule.body,
                    );
                    self.remember_fulfillment(target, rid, &body, true);
                    return ("Network.interceptRequestWithResponse", body);
                }
                InterceptAction::Continue => {}
            }
        }
        let auth = settings.auth_origin.as_deref().zip(
            settings
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                .map(|(_, v)| v.as_str()),
        );
        let Ok((mut effective, mut overrides)) =
            rewritten_request(req, rule.as_ref(), &settings.policy, auth)
        else {
            return abort("AccessControl");
        };
        effective["headers"] = headers_object(&redacted_headers(&effective["headers"]));
        let mut override_headers = redacted_headers(&overrides["headers"]);
        if let Some((_, authorization)) = settings
            .headers
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("proxy-authorization"))
        {
            override_headers.push(("Proxy-Authorization".into(), authorization.clone()));
        }
        if !override_headers.is_empty() {
            overrides["headers"] = headers_object(&override_headers);
        }
        effective["originalUrl"] = json!(url);
        let key = (target.to_string(), rid.as_str().unwrap_or("").to_string());
        {
            let mut state = self.state.lock().unwrap();
            state
                .effective_requests
                .insert(key.clone(), effective.clone());
            if let Some(id) = state.request_ids.get(&key).copied()
                && let Some(entry) = state.requests.get_mut(&id)
            {
                entry.url = effective["url"].as_str().unwrap_or(url).to_string();
                entry.method = effective["method"].as_str().unwrap_or("GET").to_string();
                entry.request_headers = redacted_headers(&effective["headers"]);
                if let Some(body) = request_body_utf8(&effective) {
                    entry.request_body = Some(body);
                }
            }
        }
        let guarded =
            !settings.policy.allow_origins.is_empty() || !settings.policy.block_origins.is_empty();
        if guarded
            || (requires_upstream(&settings.routes)
                && reqwest::Url::parse(effective["url"].as_str().unwrap_or(""))
                    .is_ok_and(|u| matches!(u.scheme(), "http" | "https")))
        {
            let result = self
                .fetch_upstream(
                    &settings.upstream,
                    &settings.policy,
                    target,
                    rid.as_str().unwrap_or(""),
                    &effective,
                    url,
                )
                .await;
            return match result {
                Ok(body) => {
                    self.remember_fulfillment(target, rid, &body, true);
                    ("Network.interceptRequestWithResponse", body)
                }
                Err(_) => abort("General"),
            };
        }
        if overrides.as_object().is_some_and(|o| !o.is_empty()) {
            ("Network.interceptWithRequest", overrides)
        } else {
            continue_stage("request")
        }
    }

    fn remember_fulfillment(&self, target: &str, rid: &Value, body: &Value, bypass_response: bool) {
        let mut state = self.state.lock().unwrap();
        let key = (target.to_string(), rid.as_str().unwrap_or("").to_string());
        if bypass_response {
            state.response_bypassed.insert(key.clone());
        }
        if let Some(id) = state.request_ids.get(&key).copied()
            && let Some(entry) = state.requests.get_mut(&id)
        {
            entry.status = body["status"].as_u64().unwrap_or(0) as u16;
            entry.mime_type = body["mimeType"].as_str().map(str::to_string);
            entry.response_headers = redacted_headers(&body["headers"]);
            let _ =
                store_response_body(entry, &json!({"body":body["content"],"base64Encoded":true}));
        }
    }

    async fn response_command(
        &self,
        target: &str,
        rid: &Value,
        resp: &Value,
    ) -> (&'static str, Value) {
        let rule = {
            let mut state = self.state.lock().unwrap();
            let key = (target.to_string(), rid.as_str().unwrap_or("").to_string());
            if state.response_bypassed.remove(&key) {
                return continue_stage("response");
            }
            let original = state
                .request_ids
                .get(&key)
                .and_then(|id| state.requests.get(id));
            let req = state.effective_requests.get(&key).cloned().unwrap_or_else(|| {
                let encoded = original
                    .and_then(|e| e.request_body.as_deref())
                    .map(|body| base64::engine::general_purpose::STANDARD.encode(body));
                json!({
                    "method": original.map(|e| e.method.as_str()).unwrap_or("GET"),
                    "postData": encoded,
                })
            });
            let original_url = req["originalUrl"]
                .as_str()
                .or_else(|| original.map(|e| e.url.as_str()))
                .unwrap_or("")
                .to_string();
            select_response(
                &mut state.settings.routes,
                &req,
                resp["url"].as_str().unwrap_or(""),
                &original_url,
            )
        };
        let Some(rule) = rule else {
            return continue_stage("response");
        };
        delay(&rule).await;
        if rule.action == InterceptAction::Abort {
            return abort("Cancellation");
        }
        if !needs_upstream(&rule)
            && (rule.action == InterceptAction::Continue
                || (rule.replace_body.is_none() && rule.body.is_empty()))
        {
            return continue_stage("response");
        }
        let bytes = if needs_upstream(&rule) {
            let result = self
                .pipe
                .target(
                    &self.id,
                    target,
                    "Network.getResponseBody",
                    json!({"requestId":rid}),
                )
                .await;
            match result.ok().and_then(|v| response_bytes(&v).ok()) {
                Some(bytes) => bytes,
                None => return continue_stage("response"),
            }
        } else {
            Vec::new()
        };
        let modified = mutate_response(
            &rule,
            resp["status"].as_u64().unwrap_or(200) as u16,
            headers(&resp["headers"]),
            bytes,
        );
        (
            "Network.interceptWithResponse",
            fulfillment(
                modified.status,
                resp["mimeType"]
                    .as_str()
                    .unwrap_or("application/octet-stream"),
                &modified.headers,
                &modified.body,
            ),
        )
    }

    pub(super) fn match_upstream_response(
        &self,
        req: &Value,
        url: &str,
        original_url: &str,
    ) -> Option<MockRule> {
        select_response(
            &mut self.state.lock().unwrap().settings.routes,
            req,
            url,
            original_url,
        )
    }
}

fn update_response(entry: &mut WebKitNetworkEntry, response: &Value) {
    if response.is_object() {
        entry.status = response["status"].as_u64().unwrap_or(0) as u16;
        if let Some(protocol) = response["protocol"].as_str().filter(|v| !v.is_empty()) {
            entry.http_version = protocol.to_string();
        }
        entry.mime_type = response["mimeType"].as_str().map(str::to_string);
        entry.response_headers = redacted_headers(&response["headers"]);
    }
}

fn response_bytes(body: &Value) -> Result<Vec<u8>, WebKitError> {
    let content = body["body"]
        .as_str()
        .ok_or_else(|| transport("missing response body"))?;
    if body["base64Encoded"] == true {
        base64::engine::general_purpose::STANDARD
            .decode(content)
            .map_err(|e| transport(e.to_string()))
    } else {
        Ok(content.as_bytes().to_vec())
    }
}

fn store_response_body(
    entry: &mut WebKitNetworkEntry,
    response: &Value,
) -> Result<(), WebKitError> {
    entry.truncated = response["truncated"] == true || response["bodyTruncated"] == true;
    let bytes = response_bytes(response)?;
    match String::from_utf8(bytes) {
        Ok(text) => {
            entry.body = Some(text);
            entry.body_base64 = None;
        }
        Err(error) => {
            entry.body = None;
            entry.body_base64 =
                Some(base64::engine::general_purpose::STANDARD.encode(error.into_bytes()));
        }
    }
    Ok(())
}

fn abort(reason: &str) -> (&'static str, Value) {
    (
        "Network.interceptRequestWithError",
        json!({"errorType":reason}),
    )
}

fn redacted_headers(value: &Value) -> Vec<(String, String)> {
    let mut headers = headers(value);
    redact_proxy_authorization(&mut headers);
    headers
}
fn continue_stage(stage: &str) -> (&'static str, Value) {
    ("Network.interceptContinue", json!({"stage":stage}))
}
async fn delay(rule: &MockRule) {
    if rule.delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(rule.delay_ms)).await;
    }
}

#[cfg(test)]
mod tests;
