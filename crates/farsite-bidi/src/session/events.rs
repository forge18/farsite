//! W3C BiDi background event watcher for dialogs, popups, and network interception.

use super::{BidiNetworkEntry, SharedBidiState};
use crate::transport::{BidiConnection, BidiEvent};
use base64::Engine as _;
use farsite_net::{MockRule, RouteInterceptor};
use farsite_proto::{DialogAction, InterceptAction, InterceptStage};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

pub(super) fn spawn_bidi_watcher(
    bidi: BidiConnection,
    shared: Arc<SharedBidiState>,
    mut rx: broadcast::Receiver<BidiEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    shared.events_lost.fetch_add(n, Ordering::Relaxed);
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if ev.method == "browsingContext.contextCreated" {
                let parent = ev.params["parent"].as_str().unwrap_or("");
                let opener = ev.params["originalOpener"].as_str().unwrap_or("");
                let new_ctx = ev.params["context"].as_str().unwrap_or("");
                let mut children = shared.child_contexts.lock().await;
                if !new_ctx.is_empty() && (parent == shared.context_id || children.contains(parent))
                {
                    children.insert(new_ctx.to_string());
                }
                drop(children);
                if opener == shared.context_id
                    && !new_ctx.is_empty()
                    && new_ctx != shared.context_id
                {
                    let mut popups = shared.pending_popups.lock().await;
                    if !popups.iter().any(|p| p == new_ctx) {
                        popups.push(new_ctx.to_string());
                    }
                }
                continue;
            }
            let ctx = ev.params["context"]
                .as_str()
                .or_else(|| ev.params["source"]["context"].as_str())
                .unwrap_or("");
            if ev.method == "script.realmCreated" {
                track_realm(&bidi, &shared, ev.params).await;
                continue;
            }
            if ev.method == "script.realmDestroyed" {
                if let Some(realm) = ev.params["realm"].as_str() {
                    shared.realms.lock().await.remove(realm);
                }
                continue;
            }
            if ev.method == "log.entryAdded" {
                record_log(&shared, &ev.params).await;
                continue;
            }
            if ev.method == "script.message" {
                if ev.params["channel"] == super::storage::storage_channel(&shared.context_id)
                    && let Some(context) = ev.params["source"]["context"].as_str()
                    && owns_context(&shared, context).await
                {
                    super::storage::record_storage(
                        &shared,
                        &ev.params["source"],
                        &ev.params["data"],
                    )
                    .await;
                }
                continue;
            }
            if ev.method == "browsingContext.contextDestroyed" {
                let mut children = shared.child_contexts.lock().await;
                let mut destroyed = vec![&ev.params];
                while let Some(context) = destroyed.pop() {
                    if let Some(id) = context["context"].as_str() {
                        children.remove(id);
                    }
                    if let Some(descendants) = context["children"].as_array() {
                        destroyed.extend(descendants);
                    }
                }
                continue;
            }
            let blocked = ev.params["isBlocked"].as_bool().unwrap_or(false);
            // The intercept ID also identifies requests from frames whose creation event was missed.
            if blocked && let Some(intercepts) = ev.params["intercepts"].as_array() {
                let slot = match ev.method.as_str() {
                    "network.responseStarted" => &shared.response_intercept_id,
                    "network.authRequired" => &shared.auth_intercept_id,
                    _ => &shared.intercept_id,
                };
                let intercept_id = slot.lock().await;
                if !intercept_id
                    .as_ref()
                    .is_some_and(|id| intercepts.iter().any(|i| i == id))
                {
                    continue;
                }
                if !ctx.is_empty() && ctx != shared.context_id {
                    shared.child_contexts.lock().await.insert(ctx.to_string());
                }
            } else if ctx != shared.context_id && !shared.child_contexts.lock().await.contains(ctx)
            {
                // Requests can complete after their child browsing context is destroyed.
                let request = ev.params["request"]["request"].as_str().unwrap_or("");
                let completion = matches!(
                    ev.method.as_str(),
                    "network.responseCompleted" | "network.fetchError"
                );
                let known_download = ev.method == "browsingContext.downloadEnd"
                    && shared.downloads.lock().await.contains(&ev.params);
                let owned_realm = if let Some(realm) = event_realm(&ev.params) {
                    shared.realms.lock().await.contains_key(realm)
                } else {
                    false
                };
                if !known_download
                    && !owned_realm
                    && (!completion
                        || !shared
                            .network_history
                            .lock()
                            .await
                            .iter()
                            .any(|entry| entry.request_id == request))
                {
                    continue;
                }
            }

            match ev.method.as_str() {
                "input.fileDialogOpened" => {
                    let armed = shared.file_chooser_paths.lock().await;
                    if let (Some(files), Some(id)) =
                        (armed.as_ref(), ev.params["element"]["sharedId"].as_str())
                    {
                        let _ = bidi
                            .send(
                                "input.setFiles",
                                json!({"context":ctx, "element":{"sharedId":id}, "files":files}),
                            )
                            .await;
                    }
                }
                "network.authRequired" if blocked => {
                    handle_auth(&bidi, &shared, &ev.params).await;
                }
                "network.beforeRequestSent" => {
                    before_request(&bidi, &shared, &ev.params).await;
                }
                "network.responseStarted" if blocked => {
                    response_started(&bidi, &shared, &ev.params).await;
                }
                "network.responseCompleted" => {
                    response_completed(&bidi, &shared, &ev.params).await;
                    let req_id = ev.params["request"]["request"].as_str().unwrap_or("");
                    if !req_id.is_empty() {
                        let mut active = shared.active_requests.lock().await;
                        active.remove(req_id);
                        shared.auth_attempts.lock().await.remove(req_id);
                        shared.in_flight.store(active.len(), Ordering::SeqCst);
                    } else {
                        farsite_runtime::sat_dec_atomic(&shared.in_flight);
                    }
                }
                "network.fetchError" => {
                    let req_id = ev.params["request"]["request"].as_str().unwrap_or("");
                    if !req_id.is_empty() {
                        let mut active = shared.active_requests.lock().await;
                        active.remove(req_id);
                        shared.auth_attempts.lock().await.remove(req_id);
                        shared.in_flight.store(active.len(), Ordering::SeqCst);
                    }
                    let mut hist = shared.network_history.lock().await;
                    if let Some(entry) = hist.iter_mut().rev().find(|e| e.request_id == req_id) {
                        if req_id.is_empty() {
                            farsite_runtime::sat_dec_atomic(&shared.in_flight);
                        }
                        entry.failed = true;
                        entry.status = 0;
                        if entry.error_text.is_none() {
                            entry.error_text = ev.params["errorText"].as_str().map(str::to_owned);
                        }
                    } else {
                        let mut entry = request_entry(&shared, &ev.params);
                        entry.failed = true;
                        entry.error_text = ev.params["errorText"].as_str().map(str::to_owned);
                        push_entry(&shared, &mut hist, entry);
                    }
                }
                "browsingContext.downloadWillBegin" | "browsingContext.downloadEnd" => {
                    shared.downloads.lock().await.event(&ev.method, &ev.params);
                }
                "browsingContext.userPromptOpened" => {
                    let msg = ev.params["message"].as_str().unwrap_or("").to_string();
                    *shared.last_dialog.lock().await = Some(msg);
                    let (action, prompt) = shared.dialog_policy.lock().await.clone();
                    let mut params = json!({
                        "context": ctx,
                        "accept": action == DialogAction::Accept
                    });
                    if let Some(p) = prompt {
                        params["userText"] = Value::String(p);
                    }
                    let bidi_c = bidi.clone();
                    tokio::spawn(async move {
                        let _ = bidi_c
                            .send("browsingContext.handleUserPrompt", params)
                            .await;
                    });
                }
                _ => {}
            }
        }
    })
}

