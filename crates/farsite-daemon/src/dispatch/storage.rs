//! Unified cross-engine cookies, local/session storage, storage-state save, and clipboard.

use super::{diag, engine_label};
use crate::engine_tab::EngineTab;
use crate::session_state::Session;
use farsite_proto::{
    ClipboardOp, DiagnosticCode, EngineKind, IpcResponse, RequestOptions, StorageOp, StorageScope,
};
use farsite_semantic::SemanticOptions;
use serde_json::json;
use std::time::Duration;

pub(super) async fn dispatch_storage_state_save(
    session: &mut Session,
    engine: EngineKind,
    path: &str,
    encrypt: bool,
) -> IpcResponse {
    let eng = engine_label(engine);
    let mut tab = match EngineTab::from_session(session, engine) {
        Ok(t) => t,
        Err(d) => return IpcResponse::Error { diagnostic: d },
    };
    let state = match tab.export_storage_state_json().await {
        Ok(v) => v,
        Err(d) => return IpcResponse::Error { diagnostic: d },
    };
    let norm = farsite_proto::normalize_os_path(path);
    let written = (|| -> std::io::Result<()> {
        if let Some(parent) = norm.parent().filter(|p| !p.as_os_str().is_empty()) {
            crate::crypto::create_owner_only_dir(parent)?;
        }
        let bytes = if encrypt {
            let plain = serde_json::to_string_pretty(&state).map_err(std::io::Error::other)?;
            crate::vault::encrypt_storage_state(&plain).map_err(std::io::Error::other)?.into_bytes()
        } else {
            serde_json::to_vec_pretty(&state).map_err(std::io::Error::other)?
        };
        crate::crypto::write_owner_only_file(&norm, &bytes, false)
    })();
    match written {
        Ok(()) => IpcResponse::Json {
            value: json!({
                "path": farsite_proto::format_display_path(&norm),
                "engine": eng,
                "saved": true,
                "encrypted": encrypt,
            }),
        },
        Err(e) => IpcResponse::Error {
            diagnostic: diag(
                DiagnosticCode::Detached,
                format!("failed to write storage state: {e}"),
            ),
        },
    }
}

pub(super) async fn dispatch_storage(
    session: &mut Session,
    engine: EngineKind,
    scope: StorageScope,
    op: &StorageOp,
    options: &RequestOptions,
) -> IpcResponse {
    if matches!(
        op,
        StorageOp::Set { .. }
            | StorageOp::SetPartitioned { .. }
            | StorageOp::Delete { .. }
            | StorageOp::Clear
            | StorageOp::IndexedDb {
                operation: farsite_proto::IndexedDbOp::Put { .. }
                    | farsite_proto::IndexedDbOp::DeleteKey { .. }
            }
    ) && let Some(diagnostic) =
        crate::guardrails::check_command_guardrail(options, "storage mutation")
    {
        return IpcResponse::Error { diagnostic };
    }
    match EngineTab::from_session(session, engine) {
        Ok(mut tab) => tab
            .storage_op(scope, op)
            .await
            .unwrap_or_else(|d| IpcResponse::Error { diagnostic: d }),
        Err(d) => IpcResponse::Error { diagnostic: d },
    }
}

pub(super) async fn dispatch_clipboard(
    session: &mut Session,
    engine: EngineKind,
    op: &ClipboardOp,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
) -> IpcResponse {
    match op {
        ClipboardOp::Read => {
            if session.total_tab_count() > 0 {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(tab) => tab,
                    Err(diagnostic) => return IpcResponse::Error { diagnostic },
                };
                session.clipboard = match tab
                    .eval_js("String(globalThis.__farsiteClipboard || '')", None, settle_timeout)
                    .await
                {
                    Ok(value) => value,
                    Err(diagnostic) => return IpcResponse::Error { diagnostic },
                };
            }
            IpcResponse::Json {
                value: json!({
                    "session": session.id,
                    "isolated": true,
                    "text": session.clipboard,
                }),
            }
        }
        ClipboardOp::Write { text } => {
            if session.total_tab_count() > 0 {
                let mut tab = match EngineTab::from_session(session, engine) {
                    Ok(tab) => tab,
                    Err(diagnostic) => return IpcResponse::Error { diagnostic },
                };
                let enc = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
                if let Err(diagnostic) = tab
                    .eval_js(
                        &format!("globalThis.__farsiteClipboard = {enc};"),
                        None,
                        settle_timeout,
                    )
                    .await
                {
                    return IpcResponse::Error { diagnostic };
                }
            }
            session.clipboard = text.clone();
            IpcResponse::Json {
                value: json!({
                    "session": session.id,
                    "isolated": true,
                    "written_bytes": text.len(),
                    "text": text,
                }),
            }
        }
        ClipboardOp::Copy => {
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            let copied = match tab.eval_js(
                    "globalThis.__farsiteClipboardCopy()",
                    None,
                    settle_timeout,
                )
                .await
            {
                Ok(value) => value,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            session.clipboard = copied.clone();
            IpcResponse::Json {
                value: json!({
                    "session": session.id,
                    "isolated": true,
                    "text": copied,
                    "copied": copied,
                }),
            }
        }
        ClipboardOp::Paste => {
            let enc = serde_json::to_string(&session.clipboard).unwrap_or_else(|_| "\"\"".into());
            let mut tab = match EngineTab::from_session(session, engine) {
                Ok(tab) => tab,
                Err(diagnostic) => return IpcResponse::Error { diagnostic },
            };
            if let Err(diagnostic) = tab
                .eval_js(
                    &format!(
                        "globalThis.__farsiteClipboard = {enc}; globalThis.__farsiteClipboardPaste();"
                    ),
                    None,
                    settle_timeout,
                )
                .await
            {
                return IpcResponse::Error { diagnostic };
            }
            if let Err(diagnostic) = tab.settle(settle_timeout).await {
                return IpcResponse::Error { diagnostic };
            }
            if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
                return IpcResponse::Error { diagnostic };
            }
            IpcResponse::Json {
                value: json!({
                    "session": session.id,
                    "isolated": true,
                    "pasted": session.clipboard,
                }),
            }
        }
    }
}
