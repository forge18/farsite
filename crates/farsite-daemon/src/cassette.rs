//! Process-local cassette recording and replay orchestration.

use crate::engine_tab::EngineTab;
use crate::session_state::Session;
use base64::Engine as _;
use farsite_net::cassette::{
    Cassette, CassetteEntry, extract_graphql_signature, scrub_cassette_headers,
};
use farsite_proto::{CassetteOp, DiagnosticCode, EngineKind, IpcResponse};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

#[derive(Debug, Clone, Default)]
struct CassetteSessionState {
    recording_path: Option<String>,
    start_cursor: u64,
    replay_path: Option<String>,
    strict: bool,
    rules: usize,
}

static SESSIONS: OnceLock<Mutex<HashMap<String, CassetteSessionState>>> = OnceLock::new();

pub async fn dispatch_cassette(
    session: &mut Session,
    engine: EngineKind,
    op: &CassetteOp,
) -> IpcResponse {
    match op {
        CassetteOp::Record { path } => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let start_cursor = tab
                .network_event_records()
                .await
                .into_iter()
                .map(|e| e.0)
                .max()
                .unwrap_or(0);
            let path = farsite_proto::format_display_path(&farsite_proto::normalize_os_path(path));
            state().lock().unwrap_or_else(|e| e.into_inner()).insert(
                session.id.clone(),
                CassetteSessionState {
                    recording_path: Some(path.clone()),
                    start_cursor,
                    ..Default::default()
                },
            );
            IpcResponse::Json {
                value: json!({"recording":true,"path":path,"start_cursor":start_cursor}),
            }
        }
        CassetteOp::Stop => {
            let recording = state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&session.id)
                .cloned();
            let Some(recording) = recording.filter(|s| s.recording_path.is_some()) else {
                return error("no cassette recording is active");
            };
            let path = recording.recording_path.unwrap_or_default();
            let norm = farsite_proto::normalize_os_path(&path);
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            let events: Vec<Value> = tab
                .network_history_json(false)
                .await
                .into_iter()
                .filter(|e| {
                    e["id"]
                        .as_u64()
                        .is_some_and(|id| id > recording.start_cursor)
                })
                .collect();
            let mut entries = Vec::new();
            for event in events {
                let Some(url) = event["url"].as_str() else {
                    continue;
                };
                let id = event["id"].as_u64().unwrap_or(0);
                let body = tab.response_body(id).await.unwrap_or_default();
                let (graphql_op, graphql_vars_canonical) =
                    extract_graphql_signature(event["request_body"].as_str())
                        .map_or((None, None), |(op, vars)| (Some(op), Some(vars)));
                let headers: Vec<(String, String)> =
                    serde_json::from_value(event["response_headers"].clone()).unwrap_or_default();
                let request_headers: Vec<(String, String)> =
                    serde_json::from_value(event["request_headers"].clone()).unwrap_or_default();
                entries.push(CassetteEntry {
                    method: event["method"].as_str().unwrap_or("GET").to_owned(),
                    url: url.to_owned(),
                    graphql_op,
                    graphql_vars_canonical,
                    status: event["status"].as_u64().unwrap_or(200) as u16,
                    headers: scrub_cassette_headers(&headers),
                    request_headers: scrub_cassette_headers(&request_headers),
                    body_base64: base64::engine::general_purpose::STANDARD.encode(body.as_bytes()),
                    mime_type: event["mime_type"].as_str().map(ToOwned::to_owned),
                });
            }
            let graphql_entries = entries.iter().filter(|e| e.graphql_op.is_some()).count();
            let cassette = Cassette {
                version: 1,
                entries,
            };
            let bytes = match serde_json::to_vec_pretty(&cassette) {
                Ok(b) => b,
                Err(e) => return error(&e.to_string()),
            };
            if let Some(parent) = norm.parent().filter(|p| !p.as_os_str().is_empty())
                && let Err(e) = crate::crypto::create_owner_only_dir(parent)
            {
                return error(&e.to_string());
            }
            if let Err(e) = crate::crypto::write_owner_only_file(&norm, &bytes, false) {
                return error(&e.to_string());
            }
            state().lock().unwrap_or_else(|e| e.into_inner()).remove(&session.id);
            IpcResponse::Json {
                value: json!({"recorded":true,"path":path,"entries":cassette.entries.len(),"graphql_entries":graphql_entries}),
            }
        }
        CassetteOp::Replay { path, strict } => {
            let norm = farsite_proto::normalize_os_path(path);
            let cassette: Cassette = match std::fs::read(&norm)
                .and_then(|b| serde_json::from_slice(&b).map_err(std::io::Error::other))
            {
                Ok(c) => c,
                Err(e) => return error(&format!("failed to read cassette: {e}")),
            };
            let mut rules = cassette.to_mock_rules();
            for rule in &mut rules {
                rule.strict_unmatched_abort = *strict;
            }
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(t) => t,
                Err(d) => return IpcResponse::Error { diagnostic: d },
            };
            for rule in rules.iter().cloned() {
                if let Err(d) = tab.add_mock(rule).await {
                    return IpcResponse::Error { diagnostic: d };
                }
            }
            for rule in rules.iter().cloned() {
                session.net.add_mock(rule);
            }
            session.net.set_offline(*strict);
            let count = rules.len();
            let path = farsite_proto::format_display_path(&norm);
            state().lock().unwrap_or_else(|e| e.into_inner()).insert(
                session.id.clone(),
                CassetteSessionState {
                    replay_path: Some(path.clone()),
                    strict: *strict,
                    rules: count,
                    ..Default::default()
                },
            );
            IpcResponse::Json {
                value: json!({"replaying":true,"path":path,"rules":count,"strict":strict}),
            }
        }
        CassetteOp::Status => {
            let net = session.net.clone();
            let mut unmatched_requests = net.unmatched_requests();
            if let Ok(tab) = EngineTab::from_session(session, engine) {
                unmatched_requests.extend(tab.unmatched_requests().await);
            }
            let current = state()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(&session.id)
                .cloned()
                .unwrap_or_default();
            IpcResponse::Json {
                value: json!({"recording":current.recording_path.is_some(),"replaying":current.replay_path.is_some(),"path":current.recording_path.or(current.replay_path),"rules":current.rules,"strict":current.strict,"unmatched_requests":unmatched_requests}),
            }
        }
    }
}

fn state() -> &'static Mutex<HashMap<String, CassetteSessionState>> {
    SESSIONS.get_or_init(|| Mutex::new(HashMap::new()))
}
fn error(message: &str) -> IpcResponse {
    IpcResponse::Error {
        diagnostic: farsite_proto::ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: message.to_owned(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        },
    }
}