fn event_realm(params: &Value) -> Option<&str> {
    params["realm"]
        .as_str()
        .or_else(|| params["source"]["realm"].as_str())
        .or_else(|| params["initiator"]["realm"].as_str())
        .or_else(|| params["request"]["realm"].as_str())
}

pub(super) async fn record_network_error(shared: &SharedBidiState, error: String) {
    let mut errors = shared.network_errors.lock().await;
    if errors.len() >= 100 {
        errors.remove(0);
    }
    errors.push(json!(error));
}

async fn handle_auth(bidi: &BidiConnection, shared: &SharedBidiState, params: &Value) {
    let id = params["request"]["request"].as_str().unwrap_or("");
    let origin = crate::transport::http_origin(params["request"]["url"].as_str().unwrap_or(""));
    let credentials = if params["response"]["status"] == 407 {
        // A 407 challenges the session's configured proxy, never the destination origin.
        bidi.proxy_credentials
            .as_deref()
            .filter(|credentials| {
                params["response"]["authChallenges"]
                    .as_array()
                    .is_none_or(|challenges| {
                        challenges.iter().all(|challenge| {
                            challenge["origin"].as_str().is_none_or(|origin| {
                                crate::transport::http_origin(origin) == credentials.origin
                            })
                        })
                    })
            })
            .map(|credentials| (credentials.username.clone(), credentials.password.clone()))
    } else if !origin.is_empty() && origin != "null" && origin == *shared.auth_origin.lock().await {
        shared
            .extra_headers
            .lock()
            .await
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
            .and_then(|(_, header)| basic_credentials(header))
    } else {
        None
    };
    let mut command = json!({"request":id,"action":"default"});
    if let Some((username, password)) = credentials {
        let mut attempts = shared.auth_attempts.lock().await;
        if attempts.len() < 10000 && attempts.insert(id.to_owned()) {
            command["action"] = json!("provideCredentials");
            command["credentials"] =
                json!({"type":"password","username":username,"password":password});
        } else {
            command["action"] = json!("cancel");
        }
    }
    resolve(bidi, shared, "network.continueWithAuth", command).await;
}

