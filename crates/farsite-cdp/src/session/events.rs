//! CDP background event watcher for dialogs, OOPIF child frames, popups, and Fetch/Network.

use super::{
    CdpDownload, CdpNetworkEntry, CdpWorker, SharedTabState, network::enable_fetch_for_session,
};
use crate::snapshot::{ChildFrameSession, PRELOAD_SCRIPT, ensure_preload_installed};
use crate::transport::{CdpConnection, CdpEvent};
use base64::Engine as _;
use farsite_net::RouteInterceptor;
use farsite_proto::{DialogAction, InterceptAction, InterceptStage};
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
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    shared.events_lost.fetch_add(n, Ordering::Relaxed);
                    continue;
                }
                Err(broadcast::error::RecvError::Closed) => break,
            };
            if ev.method.starts_with("Browser.download") {
                handle_download_event(&shared, &ev).await;
                continue;
            }
            if matches!(
                ev.method.as_str(),
                "Target.targetCreated" | "Target.targetInfoChanged"
            ) {
                let info = &ev.params["targetInfo"];
                if info["type"].as_str() == Some("shared_worker") {
                    attach_shared_worker(&cdp, &shared, info).await;
                    continue;
                }
                if ev.method == "Target.targetCreated"
                    && info["type"].as_str() == Some("page")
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
                        .workers
                        .lock()
                        .await
                        .retain(|w| w.session_id != child_sid);
                    super::storage::detach_restore_scripts(&shared, child_sid).await;
                    shared
                        .in_flight
                        .lock()
                        .unwrap()
                        .retain(|(session, _)| session != child_sid);
                    shared
                        .auth_attempts
                        .lock()
                        .await
                        .retain(|(session, _), _| session != child_sid);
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
            let is_worker = !is_main
                && !is_child
                && shared
                    .workers
                    .lock()
                    .await
                    .iter()
                    .any(|w| &w.session_id == sid);
            if !is_main && !is_child && !is_worker {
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
                    if !child_sid.is_empty() && matches!(target_type, "worker" | "shared_worker") {
                        track_worker(&cdp, &shared, child_sid.clone(), &ev.params["targetInfo"])
                            .await;
                        if shared
                            .workers
                            .lock()
                            .await
                            .iter()
                            .any(|w| w.session_id == child_sid)
                        {
                            resume_target(&cdp, &shared, &child_sid).await;
                        }
                    } else if !child_sid.is_empty() && target_type == "iframe" {
                        if let Some(id) = ev.params["targetInfo"]["targetId"].as_str() {
                            shared.frame_ids.lock().await.insert(id.to_owned());
                        }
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
                        // Keep the OOPIF paused until network interception and preloads are installed.
                        let enabled = shared.fetch_enabled.lock().await;
                        let response_enabled = shared.fetch_response_enabled.lock().await;
                        record_protocol_result(
                            &shared,
                            "Network.enable",
                            cdp.send(Some(&child_sid), "Network.enable", json!({}))
                                .await,
                        )
                        .await;
                        let has_response_mocks =
                            shared.interceptor.lock().await.has_response_rules();
                        if let Err(err) = enable_fetch_for_session(
                            &cdp,
                            &child_sid,
                            *response_enabled || has_response_mocks,
                        )
                        .await
                        {
                            record_network_error(&shared, format!("child Fetch.enable: {err}"))
                                .await;
                            // Resuming here would bypass the tab's HTTP policy.
                            continue;
                        }
                        drop(response_enabled);
                        drop(enabled);
                        for (method, params) in [
                            (
                                "Target.setAutoAttach",
                                json!({"autoAttach":true,"waitForDebuggerOnStart":true,"flatten":true}),
                            ),
                            ("Page.enable", json!({})),
                            (
                                "Page.addScriptToEvaluateOnNewDocument",
                                json!({"source": PRELOAD_SCRIPT, "runImmediately":true}),
                            ),
                        ] {
                            record_protocol_result(
                                &shared,
                                method,
                                cdp.send(Some(&child_sid), method, params).await,
                            )
                            .await;
                        }
                        if shared.file_chooser_paths.lock().await.is_some() {
                            record_protocol_result(
                                &shared,
                                "Page.setInterceptFileChooserDialog",
                                cdp.send(
                                    Some(&child_sid),
                                    "Page.setInterceptFileChooserDialog",
                                    json!({"enabled":true}),
                                )
                                .await,
                            )
                            .await;
                        }
                        for error in super::storage::install_child_restore_scripts(&cdp, &shared, &child_sid).await {
                            record_network_error(&shared, format!("child storage preload: {error}")).await;
                        }
                        resume_target(&cdp, &shared, &child_sid).await;
                        let cdp_c = cdp.clone();
                        let state = shared.clone();
                        tokio::spawn(async move {
                            if let Err(err) = ensure_preload_installed(&cdp_c, &child_sid).await {
                                record_network_error(&state, format!("child preload: {err}")).await;
                            }
                        });
                    } else if !child_sid.is_empty() {
                        resume_target(&cdp, &shared, &child_sid).await;
                    }
                }
                "Page.frameAttached" | "Page.frameNavigated" => {
                    if ev.method == "Page.frameNavigated"
                        && let Some(loader_id) = ev.params["frame"]["loaderId"].as_str()
                        && !loader_id.is_empty()
                    {
                        shared.in_flight.lock().unwrap().retain(|(_, id)| id != loader_id);
                    }
                    if is_main
                        && ev.method == "Page.frameNavigated"
                        && ev.params["frame"].get("parentId").is_none()
                        && let Some(url) = ev.params["frame"]["url"].as_str()
                    {
                        *shared.worker_origin.lock().await = farsite_runtime::url_origin(url);
                    }
                    if let Some(id) = ev.params["frameId"]
                        .as_str()
                        .or_else(|| ev.params["frame"]["id"].as_str())
                    {
                        shared.frame_ids.lock().await.insert(id.to_owned());
                    }
                }
                "Page.frameDetached" => {
                    if let Some(id) = ev.params["frameId"].as_str() {
                        shared.frame_ids.lock().await.remove(id);
                    }
                }
                "Runtime.consoleAPICalled" if is_worker => {
                    let level = ev.params["type"].as_str().unwrap_or("log");
                    let message = ev.params["args"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|arg| match arg.get("value") {
                            Some(Value::String(s)) => s.clone(),
                            Some(value) => value.to_string(),
                            None => arg["description"].as_str().unwrap_or("").to_owned(),
                        })
                        .collect::<Vec<_>>()
                        .join(" ");
                    push_log(
                        &mut *shared.worker_console.lock().await,
                        json!({"level": if level == "warning" { "warn" } else {level}, "message": message}),
                        200,
                    );
                }
                "Runtime.exceptionThrown" if is_worker => {
                    let details = &ev.params["exceptionDetails"];
                    let message = details["exception"]["description"]
                        .as_str()
                        .or_else(|| details["text"].as_str())
                        .unwrap_or("worker exception");
                    push_log(&mut *shared.worker_errors.lock().await, json!(message), 100);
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
                    if let Some(response) = ev.params.get("redirectResponse")
                        && let Some(previous) = hist
                            .iter_mut()
                            .rev()
                            .find(|e| e.request_id == req_id && e.session_id == *sid)
                    {
                        previous.status = response["status"].as_u64().unwrap_or(0) as u16;
                        previous.http_version =
                            response["protocol"].as_str().unwrap_or("").to_owned();
                        previous.mime_type = response["mimeType"].as_str().map(str::to_owned);
                        previous.response_headers = extract_headers_map(&response["headers"]);
                        previous.failed = previous.status >= 400;
                        previous.redirected = true;
                        previous.completed = true;
                    }
                    if hist.len() >= 500 {
                        let overflow = hist.len() + 1 - 500;
                        hist.drain(0..overflow);
                        shared
                            .history_evicted
                            .fetch_add(overflow as u64, Ordering::Relaxed);
                    }
                    hist.push(CdpNetworkEntry {
                        id,
                        request_id: req_id,
                        session_id: sid.clone(),
                        completed: false,
                        method,
                        url,
                        status: 0,
                        http_version: String::new(),
                        mime_type: None,
                        request_headers: req_headers,
                        request_body: req_body,
                        response_headers: Vec::new(),
                        failed: false,
                        transport_failed: false,
                        redirected: false,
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
                    if let Some(entry) = hist
                        .iter_mut()
                        .rev()
                        .find(|e| e.request_id == req_id && e.session_id == *sid)
                    {
                        entry.status = status;
                        entry.http_version = proto;
                        entry.mime_type = mime;
                        entry.response_headers = resp_headers;
                        if status >= 400 {
                            entry.failed = true;
                        }
                    }
                }
                "Network.responseReceivedExtraInfo" => {
                    let req_id = ev.params["requestId"].as_str().unwrap_or("");
                    let status = ev.params["statusCode"].as_u64().unwrap_or(0) as u16;
                    if status > 0 {
                        let mut hist = shared.network_history.lock().await;
                        if let Some(entry) = hist
                            .iter_mut()
                            .rev()
                            .find(|e| e.request_id == req_id && e.session_id == *sid)
                            && entry.status == 0
                        {
                            entry.status = status;
                            if status >= 400 {
                                entry.failed = true;
                            }
                        }
                    }
                }
                "Network.loadingFinished" => {
                    let req_id = ev.params["requestId"].as_str().unwrap_or("");
                    shared
                        .auth_attempts
                        .lock()
                        .await
                        .retain(|(session, _), attempt| {
                            session != sid || attempt.network_id.as_deref() != Some(req_id)
                        });
                    if !req_id.is_empty() {
                        shared.in_flight.lock().unwrap().retain(|(_, id)| id != req_id);
                    }
                    if let Some(entry) = shared
                        .network_history
                        .lock()
                        .await
                        .iter_mut()
                        .rev()
                        .find(|e| e.request_id == req_id && e.session_id == *sid)
                    {
                        entry.completed = true;
                    }
                }
                "Network.loadingFailed" => {
                    let req_id = ev.params["requestId"].as_str().unwrap_or("");
                    shared
                        .auth_attempts
                        .lock()
                        .await
                        .retain(|(session, _), attempt| {
                            session != sid || attempt.network_id.as_deref() != Some(req_id)
                        });
                    if !req_id.is_empty() {
                        shared.in_flight.lock().unwrap().retain(|(_, id)| id != req_id);
                    }
                    let mut hist = shared.network_history.lock().await;
                    if let Some(entry) = hist
                        .iter_mut()
                        .rev()
                        .find(|e| e.request_id == req_id && e.session_id == *sid)
                    {
                        entry.failed = true;
                        entry.transport_failed = true;
                        entry.status = 0;
                        entry.completed = false;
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
                "Network.webSocketCreated"
                | "Network.webSocketWillSendHandshakeRequest"
                | "Network.webSocketHandshakeResponseReceived"
                | "Network.webSocketFrameSent"
                | "Network.webSocketFrameReceived"
                | "Network.webSocketFrameError"
                | "Network.webSocketClosed" => {
                    let mut params = ev.params;
                    // Handshake headers can include credentials, so redact them before exposing events.
                    for field in ["request", "response"] {
                        if let Some(obj) = params.get_mut(field).and_then(Value::as_object_mut) {
                            if let Some(headers) = obj.get_mut("headers") {
                                *headers = Value::Object(
                                    super::redact_headers(&extract_headers_map(headers))
                                        .into_iter()
                                        .map(|(name, value)| (name, json!(value)))
                                        .collect(),
                                );
                            }
                            obj.remove("headersText");
                            obj.remove("requestHeadersText");
                            obj.remove("requestHeaders");
                            if let Some(payload) = obj.get_mut("payloadData")
                                && let Some(data) = payload.as_str()
                                && data.len() > 262144
                            {
                                *payload = json!(&data[..data.floor_char_boundary(262144)]);
                                obj.insert("payloadTruncated".into(), json!(true));
                            }
                        }
                    }
                    push_log(
                        &mut *shared.websocket_events.lock().await,
                        json!({"method":ev.method,"session_id":sid,"params":params}),
                        500,
                    );
                }
                "Fetch.authRequired" => {
                    handle_auth(&cdp, &shared, sid, &ev.params).await;
                }
                "Fetch.requestPaused" => {
                    handle_request_paused(&cdp, &shared, sid, ev.params).await;
                }
                _ => {}
            }
        }
    })
}

