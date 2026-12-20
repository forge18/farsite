//! W3C BiDi background event watcher for dialogs, popups, and network interception.

use super::{BidiNetworkEntry, SharedBidiState};
use crate::transport::{BidiConnection, BidiEvent};
use farsite_proto::{DialogAction, InterceptAction};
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
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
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
            let ctx = ev.params["context"].as_str().unwrap_or("");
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
                let intercept_id = shared.intercept_id.lock().await;
                if !intercept_id
                    .as_ref()
                    .is_some_and(|id| intercepts.iter().any(|i| i == id))
                {
                    continue;
                }
                if !ctx.is_empty() && ctx != shared.context_id {
                    shared.child_contexts.lock().await.insert(ctx.to_string());
                }
            } else if !ctx.is_empty()
                && ctx != shared.context_id
                && !shared.child_contexts.lock().await.contains(ctx)
            {
                // Requests can complete after their child browsing context is destroyed.
                let request = ev.params["request"]["request"].as_str().unwrap_or("");
                let completion = matches!(
                    ev.method.as_str(),
                    "network.responseCompleted" | "network.fetchError"
                );
                if !completion
                    || !shared.network_history.lock().await.iter().any(|entry| entry.request_id == request)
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
                "network.beforeRequestSent" => {
                    shared.in_flight.fetch_add(1, Ordering::SeqCst);
                    let req_id = ev.params["request"]["request"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let method = ev.params["request"]["method"]
                        .as_str()
                        .unwrap_or("GET")
                        .to_string();
                    let url = ev.params["request"]["url"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();

                    let orig_hdrs = extract_bidi_headers(&ev.params["request"]["headers"]);
                    let id = shared.next_net_id.fetch_add(1, Ordering::SeqCst);
                    {
                        let mut hist = shared.network_history.lock().await;
                        if hist.len() >= 500 {
                            let overflow = hist.len() + 1 - 500;
                            hist.drain(0..overflow);
                        }
                        hist.push(BidiNetworkEntry {
                            id,
                            request_id: req_id.clone(),
                            method: method.clone(),
                            url: url.clone(),
                            status: 0,
                            http_version: String::new(),
                            mime_type: None,
                            request_headers: orig_hdrs.clone(),
                            request_body: None,
                            response_headers: Vec::new(),
                            failed: false,
                            body: None,
                        });
                    }

                    if blocked {
                        let latency_ms = shared.throttle_latency_ms.load(Ordering::SeqCst);
                        let policy_err = shared.http_policy.lock().await.check(&method, &url).err();
                        let matched_mock = if policy_err.is_none() {
                            shared.interceptor.lock().await.match_request(&method, &url)
                        } else {
                            None
                        };
                        let is_offline = shared.offline.load(Ordering::SeqCst);
                        let auth_orig = shared.auth_origin.lock().await.clone();
                        let same_auth_origin = !auth_orig.is_empty()
                            && farsite_runtime::url_origin(&url).eq_ignore_ascii_case(&auth_orig);
                        let extra_hdrs: Vec<(String, String)> = shared
                            .extra_headers
                            .lock()
                            .await
                            .iter()
                            .filter(|(k, _)| {
                                !k.eq_ignore_ascii_case("authorization") || same_auth_origin
                            })
                            .cloned()
                            .collect();
                        let bidi_c = bidi.clone();
                        let shared_c = Arc::clone(&shared);
                        tokio::spawn(async move {
                            if policy_err.is_some() {
                                let _ = bidi_c
                                    .send("network.failRequest", json!({ "request": req_id }))
                                    .await;
                            } else if let Some(mock) = matched_mock {
                                let delay = latency_ms.max(mock.delay_ms);
                                if delay > 0 {
                                    tokio::time::sleep(Duration::from_millis(delay)).await;
                                }
                                match mock.action {
                                    InterceptAction::Abort => {
                                        let _ = bidi_c
                                            .send("network.failRequest", json!({ "request": req_id }))
                                            .await;
                                    }
                                    InterceptAction::Continue if is_offline => {
                                        let _ = bidi_c
                                            .send(
                                                "network.failRequest",
                                                json!({ "request": req_id }),
                                            )
                                            .await;
                                    }
                                    InterceptAction::Continue => {
                                        let mut params = json!({ "request": req_id });
                                        let mut merged = orig_hdrs.clone();
                                        let mut changed = false;
                                        for (k, v) in extra_hdrs.iter().chain(mock.extra_headers.iter()) {
                                            merged.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
                                            merged.push((k.clone(), v.clone()));
                                            changed = true;
                                        }
                                        if changed {
                                            let hdrs: Vec<Value> = merged
                                                .iter()
                                                .map(|(k, v)| {
                                                    json!({ "name": k, "value": { "type": "string", "value": v } })
                                                })
                                                .collect();
                                            params["headers"] = Value::Array(hdrs);
                                        }
                                        let _ = bidi_c
                                            .send("network.continueRequest", params)
                                            .await;
                                    }
                                    InterceptAction::Fulfill => {
                                        let body_str =
                                            String::from_utf8_lossy(&mock.body).into_owned();
                                        {
                                            let mut hist = shared_c.network_history.lock().await;
                                            if let Some(entry) = hist
                                                .iter_mut()
                                                .rev()
                                                .find(|e| e.request_id == req_id)
                                            {
                                                entry.body = Some(body_str.clone());
                                            }
                                        }
                                        let mut hdrs = vec![json!({
                                            "name": "Content-Type",
                                            "value": { "type": "string", "value": mock.content_type }
                                        })];
                                        for (k, v) in &mock.extra_headers {
                                            hdrs.push(json!({
                                                "name": k,
                                                "value": { "type": "string", "value": v }
                                            }));
                                        }
                                        let _ = bidi_c
                                            .send(
                                                "network.provideResponse",
                                                json!({
                                                    "request": req_id,
                                                    "statusCode": mock.status,
                                                    "reasonPhrase": "OK",
                                                    "headers": hdrs,
                                                    "body": { "type": "string", "value": body_str }
                                                }),
                                            )
                                            .await;
                                    }
                                }
                            } else if is_offline {
                                let _ = bidi_c
                                    .send("network.failRequest", json!({ "request": req_id }))
                                    .await;
                            } else {
                                if latency_ms > 0 {
                                    tokio::time::sleep(Duration::from_millis(latency_ms)).await;
                                }
                                let mut params = json!({ "request": req_id });
                                if !extra_hdrs.is_empty() {
                                    let mut merged = orig_hdrs;
                                    for (k, v) in &extra_hdrs {
                                        merged.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
                                        merged.push((k.clone(), v.clone()));
                                    }
                                    let hdrs: Vec<Value> = merged
                                        .iter()
                                        .map(|(k, v)| {
                                            json!({ "name": k, "value": { "type": "string", "value": v } })
                                        })
                                        .collect();
                                    params["headers"] = Value::Array(hdrs);
                                }
                                let _ = bidi_c
                                    .send("network.continueRequest", params)
                                    .await;
                            }
                        });
                    }
                }
                "network.responseCompleted" => {
                    farsite_runtime::sat_dec_atomic(&shared.in_flight);
                    let req_id = ev.params["request"]["request"].as_str().unwrap_or("");
                    let status = ev.params["response"]["status"].as_u64().unwrap_or(0) as u16;
                    let proto = ev.params["response"]["protocol"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let mime = ev.params["response"]["mimeType"]
                        .as_str()
                        .map(ToString::to_string);
                    let resp_hdrs = extract_bidi_headers(&ev.params["response"]["headers"]);
                    let mut hist = shared.network_history.lock().await;
                    if let Some(entry) = hist.iter_mut().rev().find(|e| e.request_id == req_id) {
                        entry.status = status;
                        entry.http_version = proto;
                        entry.mime_type = mime;
                        entry.response_headers = resp_hdrs;
                        if status >= 400 {
                            entry.failed = true;
                        }
                    }
                }
                "network.fetchError" => {
                    farsite_runtime::sat_dec_atomic(&shared.in_flight);
                    let req_id = ev.params["request"]["request"].as_str().unwrap_or("");
                    let mut hist = shared.network_history.lock().await;
                    if let Some(entry) = hist.iter_mut().rev().find(|e| e.request_id == req_id) {
                        entry.failed = true;
                    }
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
                        let _ = bidi_c.send("browsingContext.handleUserPrompt", params).await;
                    });
                }
                _ => {}
            }
        }
    })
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