fn basic_credentials(header: &str) -> Option<(String, String)> {
    let (scheme, data) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = String::from_utf8(
        base64::engine::general_purpose::STANDARD
            .decode(data)
            .ok()?,
    )
    .ok()?;
    let (username, password) = decoded.split_once(':')?;
    Some((username.to_owned(), password.to_owned()))
}

fn extract_bidi_headers(val: &Value) -> Vec<(String, String)> {
    val.as_array()
        .map(|arr| {
            arr.iter()
                .filter_map(|h| {
                    let name = h["name"].as_str()?.to_string();
                    let v = h["value"]["value"].as_str().unwrap_or("").to_string();
                    Some((name, v))
                })
                .collect()
        })
        .unwrap_or_default()
}

const MAX_BODY: usize = 262144;

pub(super) fn text_mime(mime: &str) -> bool {
    let mime = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    mime.is_empty()
        || mime.starts_with("text/")
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || matches!(
            mime.as_str(),
            "application/json"
                | "application/javascript"
                | "application/xml"
                | "application/x-www-form-urlencoded"
                | "image/svg+xml"
        )
}

fn bytes_value(body: &[u8], mime: &str) -> Value {
    if text_mime(mime)
        && let Ok(text) = std::str::from_utf8(body)
    {
        return json!({"type": "string", "value": text});
    }
    json!({"type": "base64", "value": base64::engine::general_purpose::STANDARD.encode(body)})
}

fn decode_bytes(value: &Value) -> Option<Vec<u8>> {
    let raw = value.as_str().or_else(|| value["value"].as_str())?;
    let bytes = if value["type"] == "base64" {
        base64::engine::general_purpose::STANDARD.decode(raw).ok()?
    } else {
        raw.as_bytes().to_vec()
    };
    (bytes.len() <= MAX_BODY).then_some(bytes)
}