async fn record_network_error(shared: &SharedTabState, message: String) {
    push_log(
        &mut *shared.network_errors.lock().await,
        json!(message),
        100,
    );
}

async fn record_protocol_result(
    shared: &SharedTabState,
    method: &str,
    result: Result<Value, crate::transport::CdpError>,
) {
    if let Err(error) = result {
        record_network_error(shared, format!("{method}: {error}")).await;
    }
}

async fn resume_target(cdp: &CdpConnection, shared: &SharedTabState, sid: &str) {
    record_protocol_result(
        shared,
        "Runtime.runIfWaitingForDebugger",
        cdp.send(Some(sid), "Runtime.runIfWaitingForDebugger", json!({}))
            .await,
    )
    .await;
}

async fn resolve_fetch(
    cdp: &CdpConnection,
    shared: &SharedTabState,
    sid: &str,
    method: &str,
    params: Value,
) {
    let request = params["requestId"].clone();
    if let Err(error) = cdp.send(Some(sid), method, params).await {
        record_network_error(shared, format!("{method}: {error}")).await;
        if method != "Fetch.failRequest" {
            record_protocol_result(
                shared,
                "Fetch.failRequest",
                cdp.send(
                    Some(sid),
                    "Fetch.failRequest",
                    json!({"requestId":request,"errorReason":"Failed"}),
                )
                .await,
            )
            .await;
        }
    }
}

