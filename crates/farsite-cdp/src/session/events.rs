//! CDP background event watcher for dialogs, OOPIF child frames, popups, and Fetch/Network.

use super::{CdpNetworkEntry, SharedTabState, network::enable_fetch_for_session};
use crate::snapshot::{ChildFrameSession, PRELOAD_SCRIPT, ensure_preload_installed};
use crate::transport::{CdpConnection, CdpEvent};
use base64::Engine as _;
use farsite_net::RouteInterceptor;
use farsite_proto::{DialogAction, InterceptAction};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tokio::sync::broadcast;
use tokio::task::JoinHandle;

pub(super) fn spawn_event_watcher(
    cdp: CdpConnection,
    shared: Arc<SharedTabState>,
    mut rx: broadcast::Receiver<CdpEvent>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            let ev = match rx.recv().await {
                Ok(ev) => ev,
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if ev.method == "Target.targetCreated" {
                let info = &ev.params["targetInfo"];
                if info["type"].as_str() == Some("page")
                    && info["openerId"].as_str() == Some(shared.target_id.as_str())
                    && let Some(tid) = info["targetId"].as_str()
                {
                    let mut popups = shared.pending_popups.lock().await;
                    if !popups.iter().any(|p| p == tid) {
                        popups.push(tid.to_string());
                    }
                }
                continue;
            }
            if ev.method == "Target.detachedFromTarget" {
                if let Some(child_sid) = ev.params["sessionId"].as_str() {
                    shared
                        .child_frames
                        .lock()
                        .await
                        .retain(|c| c.session_id != child_sid);
                    shared
                        .in_flight
                        .lock()
                        .unwrap()
                        .retain(|(session, _)| session != child_sid);
                }
                continue;
            }
            let Some(ref sid) = ev.session_id else {
                continue;
            };
            let is_main = sid == &shared.main_session_id;
            let is_child = !is_main
                && shared
                    .child_frames
                    .lock()
                    .await
                    .iter()
                    .any(|c| &c.session_id == sid);
            if !is_main && !is_child {
                continue;
            }

            match ev.method.as_str() {
                "Target.attachedToTarget" => {
                    let child_sid = ev.params["sessionId"].as_str().unwrap_or("").to_string();
                    let target_type = ev.params["targetInfo"]["type"].as_str().unwrap_or("");
                    let target_url = ev.params["targetInfo"]["url"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    if !child_sid.is_empty() && target_type == "iframe" {
                        let fidx = shared.next_frame_idx.fetch_add(1, Ordering::SeqCst);
                        shared.child_frames.lock().await.push(ChildFrameSession {
                            frame_idx: fidx,
                            session_id: child_sid.clone(),
                            url: target_url,
                            target_id: ev.params["targetInfo"]["targetId"]
                                .as_str()
                                .unwrap_or("")
                                .to_string(),
                            parent_session_id: sid.clone(),
                        });
                        // Synchronize with policy/mock changes installing Fetch on existing sessions.
                        {
                            let enabled = shared.fetch_enabled.lock().await;
                            let response_enabled = shared.fetch_response_enabled.lock().await;
                            let _ = cdp
                                .send(Some(&child_sid), "Network.enable", json!({}))
                                .await;
                            let (has_mocks, has_response_mocks) = {
                                let interceptor = shared.interceptor.lock().await;
                                (!interceptor.is_empty(), interceptor.has_response_rules())
                            };
                            if *enabled || !shared.http_policy.lock().await.is_empty() || has_mocks
                            {
                                let _ = enable_fetch_for_session(
                                    &cdp,
                                    &child_sid,
                                    *response_enabled || has_response_mocks,
                                )
                                .await;
                            }
                        }
                        let cdp_c = cdp.clone();
                        let state = shared.clone();
                        tokio::spawn(async move {
                            let _ = cdp_c
                                .send(
                                    Some(&child_sid),
                                    "Target.setAutoAttach",
                                    json!({"autoAttach": true, "waitForDebuggerOnStart": false, "flatten": true}),
                                )
                                .await;
                            let _ = cdp_c.send(Some(&child_sid), "Page.enable", json!({})).await;
                            let armed = state.file_chooser_paths.lock().await;
                            if armed.is_some() {
                                let _ = cdp_c
                                    .send(
                                        Some(&child_sid),
                                        "Page.setInterceptFileChooserDialog",
                                        json!({"enabled":true}),
                                    )
                                    .await;
                            }
                            drop(armed);
                            let _ = cdp_c
                                .send(
                                    Some(&child_sid),
                                    "Page.addScriptToEvaluateOnNewDocument",
                                    json!({ "source": PRELOAD_SCRIPT }),
                                )
                                .await;
                            let _ = ensure_preload_installed(&cdp_c, &child_sid).await;
                        });
                    }
                }
                "Network.requestWillBeSent" => {
                    let req_id = ev.params["requestId"].as_str().unwrap_or("").to_string();
                    shared
                        .in_flight
                        .lock()
                        .unwrap()
                        .insert((sid.clone(), req_id.clone()));
                    let method = ev.params["request"]["method"]
                        .as_str()
                        .unwrap_or("GET")
                        .to_string();
                    let url = ev.params["request"]["url"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let req_headers = extract_headers_map(&ev.params["request"]["headers"]);
                    let req_body = ev.params["request"]["postData"]
                        .as_str()
                        .map(ToString::to_string);
                    let id = shared.next_net_id.fetch_add(1, Ordering::SeqCst);
                    let mut hist = shared.network_history.lock().await;
                    if hist.len() >= 500 {
                        let overflow = hist.len() + 1 - 500;
                        hist.drain(0..overflow);
                    }
                    hist.push(CdpNetworkEntry {
                        id,
                        request_id: req_id,
                        method,
                        url,
                        status: 0,
                        http_version: String::new(),
                        mime_type: None,
                        request_headers: req_headers,
                        request_body: req_body,
                        response_headers: Vec::new(),
                        failed: false,
                        mocked: false,
                    });
                }
                "Network.responseReceived" => {
                    let req_id = ev.params["requestId"].as_str().unwrap_or("");
                    let status = ev.params["response"]["status"].as_u64().unwrap_or(0) as u16;
                    let proto = ev.params["response"]["protocol"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let mime = ev.params["response"]["mimeType"]
                        .as_str()
                        .map(ToString::to_string);
                    let resp_headers = extract_headers_map(&ev.params["response"]["headers"]);
                    let mut hist = shared.network_history.lock().await;
                    if let Some(entry) = hist.iter_mut().rev().find(|e| e.request_id == req_id) {
                        entry.status = status;
                        entry.http_version = proto;
                        entry.mime_type = mime;
                        entry.response_headers = resp_headers;
                        if status >= 400 {
                            entry.failed = true;
                        }
                    }
                }
                "Network.loadingFinished" => {
                    let req_id = ev.params["requestId"].as_str().unwrap_or("");
                    shared
                        .in_flight
                        .lock()
                        .unwrap()
                        .remove(&(sid.clone(), req_id.to_string()));
                }
                "Network.loadingFailed" => {
                    let req_id = ev.params["requestId"].as_str().unwrap_or("");
                    shared
                        .in_flight
                        .lock()
                        .unwrap()
                        .remove(&(sid.clone(), req_id.to_string()));
                    let mut hist = shared.network_history.lock().await;
                    if let Some(entry) = hist.iter_mut().rev().find(|e| e.request_id == req_id) {
                        entry.failed = true;
                    }
                }
                "Page.fileChooserOpened" => {
                    let armed = shared.file_chooser_paths.lock().await;
                    if let (Some(files), Some(backend_id)) =
                        (armed.as_ref(), ev.params["backendNodeId"].as_u64())
                    {
                        let _ = cdp
                            .send(
                                Some(sid),
                                "DOM.setFileInputFiles",
                                json!({
                                    "backendNodeId":backend_id, "files":files
                                }),
                            )
                            .await;
                    }
                }
                "Page.javascriptDialogOpening" => {
                    let msg = ev.params["message"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    *shared.last_dialog.lock().await = Some(msg);
                    let (action, prompt) = shared.dialog_policy.lock().await.clone();
                    let mut params = json!({ "accept": action == DialogAction::Accept });
                    if let Some(p) = prompt {
                        params["promptText"] = Value::String(p);
                    }
                    let cdp_c = cdp.clone();
                    let sid_c = sid.clone();
                    tokio::spawn(async move {
                        let _ = cdp_c
                            .send(Some(&sid_c), "Page.handleJavaScriptDialog", params)
                            .await;
                    });
                }
                "Fetch.requestPaused" => {
                    let fetch_req_id = ev.params["requestId"].as_str().unwrap_or("").to_string();
                    let method = ev.params["request"]["method"]
                        .as_str()
                        .unwrap_or("GET")
                        .to_string();
                    let url = ev.params["request"]["url"]
                        .as_str()
                        .unwrap_or("")
                        .to_string();
                    let is_response_stage = ev.params.get("responseStatusCode").is_some();
                    let orig_status = ev.params["responseStatusCode"].as_u64().unwrap_or(200) as u16;
                    let orig_resp_headers = ev.params["responseHeaders"].as_array().cloned().unwrap_or_default();

                    if is_response_stage {
                        let matched_resp = shared
                            .interceptor
                            .lock()
                            .await
                            .match_response(&method, &url, None);
                        let cdp_c = cdp.clone();
                        let sid_c = sid.clone();
                        tokio::spawn(async move {
                            if let Some(rule) = matched_resp {
                                if rule.delay_ms > 0 {
                                    tokio::time::sleep(Duration::from_millis(rule.delay_ms)).await;
                                }
                                let body_res = cdp_c
                                    .send(
                                        Some(&sid_c),
                                        "Fetch.getResponseBody",
                                        json!({ "requestId": fetch_req_id }),
                                    )
                                    .await
                                    .unwrap_or_else(|_| json!({}));
                                let raw_body = body_res["body"].as_str().unwrap_or("");
                                let body_bytes = if body_res["base64Encoded"].as_bool() == Some(true) {
                                    base64::engine::general_purpose::STANDARD
                                        .decode(raw_body)
                                        .unwrap_or_default()
                                } else {
                                    raw_body.as_bytes().to_vec()
                                };
                                let orig_pairs: Vec<(String, String)> = orig_resp_headers
                                    .into_iter()
                                    .map(|h| {
                                        (
                                            h["name"].as_str().unwrap_or("").to_string(),
                                            h["value"].as_str().unwrap_or("").to_string(),
                                        )
                                    })
                                    .collect();
                                let mutated = RouteInterceptor::apply_response_mutation(
                                    &rule,
                                    orig_status,
                                    orig_pairs,
                                    body_bytes,
                                );
                                let hdrs: Vec<Value> = mutated
                                    .headers
                                    .into_iter()
                                    .map(|(k, v)| json!({ "name": k, "value": v }))
                                    .collect();
                                let b64 = base64::engine::general_purpose::STANDARD.encode(&mutated.body);
                                let _ = cdp_c
                                    .send(
                                        Some(&sid_c),
                                        "Fetch.fulfillRequest",
                                        json!({
                                            "requestId": fetch_req_id,
                                            "responseCode": mutated.status,
                                            "responseHeaders": hdrs,
                                            "body": b64
                                        }),
                                    )
                                    .await;
                            } else {
                                let _ = cdp_c
                                    .send(
                                        Some(&sid_c),
                                        "Fetch.continueResponse",
                                        json!({ "requestId": fetch_req_id }),
                                    )
                                    .await;
                            }
                        });
                        continue;
                    }

                    let policy_err = shared.http_policy.lock().await.check(&method, &url).err();
                    let scoped_auth = {
                        let auth = shared.scoped_auth_header.lock().await.clone();
                        let auth_orig = shared.auth_origin.lock().await.clone();
                        auth.filter(|_| {
                            !auth_orig.is_empty()
                                && farsite_runtime::url_origin(&url).eq_ignore_ascii_case(&auth_orig)
                        })
                    };
                    let req_hdrs_orig = extract_headers_map(&ev.params["request"]["headers"]);
                    let matched_mock = if policy_err.is_none() {
                        shared
                            .interceptor
                            .lock()
                            .await
                            .match_request(&method, &url)
                    } else {
                        None
                    };

                    let cdp_c = cdp.clone();
                    let sid_c = sid.clone();
                    tokio::spawn(async move {
                        if policy_err.is_some() {
                            let _ = cdp_c
                                .send(
                                    Some(&sid_c),
                                    "Fetch.failRequest",
                                    json!({
                                        "requestId": fetch_req_id,
                                        "errorReason": "BlockedByClient"
                                    }),
                                )
                                .await;
                        } else if let Some(mock) = matched_mock {
                            if mock.delay_ms > 0 {
                                tokio::time::sleep(Duration::from_millis(mock.delay_ms)).await;
                            }
                            match mock.action {
                                InterceptAction::Abort => {
                                    let _ = cdp_c
                                        .send(
                                            Some(&sid_c),
                                            "Fetch.failRequest",
                                            json!({
                                                "requestId": fetch_req_id,
                                                "errorReason": "Aborted"
                                            }),
                                        )
                                        .await;
                                }
                                InterceptAction::Continue => {
                                    let mut params = json!({ "requestId": fetch_req_id });
                                    let mut merged = req_hdrs_orig;
                                    if let Some(ref auth) = scoped_auth
                                        && !merged
                                            .iter()
                                            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                                    {
                                        merged.push(("Authorization".into(), auth.clone()));
                                    }
                                    for (k, v) in &mock.extra_headers {
                                        merged.retain(|(ek, _)| !ek.eq_ignore_ascii_case(k));
                                        merged.push((k.clone(), v.clone()));
                                    }
                                    if !mock.extra_headers.is_empty() || scoped_auth.is_some() {
                                        let hdrs: Vec<Value> = merged
                                            .iter()
                                            .map(|(k, v)| json!({ "name": k, "value": v }))
                                            .collect();
                                        params["headers"] = Value::Array(hdrs);
                                    }
                                    let _ = cdp_c
                                        .send(Some(&sid_c), "Fetch.continueRequest", params)
                                        .await;
                                }
                                InterceptAction::Fulfill => {
                                    let b64 = base64::engine::general_purpose::STANDARD
                                        .encode(&mock.body);
                                    let mut hdrs = vec![
                                        json!({ "name": "Content-Type", "value": mock.content_type }),
                                        json!({ "name": "Access-Control-Allow-Origin", "value": "*" }),
                                    ];
                                    for (k, v) in &mock.extra_headers {
                                        hdrs.push(json!({ "name": k, "value": v }));
                                    }
                                    let _ = cdp_c
                                        .send(
                                            Some(&sid_c),
                                            "Fetch.fulfillRequest",
                                            json!({
                                                "requestId": fetch_req_id,
                                                "responseCode": mock.status,
                                                "responseHeaders": hdrs,
                                                "body": b64
                                            }),
                                        )
                                        .await;
                                }
                            }
                        } else {
                            let mut params = json!({ "requestId": fetch_req_id });
                            if let Some(ref auth) = scoped_auth {
                                let mut merged = req_hdrs_orig;
                                if !merged
                                    .iter()
                                    .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
                                {
                                    merged.push(("Authorization".into(), auth.clone()));
                                }
                                let hdrs: Vec<Value> = merged
                                    .iter()
                                    .map(|(k, v)| json!({ "name": k, "value": v }))
                                    .collect();
                                params["headers"] = Value::Array(hdrs);
                            }
                            let _ = cdp_c
                                .send(Some(&sid_c), "Fetch.continueRequest", params)
                                .await;
                        }
                    });
                }
                _ => {}
            }
        }
    })
}

fn extract_headers_map(val: &Value) -> Vec<(String, String)> {
    val.as_object()
        .map(|m| {
            m.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str().map(ToString::to_string).unwrap_or_else(|| v.to_string()),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}