async fn collected_body(
    bidi: &BidiConnection,
    collector: Option<&str>,
    id: &str,
    kind: &str,
    disown: bool,
) -> Option<Vec<u8>> {
    let collector = collector?;
    let result = bidi
        .send_with_timeout(
            "network.getData",
            json!({
                "request": id, "dataType": kind, "collector": collector, "disown": disown
            }),
            Duration::from_secs(2),
        )
        .await
        .ok()?;
    decode_bytes(&result["bytes"])
}

fn record_body(entry: &mut BidiNetworkEntry, body: &[u8], mime: &str) {
    if body.len() > MAX_BODY {
        return;
    }
    let bytes = bytes_value(body, mime);
    let value = bytes["value"].as_str().map(str::to_owned);
    if bytes["type"] == "base64" {
        entry.body_base64 = value;
        entry.body = None;
    } else {
        entry.body = value;
        entry.body_base64 = None;
    }
}

fn request_entry(shared: &SharedBidiState, params: &Value) -> BidiNetworkEntry {
    let request = &params["request"];
    BidiNetworkEntry {
        id: shared.next_net_id.fetch_add(1, Ordering::SeqCst),
        request_id: request["request"].as_str().unwrap_or("").to_owned(),
        method: request["method"].as_str().unwrap_or("GET").to_owned(),
        url: request["url"].as_str().unwrap_or("").to_owned(),
        status: 0,
        http_version: String::new(),
        mime_type: None,
        request_headers: extract_bidi_headers(&request["headers"]),
        request_body: None,
        request_body_error: None,
        request_bytes: None,
        response_headers: Vec::new(),
        failed: false,
        error_text: None,
        body: None,
        body_base64: None,
        context: params["context"]
            .as_str()
            .or_else(|| params["source"]["context"].as_str())
            .unwrap_or(&shared.context_id)
            .to_owned(),
        realm: event_realm(params).map(str::to_owned),
    }
}

fn push_entry(
    shared: &SharedBidiState,
    history: &mut Vec<BidiNetworkEntry>,
    entry: BidiNetworkEntry,
) {
    if history.len() >= 500 {
        let overflow = history.len() + 1 - 500;
        history.drain(..overflow);
        shared
            .history_evicted
            .fetch_add(overflow as u64, Ordering::Relaxed);
    }
    history.push(entry);
}

fn header_values(headers: &[(String, String)]) -> Value {
    json!(
        headers
            .iter()
            .map(|(k, v)| json!({"name": k, "value": {"type": "string", "value": v}}))
            .collect::<Vec<_>>()
    )
}

fn merge_headers(headers: &mut Vec<(String, String)>, additions: &[(String, String)]) {
    for (name, value) in additions {
        headers.retain(|(key, _)| !key.eq_ignore_ascii_case(name));
        headers.push((name.clone(), value.clone()));
    }
}

fn mime_from_headers(headers: &[(String, String)]) -> &str {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.as_str())
        .unwrap_or("")
}

// Always resolve a blocked request, even if a mutation command is rejected.
async fn record_intercept_error(shared: &SharedBidiState, request: &str, error: String) {
    if let Some(entry) = shared
        .network_history
        .lock()
        .await
        .iter_mut()
        .rev()
        .find(|e| e.request_id == request)
    {
        entry.error_text = Some(error);
        entry.failed = true;
        entry.status = 0;
    }
}

async fn resolve(
    bidi: &BidiConnection,
    shared: &SharedBidiState,
    method: &str,
    params: Value,
) -> bool {
    let request = params["request"].as_str().unwrap_or("");
    match bidi.send(method, params.clone()).await {
        Ok(_) => true,
        Err(error) => {
            record_intercept_error(shared, request, format!("{method}: {error}")).await;
            if method == "network.continueWithAuth" {
                if let Err(error) = bidi
                    .send(
                        "network.continueWithAuth",
                        json!({"request": request,"action":"cancel"}),
                    )
                    .await
                {
                    record_network_error(shared, format!("cancel authentication: {error}")).await;
                }
            } else if method != "network.failRequest" {
                let _ = bidi
                    .send("network.failRequest", json!({"request": request}))
                    .await;
            }
            false
        }
    }
}