async fn handle_auth(cdp: &CdpConnection, shared: &SharedTabState, sid: &str, params: &Value) {
    let request = params["requestId"].as_str().unwrap_or("");
    let challenge = &params["authChallenge"];
    let origin = crate::transport::http_origin(challenge["origin"].as_str().unwrap_or(""));
    let credentials = if challenge["source"] == "Proxy" {
        cdp.proxy_credentials
            .as_deref()
            .filter(|credentials| credentials.origin == origin)
            .map(|credentials| (credentials.username.clone(), credentials.password.clone()))
    } else if !origin.is_empty()
        && origin == *shared.auth_origin.lock().await
        && origin == crate::transport::http_origin(params["request"]["url"].as_str().unwrap_or(""))
    {
        shared
            .scoped_auth_header
            .lock()
            .await
            .as_deref()
            .and_then(basic_credentials)
    } else {
        None
    };
    let mut response = json!({"response":"Default"});
    if let Some((username, password)) = credentials {
        let mut attempts = shared.auth_attempts.lock().await;
        let key = (sid.to_owned(), request.to_owned());
        let capacity = attempts.len() < 10000 || attempts.contains_key(&key);
        if capacity && !attempts.entry(key.clone()).or_default().provided {
            attempts.entry(key).or_default().provided = true;
            response =
                json!({"response":"ProvideCredentials","username":username,"password":password});
        } else {
            response = json!({"response":"CancelAuth"});
        }
    }
    resolve_fetch(
        cdp,
        shared,
        sid,
        "Fetch.continueWithAuth",
        json!({"requestId":request,"authChallengeResponse":response}),
    )
    .await;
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

// Shared workers are discovered at browser scope, unlike dedicated page workers.
// Match the browser context before attaching, and in the default context also
// restrict to the tab's origin.
async fn attach_shared_worker(cdp: &CdpConnection, shared: &SharedTabState, info: &Value) {
    let Some(target_id) = info["targetId"].as_str() else {
        return;
    };
    let url = info["url"].as_str().unwrap_or("");
    if shared.worker_context_id.is_empty()
        || info["browserContextId"].as_str() != Some(shared.worker_context_id.as_str())
    {
        return;
    }
    if shared.default_context
        && (url.is_empty()
            || farsite_runtime::url_origin(url) != *shared.worker_origin.lock().await)
    {
        return;
    }
    {
        let mut workers = shared.workers.lock().await;
        if let Some(worker) = workers.iter_mut().find(|w| w.worker_id == target_id) {
            worker.url = url.to_owned();
            return;
        }
    }
    if let Ok(result) = cdp
        .send(
            None,
            "Target.attachToTarget",
            json!({"targetId": target_id, "flatten": true}),
        )
        .await
        && let Some(sid) = result["sessionId"].as_str()
    {
        track_worker(cdp, shared, sid.to_owned(), info).await;
    }
}

async fn track_worker(cdp: &CdpConnection, shared: &SharedTabState, sid: String, info: &Value) {
    let worker = CdpWorker {
        worker_id: info["targetId"].as_str().unwrap_or(&sid).to_owned(),
        session_id: sid.clone(),
        url: info["url"].as_str().unwrap_or("").to_owned(),
        kind: info["type"].as_str().unwrap_or("").to_owned(),
    };
    let enabled = shared.fetch_enabled.lock().await;
    let response_enabled = shared.fetch_response_enabled.lock().await;
    let mut workers = shared.workers.lock().await;
    if workers.iter().any(|w| w.session_id == sid) {
        return;
    }
    record_protocol_result(
        shared,
        "Runtime.enable",
        cdp.send(Some(&sid), "Runtime.enable", json!({})).await,
    )
    .await;
    record_protocol_result(
        shared,
        "Network.enable",
        cdp.send(Some(&sid), "Network.enable", json!({})).await,
    )
    .await;
    if *enabled && let Err(err) = enable_fetch_for_session(cdp, &sid, *response_enabled).await {
        record_network_error(shared, format!("worker Fetch.enable: {err}")).await;
        return;
    }
    let _ = cdp
        .send(
            Some(&sid),
            "Target.setAutoAttach",
            json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
        )
        .await;
    workers.push(worker);
}

fn push_log(entries: &mut Vec<Value>, value: Value, max: usize) {
    if entries.len() >= max {
        entries.remove(0);
    }
    entries.push(value);
}

async fn handle_download_event(shared: &SharedTabState, ev: &CdpEvent) {
    let Some(guid) = ev.params["guid"].as_str() else {
        return;
    };
    let mut pending = shared.pending_downloads.lock().await;
    match ev.method.as_str() {
        "Browser.downloadWillBegin" => {
            let Some(frame_id) = ev.params["frameId"].as_str() else {
                return;
            };
            if !shared.frame_ids.lock().await.contains(frame_id) {
                return;
            }
            // Chrome generates the guid, but keep the managed path confined to this directory.
            if guid.is_empty() || !guid.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                return;
            }
            let Some(dir) = shared.download_dir.lock().await.clone() else {
                return;
            };
            shared.download_guids.lock().await.insert(guid.to_owned());
            pending.insert(
                guid.to_owned(),
                CdpDownload {
                    guid: guid.to_owned(),
                    url: ev.params["url"].as_str().unwrap_or("").to_owned(),
                    suggested_filename: ev.params["suggestedFilename"]
                        .as_str()
                        .unwrap_or("")
                        .to_owned(),
                    path: dir.join(guid),
                    total_bytes: 0,
                    received_bytes: 0,
                },
            );
        }
        "Browser.downloadProgress" => {
            let Some(mut download) = pending.remove(guid) else {
                return;
            };
            download.total_bytes = ev.params["totalBytes"].as_f64().unwrap_or(0.0) as u64;
            download.received_bytes = ev.params["receivedBytes"].as_f64().unwrap_or(0.0) as u64;
            match ev.params["state"].as_str() {
                Some("completed") => {
                    if let Some(dir) = shared.context_download_dir.lock().await.as_ref() {
                        let source = dir.join(guid);
                        if source != download.path {
                            // A popup shares the opener's download configuration but owns its files.
                            if std::fs::rename(&source, &download.path).is_err() {
                                download.path = source;
                            }
                        }
                    }
                    shared.downloads.lock().await.push(download);
                }
                Some("canceled") => {}
                _ => {
                    pending.insert(guid.to_owned(), download);
                }
            }
        }
        _ => {}
    }
}

