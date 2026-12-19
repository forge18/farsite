//! Unified cross-engine cookies, local/session storage, storage-state save, and clipboard.

use super::{diag, engine_label};
use crate::engine_tab::EngineTab;
use crate::session_state::Session;
use farsite_proto::{
    ClipboardOp, DiagnosticCode, EngineKind, IpcResponse, StorageOp, StorageScope,
};
use farsite_semantic::SemanticOptions;
use serde_json::json;
use std::time::Duration;

pub(super) async fn dispatch_storage_state_save(
    session: &mut Session,
    engine: EngineKind,
    path: &str,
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
    if let Some(parent) = norm.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(&norm, serde_json::to_string_pretty(&state).unwrap_or_default()) {
        Ok(()) => IpcResponse::Json {
            value: json!({
                "path": farsite_proto::format_display_path(&norm),
                "engine": eng,
                "saved": true,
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
) -> IpcResponse {
    // Allow Native session-scoped cookie/storage mutations even before `open`.
    let has_tab = match engine {
        EngineKind::Chrome => session.active_chrome_tab.is_some(),
        EngineKind::Firefox => session.active_firefox_tab.is_some(),
        EngineKind::Webkit => session.active_webkit_tab.is_some(),
        EngineKind::Native | EngineKind::Auto => session.active_tab.is_some(),
    };
    if !has_tab && matches!(engine, EngineKind::Native | EngineKind::Auto) {
        return crate::engine_tab::native_storage_op(
            scope,
            op,
            None,
            &mut session.partitioned_cookies,
            &mut session.local_storage,
            &mut session.session_storage,
        );
    }
    let mut cookies = std::mem::take(&mut session.partitioned_cookies);
    let mut local = std::mem::take(&mut session.local_storage);
    let mut sess = std::mem::take(&mut session.session_storage);
    let res = match EngineTab::from_session(session, engine) {
        Ok(mut tab) => tab
            .storage_op(scope, op, &mut cookies, &mut local, &mut sess)
            .await
            .unwrap_or_else(|d| IpcResponse::Error { diagnostic: d }),
        Err(d) => IpcResponse::Error { diagnostic: d },
    };
    session.partitioned_cookies = cookies;
    session.local_storage = local;
    session.session_storage = sess;
    res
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
            if let Ok(mut tab) = EngineTab::from_session(session, engine)
                && let Ok(val) = tab
                    .eval_js(
                        "String(globalThis.__farsiteClipboard || '')",
                        None,
                        settle_timeout,
                    )
                    .await
                && !val.is_empty()
            {
                session.clipboard = val;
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
            session.clipboard = text.clone();
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                let enc = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
                let _ = tab
                    .eval_js(
                        &format!("globalThis.__farsiteClipboard = {enc};"),
                        None,
                        settle_timeout,
                    )
                    .await;
            }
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
            let copied = if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                tab.eval_js(
                    "globalThis.__farsiteClipboardCopy ? globalThis.__farsiteClipboardCopy() : String(window.getSelection ? window.getSelection() : '')",
                    None,
                    settle_timeout,
                )
                .await
                .unwrap_or_default()
            } else {
                String::new()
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
            if let Ok(mut tab) = EngineTab::from_session(session, engine) {
                let _ = tab
                    .eval_js(
                        &format!(
                            "globalThis.__farsiteClipboard = {enc}; globalThis.__farsiteClipboardPaste && globalThis.__farsiteClipboardPaste();"
                        ),
                        None,
                        settle_timeout,
                    )
                    .await;
                let _ = tab.settle(settle_timeout).await;
                tab.refresh_snapshot(sem_opts).await;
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