async fn before_request(bidi: &BidiConnection, shared: &Arc<SharedBidiState>, params: &Value) {
    let mut entry = request_entry(shared, params);
    if !entry.request_id.is_empty() {
        let mut active = shared.active_requests.lock().await;
        active.insert(entry.request_id.clone());
        shared.in_flight.store(active.len(), Ordering::SeqCst);
    } else {
        shared.in_flight.fetch_add(1, Ordering::SeqCst);
    }
    if entry.realm.is_none() {
        entry.realm = shared
            .realms
            .lock()
            .await
            .values()
            .find(|realm| {
                realm["type"] == "window"
                    && realm["context"] == entry.context
                    && realm["sandbox"].is_null()
            })
            .and_then(|realm| realm["realm"].as_str().map(str::to_owned));
    }
    let req_id = entry.request_id.clone();
    let collector = shared.request_collector.lock().await.clone();
    let mut body = match decode_bytes(&params["request"]["body"]) {
        Some(body) => Some(body),
        None if params["request"]["bodySize"].as_u64().unwrap_or(0) > 0 => {
            collected_body(bidi, collector.as_deref(), &req_id, "request", true).await
        }
        _ => None,
    };
    let body_size = params["request"]["bodySize"].as_u64().unwrap_or(0);
    let inline_body = params["request"].get("body").is_some_and(|value| !value.is_null());
    if (body_size > 0 && body.as_ref().is_none_or(|b| (b.len() as u64) < body_size))
        || (inline_body && body.is_none())
    {
        let error = format!(
            "request {} body unavailable or truncated ({body_size} bytes)",
            entry.id
        );
        record_network_error(shared, error.clone()).await;
        entry.request_body_error = Some(error);
        // A partial body cannot be matched reliably against body-filtered mocks.
        body = None;
    }
    entry.request_body = body
        .as_ref()
        .and_then(|b| String::from_utf8(b.clone()).ok());
    if entry.request_body.is_none() {
        entry.request_bytes = body.clone();
    }
    push_entry(
        shared,
        &mut *shared.network_history.lock().await,
        entry.clone(),
    );
    if params["isBlocked"] != true {
        return;
    }

    let policy = shared.http_policy.lock().await.clone();
    let blocked = policy.check(&entry.method, &entry.url).is_err();
    let rule = if blocked {
        None
    } else {
        shared.interceptor.lock().await.match_request_with_body(
            &entry.method,
            &entry.url,
            body.as_deref(),
        )
    };
    let offline = shared.offline.load(Ordering::SeqCst);
    let delay = shared
        .throttle_latency_ms
        .load(Ordering::SeqCst)
        .max(rule.as_ref().map_or(0, |r| r.delay_ms));
    let extra = shared.extra_headers.lock().await.clone();
    let auth_origin = shared.auth_origin.lock().await.clone();
    let bidi = bidi.clone();
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
        if delay > 0 {
            tokio::time::sleep(Duration::from_millis(delay)).await;
        }
        let action = rule
            .as_ref()
            .map_or(InterceptAction::Continue, |r| r.action);
        if blocked
            || action == InterceptAction::Abort
            || (offline && action != InterceptAction::Fulfill)
        {
            resolve(
                &bidi,
                &shared,
                "network.failRequest",
                json!({"request": req_id}),
            )
            .await;
            return;
        }
        if let Some(rule) = rule
            .as_ref()
            .filter(|r| r.action == InterceptAction::Fulfill)
        {
            let body = &rule.body;
            let mut headers = vec![("Content-Type".to_owned(), rule.content_type.clone())];
            merge_headers(&mut headers, &rule.extra_headers);
            let mime = mime_from_headers(&headers);
            let params = json!({
                "request": req_id, "statusCode": rule.status_override.unwrap_or(rule.status),
                "headers": header_values(&headers), "body": bytes_value(body, mime)
            });
            if resolve(&bidi, &shared, "network.provideResponse", params).await
                && let Some(current) = shared
                    .network_history
                    .lock()
                    .await
                    .iter_mut()
                    .find(|e| e.id == entry.id)
            {
                record_body(current, body, mime);
            }
            return;
        }
        let mut command = json!({"request": req_id});
        let mut headers = entry.request_headers.clone();
        let mut additions = extra;
        if let Some(rule) = &rule {
            if let Some(rewrite) = &rule.rewrite_url {
                let Ok(url) = url::Url::parse(&entry.url).and_then(|base| base.join(rewrite))
                else {
                    resolve(&bidi, &shared, "network.failRequest", command).await;
                    return;
                };
                if farsite_runtime::url_origin(url.as_str())
                    != farsite_runtime::url_origin(&entry.url)
                {
                    headers.retain(|(k, _)| {
                        matches!(
                            k.to_ascii_lowercase().as_str(),
                            "accept"
                                | "accept-language"
                                | "accept-encoding"
                                | "user-agent"
                                | "content-type"
                                | "content-length"
                                | "content-encoding"
                        )
                    });
                }
                command["url"] = json!(url.as_str());
            }
            if let Some(method) = &rule.rewrite_method {
                command["method"] = json!(method);
            }
            if let Some(data) = &rule.rewrite_post_data {
                command["body"] = bytes_value(data.as_bytes(), "");
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
            }
        }
        let final_url = command["url"].as_str().unwrap_or(&entry.url);
        let final_method = command["method"].as_str().unwrap_or(&entry.method);
        if policy.check(final_method, final_url).is_err() {
            resolve(
                &bidi,
                &shared,
                "network.failRequest",
                json!({"request": req_id}),
            )
            .await;
            return;
        }
        additions.retain(|(k, _)| {
            !k.eq_ignore_ascii_case("proxy-authorization")
                && (!k.eq_ignore_ascii_case("authorization")
                    || (!auth_origin.is_empty()
                        && crate::transport::http_origin(final_url)
                            .eq_ignore_ascii_case(&auth_origin)))
        });
        merge_headers(&mut headers, &additions);
        if let Some(rule) = &rule {
            merge_headers(&mut headers, &rule.extra_headers);
            if let Some(data) = &rule.rewrite_post_data {
                headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
                if let Some(current) = shared
                    .network_history
                    .lock()
                    .await
                    .iter_mut()
                    .find(|e| e.id == entry.id)
                {
                    current.request_body = Some(data.clone());
                    current.request_bytes = None;
                }
            }
        }
        if headers != entry.request_headers {
            command["headers"] = header_values(&headers);
        }
        resolve(&bidi, &shared, "network.continueRequest", command).await;
    });
}