async fn handle_request_paused(
    cdp: &CdpConnection,
    shared: &Arc<SharedTabState>,
    sid: &str,
    event: Value,
) {
    let method = event["request"]["method"].as_str().unwrap_or("GET");
    let url = event["request"]["url"].as_str().unwrap_or("");
    let request_id = event["requestId"].as_str().unwrap_or("").to_owned();
    if (cdp.proxy_credentials.is_some() || shared.scoped_auth_header.lock().await.is_some())
        && let Some(network_id) = event["networkId"].as_str()
    {
        let mut attempts = shared.auth_attempts.lock().await;
        if attempts.len() < 10000 {
            attempts
                .entry((sid.to_owned(), request_id.clone()))
                .or_default()
                .network_id = Some(network_id.to_owned());
        }
    }
    let mut body = event["request"]["postData"]
        .as_str()
        .map(|s| s.as_bytes().to_vec());
    if let Some(entries) = event["request"]["postDataEntries"].as_array() {
        let decoded: Option<Vec<Vec<u8>>> = entries
            .iter()
            .map(|entry| {
                base64::engine::general_purpose::STANDARD
                    .decode(entry["bytes"].as_str()?)
                    .ok()
            })
            .collect();
        if let Some(decoded) = decoded {
            body = Some(decoded.concat());
        }
    }
    if body.is_none()
        && event["request"]["hasPostData"].as_bool() == Some(true)
        && let Some(network_id) = event["networkId"].as_str()
        && let Ok(result) = cdp
            .send(
                Some(sid),
                "Network.getRequestPostData",
                json!({"requestId": network_id}),
            )
            .await
    {
        body = result["postData"].as_str().map(|s| s.as_bytes().to_vec());
    }
    let cdp = cdp.clone();
    let sid = sid.to_owned();
    if event.get("responseStatusCode").is_some() || event.get("responseErrorReason").is_some() {
        let original = {
            let history = shared.network_history.lock().await;
            history
                .iter()
                .rev()
                .find(|e| {
                    e.session_id == sid
                        && Some(e.request_id.as_str()) == event["networkId"].as_str()
                })
                .map(|e| (e.url.clone(), e.request_body.clone()))
        };
        let original_url = original.as_ref().map(|(url, _)| url.as_str());
        let original_body = original
            .as_ref()
            .and_then(|(_, body)| body.as_deref())
            .map(str::as_bytes);
        let rule = shared.interceptor.lock().await.match_response_with_body(
            method,
            url,
            original_url,
            body.as_deref().or(original_body),
        );
        let shared = shared.clone();
        tokio::spawn(async move {
            let (command, params) = response_command(&cdp, &sid, &request_id, &event, rule).await;
            resolve_fetch(&cdp, &shared, &sid, command, params).await;
        });
        return;
    }

    let policy = shared.http_policy.lock().await.clone();
    let mut blocked = policy.check(method, url).is_err();
    let rule = if blocked {
        None
    } else {
        let mut interceptor = shared.interceptor.lock().await;
        let strict = interceptor.strict_unmatched_abort
            || interceptor
                .rules()
                .iter()
                .any(|r| r.stage == InterceptStage::Request && r.strict_unmatched_abort);
        // The shared interceptor synthesizes an Abort on a strict miss. Distinguish that
        // from an explicit abort before matching consumes the remaining hit count.
        blocked = strict
            && !interceptor.rules().iter().any(|r| {
                r.stage == InterceptStage::Request
                    && !r.fallback
                    && r.remaining_times != Some(0)
                    && r.matches_request_with_body(method, url, body.as_deref())
            });
        interceptor.match_request_with_body(method, url, body.as_deref())
    };
    let mut headers = extract_headers_map(&event["request"]["headers"]);
    let auth = shared.scoped_auth_header.lock().await.clone();
    let auth_origin = shared.auth_origin.lock().await.clone();
    let mut params = json!({"requestId": request_id});
    let mut command = "Fetch.continueRequest";
    let mut delay_ms = 0;
    if blocked {
        command = "Fetch.failRequest";
        params["errorReason"] = json!("BlockedByClient");
    } else {
        let mut headers_changed = false;
        let mut effective_origin = crate::transport::http_origin(url);
        if let Some(rule) = rule.as_ref() {
            delay_ms = rule.delay_ms;
            match rule.action {
                InterceptAction::Abort => {
                    command = "Fetch.failRequest";
                    params["errorReason"] = json!("Aborted");
                }
                InterceptAction::Fulfill => {
                    command = "Fetch.fulfillRequest";
                    let mut response_headers = vec![
                        ("Content-Type".to_owned(), rule.content_type.clone()),
                        ("Access-Control-Allow-Origin".to_owned(), "*".to_owned()),
                    ];
                    merge_headers(&mut response_headers, &rule.extra_headers);
                    params["responseCode"] = json!(rule.status_override.unwrap_or(rule.status));
                    params["responseHeaders"] = header_values(&response_headers);
                    params["body"] =
                        json!(base64::engine::general_purpose::STANDARD.encode(&rule.body));
                }
                InterceptAction::Continue => {
                    let effective_url = rule
                        .rewrite_url
                        .as_ref()
                        .map(|rewrite| {
                            url::Url::parse(url)
                                .and_then(|base| base.join(rewrite))
                                .map(|u| u.to_string())
                        })
                        .transpose();
                    if let Ok(rewritten) = effective_url {
                        let final_url = rewritten.as_deref().unwrap_or(url);
                        let final_method = rule.rewrite_method.as_deref().unwrap_or(method);
                        if policy.check(final_method, final_url).is_err() {
                            command = "Fetch.failRequest";
                            params["errorReason"] = json!("BlockedByClient");
                        } else {
                            if rewritten.is_some() {
                                params["url"] = json!(final_url);
                                let new_origin = crate::transport::http_origin(final_url);
                                if effective_origin != new_origin {
                                    // Keep the same cross-origin header boundary as NetClient.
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
                                                | "transfer-encoding"
                                        )
                                    });
                                    headers_changed = true;
                                    effective_origin = new_origin;
                                }
                            }
                            if rule.rewrite_method.is_some() {
                                params["method"] = json!(final_method);
                            }
                            if let Some(data) = &rule.rewrite_post_data {
                                params["postData"] =
                                    json!(base64::engine::general_purpose::STANDARD.encode(data));
                                headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
                                headers_changed = true;
                            }
                            merge_headers(&mut headers, &rule.extra_headers);
                            headers_changed |= !rule.extra_headers.is_empty();
                        }
                    } else {
                        command = "Fetch.failRequest";
                        params["errorReason"] = json!("BlockedByClient");
                    }
                }
            }
        }
        if command == "Fetch.continueRequest" {
            if let Some(auth) = auth
                && !auth_origin.is_empty()
                && effective_origin.eq_ignore_ascii_case(&auth_origin)
                && !headers
                    .iter()
                    .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
            {
                headers.push(("Authorization".into(), auth));
                headers_changed = true;
            }
            if headers_changed {
                params["headers"] = header_values(&headers);
            }
        }
    }
    if rule.is_some()
        && !blocked
        && let Some(network_id) = event["networkId"].as_str()
        && let Some(entry) = shared
            .network_history
            .lock()
            .await
            .iter_mut()
            .rev()
            .find(|e| e.session_id == sid && e.request_id == network_id)
    {
        entry.mocked = true;
    }
    let shared = shared.clone();
    tokio::spawn(async move {
        if delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
        }
        resolve_fetch(&cdp, &shared, &sid, command, params).await;
    });
}