async fn response_started(bidi: &BidiConnection, shared: &Arc<SharedBidiState>, params: &Value) {
    let req = &params["request"];
    let req_id = req["request"].as_str().unwrap_or("").to_owned();
    let method = req["method"].as_str().unwrap_or("GET");
    let url = req["url"].as_str().unwrap_or("");
    let original = shared
        .network_history
        .lock()
        .await
        .iter()
        .rev()
        .find(|e| e.request_id == req_id)
        .cloned();
    let body = decode_bytes(&req["body"]).or_else(|| {
        let entry = original.as_ref()?;
        entry
            .request_bytes
            .clone()
            .or_else(|| entry.request_body.as_ref().map(|b| b.as_bytes().to_vec()))
    });
    let (rule, strict) = {
        let mut routes = shared.interceptor.lock().await;
        let rule = routes.match_response_with_body(
            method,
            url,
            original.as_ref().map(|e| e.url.as_str()),
            body.as_deref(),
        );
        let strict = routes
            .rules()
            .iter()
            .any(|r| r.stage == InterceptStage::Response && r.strict_unmatched_abort);
        (rule, strict)
    };
    let response = params["response"].clone();
    let collector = shared.response_collector.lock().await.clone();
    let bidi = bidi.clone();
    let shared = Arc::clone(shared);
    tokio::spawn(async move {
        let command = json!({"request": req_id});
        match rule {
            Some(rule) => {
                if rule.delay_ms > 0 {
                    tokio::time::sleep(Duration::from_millis(rule.delay_ms)).await;
                }
                if rule.action == InterceptAction::Abort {
                    resolve(&bidi, &shared, "network.failRequest", command).await;
                } else {
                    mutate_response(
                        &bidi,
                        &shared,
                        &req_id,
                        &response,
                        &rule,
                        collector.as_deref(),
                    )
                    .await;
                }
            }
            None if strict => {
                resolve(&bidi, &shared, "network.failRequest", command).await;
            }
            None => {
                resolve(&bidi, &shared, "network.continueResponse", command).await;
            }
        }
    });
}

async fn mutate_response(
    bidi: &BidiConnection,
    shared: &SharedBidiState,
    id: &str,
    response: &Value,
    rule: &MockRule,
    collector: Option<&str>,
) {
    let status = response["status"].as_u64().unwrap_or(200) as u16;
    let headers = extract_bidi_headers(&response["headers"]);
    let body = if rule.patch_json.is_some() && rule.replace_body.is_none() {
        match decode_bytes(&response["body"]) {
            Some(body) => body,
            None => match collected_body(bidi, collector, id, "response", false).await {
                Some(body) => body,
                None => {
                    record_intercept_error(
                        shared,
                        id,
                        "Response body unavailable during responseStarted".into(),
                    )
                    .await;
                    resolve(bidi, shared, "network.failRequest", json!({"request": id})).await;
                    return;
                }
            },
        }
    } else {
        Vec::new()
    };
    let mut mutation = RouteInterceptor::apply_response_mutation(rule, status, headers, body);
    let mut params = json!({"request": id});
    if rule.status_override.is_some() {
        params["statusCode"] = json!(mutation.status);
    }
    if mutation.body_modified {
        mutation.headers.retain(|(k, _)| {
            !matches!(
                k.to_ascii_lowercase().as_str(),
                "content-length" | "content-encoding" | "transfer-encoding"
            )
        });
        params["statusCode"] = json!(mutation.status);
        let mime = mime_from_headers(&mutation.headers);
        params["headers"] = header_values(&mutation.headers);
        params["body"] = bytes_value(&mutation.body, mime);
        if resolve(bidi, shared, "network.provideResponse", params).await
            && let Some(entry) = shared
                .network_history
                .lock()
                .await
                .iter_mut()
                .rev()
                .find(|e| e.request_id == id)
        {
            record_body(entry, &mutation.body, mime);
        }
    } else {
        if !rule.extra_headers.is_empty() {
            // continueResponse preserves the upstream body and its length.
            let mut headers = extract_bidi_headers(&response["headers"]);
            merge_headers(&mut headers, &rule.extra_headers);
            params["headers"] = header_values(&headers);
        }
        resolve(bidi, shared, "network.continueResponse", params).await;
    }
}

async fn response_completed(bidi: &BidiConnection, shared: &SharedBidiState, params: &Value) {
    let req_id = params["request"]["request"].as_str().unwrap_or("");
    let response = &params["response"];
    let mime = response["mimeType"].as_str().unwrap_or("");
    let collector = shared.response_collector.lock().await.clone();
    let body = match decode_bytes(&response["body"]) {
        Some(body) => Some(body),
        None => collected_body(bidi, collector.as_deref(), req_id, "response", true).await,
    };
    let mut hist = shared.network_history.lock().await;
    if let Some(entry) = hist.iter_mut().rev().find(|e| e.request_id == req_id) {
        entry.status = response["status"].as_u64().unwrap_or(0) as u16;
        entry.http_version = response["protocol"].as_str().unwrap_or("").to_owned();
        entry.response_headers = extract_bidi_headers(&response["headers"]);
        let mime = if mime.is_empty() {
            mime_from_headers(&entry.response_headers)
        } else {
            mime
        };
        entry.mime_type = (!mime.is_empty()).then(|| mime.to_owned());
        entry.failed = entry.status >= 400 || entry.error_text.is_some();
        if let Some(body) = body {
            let mime = mime.to_owned();
            record_body(entry, &body, &mime);
        }
    }
}