async fn response_command(
    cdp: &CdpConnection,
    sid: &str,
    request_id: &str,
    event: &Value,
    rule: Option<farsite_net::MockRule>,
) -> (&'static str, Value) {
    let mut params = json!({"requestId": request_id});
    let Some(rule) = rule else {
        return ("Fetch.continueResponse", params);
    };
    if rule.delay_ms > 0 {
        tokio::time::sleep(Duration::from_millis(rule.delay_ms)).await;
    }
    if rule.action == InterceptAction::Abort {
        params["errorReason"] = json!("Aborted");
        return ("Fetch.failRequest", params);
    }
    let status = event["responseStatusCode"].as_u64().unwrap_or(200) as u16;
    let mut headers: Vec<(String, String)> = event["responseHeaders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|h| {
            Some((
                h["name"].as_str()?.to_owned(),
                h["value"].as_str()?.to_owned(),
            ))
        })
        .collect();
    if rule.action == InterceptAction::Continue
        || (rule.body.is_empty() && rule.replace_body.is_none() && rule.patch_json.is_none())
    {
        if rule.status_override.is_some() || !rule.extra_headers.is_empty() {
            merge_headers(&mut headers, &rule.extra_headers);
            params["responseCode"] = json!(rule.status_override.unwrap_or(status));
            params["responseHeaders"] = header_values(&headers);
        }
        return ("Fetch.continueResponse", params);
    }
    let body = if rule.patch_json.is_some() {
        let Ok(res) = cdp
            .send(
                Some(sid),
                "Fetch.getResponseBody",
                json!({"requestId":request_id}),
            )
            .await
        else {
            return ("Fetch.continueResponse", params);
        };
        let raw = res["body"].as_str().unwrap_or("");
        if res["base64Encoded"].as_bool() == Some(true) {
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(raw) else {
                return ("Fetch.continueResponse", params);
            };
            bytes
        } else {
            raw.as_bytes().to_vec()
        }
    } else {
        Vec::new()
    };
    headers.retain(|(name, _)| {
        !name.eq_ignore_ascii_case("content-encoding")
            && !name.eq_ignore_ascii_case("transfer-encoding")
    });
    let mutated = RouteInterceptor::apply_response_mutation(&rule, status, headers, body);
    params["responseCode"] = json!(mutated.status);
    params["responseHeaders"] = header_values(&mutated.headers);
    params["body"] = json!(base64::engine::general_purpose::STANDARD.encode(&mutated.body));
    ("Fetch.fulfillRequest", params)
}

fn merge_headers(headers: &mut Vec<(String, String)>, extras: &[(String, String)]) {
    for (k, v) in extras {
        headers.retain(|(name, _)| !name.eq_ignore_ascii_case(k));
        headers.push((k.clone(), v.clone()));
    }
}

fn header_values(headers: &[(String, String)]) -> Value {
    json!(
        headers
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect::<Vec<_>>()
    )
}