async fn owns_context(shared: &SharedBidiState, ctx: &str) -> bool {
    ctx == shared.context_id || shared.child_contexts.lock().await.contains(ctx)
}

async fn track_realm(bidi: &BidiConnection, shared: &SharedBidiState, mut params: Value) {
    let Some(id) = params["realm"].as_str().map(str::to_owned) else {
        return;
    };
    let context = params["context"].as_str().unwrap_or("");
    let owners = params["owners"].as_array();
    let owned = if !context.is_empty() {
        owns_context(shared, context).await
    } else if let Some(owners) = owners {
        let realms = shared.realms.lock().await;
        owners
            .iter()
            .filter_map(Value::as_str)
            .any(|id| realms.contains_key(id))
    } else {
        let _ = discover_shared_workers(bidi, shared).await;
        return;
    };
    if owned {
        params["id"] = json!(id);
        params["worker_id"] = json!(id);
        shared.realms.lock().await.insert(id, params);
    }
}

/// Firefox 162 does not report browsing context IDs for shared workers. A global
/// enumeration can identify them if exactly one tab owns windows of that origin.
pub(super) async fn discover_shared_workers(
    bidi: &BidiConnection,
    shared: &SharedBidiState,
) -> Result<(), crate::transport::BidiError> {
    let result = bidi
        .send_with_timeout("script.getRealms", json!({}), Duration::from_secs(2))
        .await?;
    let Some(realms) = result["realms"].as_array() else {
        return Ok(());
    };
    let children = shared.child_contexts.lock().await;
    let mut tracked = shared.realms.lock().await;
    tracked.retain(|id, realm| {
        realm["type"] != "shared-worker" || realms.iter().any(|live| live["realm"] == id.as_str())
    });
    for worker in realms.iter().filter(|r| r["type"] == "shared-worker") {
        let (Some(id), Some(url)) = (worker["realm"].as_str(), worker["origin"].as_str()) else {
            continue;
        };
        let Ok(url) = url::Url::parse(url) else {
            continue;
        };
        let origin = url.origin().ascii_serialization();
        if origin == "null" {
            continue;
        }
        let contexts: Vec<&str> = realms
            .iter()
            .filter(|r| r["type"] == "window" && r["origin"] == origin)
            .filter_map(|r| r["context"].as_str())
            .collect();
        if !contexts.is_empty()
            && contexts
                .iter()
                .all(|ctx| *ctx == shared.context_id || children.contains(*ctx))
        {
            let mut info = worker.clone();
            info["id"] = json!(id);
            info["worker_id"] = json!(id);
            tracked.insert(id.to_owned(), info);
        }
    }
    Ok(())
}

async fn record_log(shared: &SharedBidiState, params: &Value) {
    let source = &params["source"];
    let context = source["context"]
        .as_str()
        .or_else(|| params["context"].as_str())
        .unwrap_or("");
    let realm = source["realm"].as_str().unwrap_or("");
    if !context.is_empty() {
        if !owns_context(shared, context).await {
            return;
        }
    } else if !realm.is_empty() && !shared.realms.lock().await.contains_key(realm) {
        return;
    }
    let message = params["text"].as_str().unwrap_or("").to_owned();
    if params["type"] == "javascript" && params["level"] == "error" {
        let mut errors = shared.js_errors.lock().await;
        if errors.len() >= 100 {
            errors.remove(0);
        }
        errors.push(message.clone());
    }
    let mut console = shared.console.lock().await;
    if console.len() >= 200 {
        console.remove(0);
    }
    let level = params["method"]
        .as_str()
        .filter(|_| params["type"] == "console")
        .or_else(|| params["level"].as_str())
        .unwrap_or("log");
    let level = if level == "warning" { "warn" } else { level };
    console.push(json!({"level": level, "message": message, "source": source, "timestamp": params["timestamp"]}));
}
