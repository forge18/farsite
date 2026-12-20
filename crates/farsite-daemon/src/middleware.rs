//! Daemon middleware for inline capture/listen, cross-engine trace recording (`EngineTab`),
//! and frame-origin-aware Vault secret resolution.

use crate::capture::{FilmstripSchedule, encode_inline_capture};
use crate::engine_tab::EngineTab;
use crate::listen::{clamp_listen_duration_ms, finalize_listen_payload};
use crate::session_state::Session;
use crate::trace_bundle::{TraceBundle, inspect_trace_file};
use crate::vault::{
    VaultResolveError, default_vault_path, normalize_vault_origin, vault_delete,
    vault_generate_totp_for_origin, vault_list, vault_resolve_secret_for_origin,
    vault_set_totp_with_origin, vault_set_with_origin,
};
use farsite_paint::{RenderedFrame};
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, EngineKind, InlineCaptureOptions, IpcCommand,
    IpcRequest, IpcResponse, ListenOptions, PageSnapshot, SnapshotRef, TraceOp, VaultOp,
};
use std::time::{Duration, Instant};

fn diag_err(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

pub async fn capture_active_frame(
    session: &mut Session,
    preferred_engine: EngineKind,
) -> Option<RenderedFrame> {
    let mut tab = EngineTab::from_active_session(session, preferred_engine)?;
    tab.capture_inline_frame().await.ok()
}

pub async fn run_inline_capture(
    session: &mut Session,
    preferred_engine: EngineKind,
    pre_frame: Option<RenderedFrame>,
    cap: &InlineCaptureOptions,
) -> Result<serde_json::Value, String> {
    let mut tab = EngineTab::from_active_session(session, preferred_engine)
        .ok_or_else(|| "no active tab for inline capture".to_string())?;
    let active_engine = tab.engine_name();

    let frames = if cap.filmstrip {
        let schedule =
            FilmstripSchedule::from_params(cap.start, cap.duration_ms, cap.interval_ms);
        let started = Instant::now();
        let has_pre = pre_frame.is_some();
        let mut captured = Vec::new();
        if let Some(pre) = pre_frame {
            captured.push((0, pre));
        }
        if schedule.delay_ms > 0 {
            tokio::time::sleep(Duration::from_millis(schedule.delay_ms)).await;
        }
        let mut prev_offset = 0u64;
        for (idx, offset) in schedule.sample_offsets_ms(has_pre).into_iter().enumerate() {
            if idx > 0 {
                let delta = offset.saturating_sub(prev_offset);
                if delta > 0 {
                    tokio::time::sleep(Duration::from_millis(delta)).await;
                }
            }
            prev_offset = offset;
            let frame = tab.capture_inline_frame().await?;
            let ts = if has_pre {
                started.elapsed().as_millis().max(1) as u64
            } else {
                schedule.delay_ms.saturating_add(offset)
            };
            captured.push((ts, frame));
        }
        captured
    } else {
        vec![(0, tab.capture_inline_frame().await?)]
    };

    encode_inline_capture(active_engine, frames, cap)
}

pub async fn start_active_listen(
    session: &mut Session,
    preferred_engine: EngineKind,
    preserve_cursors: bool,
) {
    let js = format!(
        "globalThis.__farsiteListenStart && globalThis.__farsiteListenStart({})",
        preserve_cursors
    );
    if let Some(mut tab) = EngineTab::from_active_session(session, preferred_engine) {
        let _ = tab.eval_js(&js, None, Duration::from_millis(500)).await;
    }
}

pub async fn collect_active_listen(
    session: &mut Session,
    preferred_engine: EngineKind,
    opts: &ListenOptions,
) -> Result<serde_json::Value, String> {
    let duration_ms = clamp_listen_duration_ms(opts.duration_ms);
    let mut tab = EngineTab::from_active_session(session, preferred_engine)
        .ok_or_else(|| "no active tab to listen to".to_string())?;
    let active_engine = tab.engine_name();

    let mut remaining = duration_ms;
    while remaining > 0 {
        let step = remaining.min(50);
        tokio::time::sleep(Duration::from_millis(step)).await;
        remaining -= step;
    }
    let raw = tab
        .eval_js(
            "globalThis.__farsiteListenCollect ? globalThis.__farsiteListenCollect(false) : '{}'",
            None,
            Duration::from_millis(500),
        )
        .await
        .map_err(|d| d.message)?;
    finalize_listen_payload(active_engine, duration_ms, &raw, opts)
}

/// Record a trace step uniformly across all 4 engines via [`EngineTab`].
pub fn record_trace_step(
    session: &mut Session,
    preferred_engine: EngineKind,
    command: String,
    duration_ms: u64,
    resp: &IpcResponse,
) {
    if session.trace_recording.is_none() {
        return;
    }
    let active_url =
        EngineTab::from_active_session(session, preferred_engine).map(|t| t.url());
    let (ok, summary, error) = match resp {
        IpcResponse::Error { diagnostic } => (
            false,
            None,
            Some(format!("{:?}: {}", diagnostic.code, diagnostic.message)),
        ),
        IpcResponse::Diff { diff, diagnostic } => (
            diagnostic.is_none(),
            Some(format!(
                "+{} ~{} -{}",
                diff.added.len(),
                diff.updated.len(),
                diff.removed.len()
            )),
            diagnostic.as_ref().map(|d| d.message.clone()),
        ),
        IpcResponse::Map(map) => (
            true,
            Some(format!("url={} regions={}", map.url, map.regions.len())),
            None,
        ),
        IpcResponse::Json { value } => {
            let passed = value.get("passed").and_then(|v| v.as_bool());
            if passed == Some(false) {
                (
                    false,
                    None,
                    value
                        .get("detail")
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string),
                )
            } else {
                (true, None, None)
            }
        }
        _ => (true, None, None),
    };
    if let Some(rec) = session.trace_recording.as_mut() {
        rec.push(command, duration_ms, ok, active_url, summary, error);
    }
}

pub async fn stop_trace_session(
    session: &mut Session,
    session_id: &str,
    out: &str,
) -> IpcResponse {
    let norm = farsite_proto::normalize_os_path(out);
    let Some(recorder) = session.trace_recording.take() else {
        return IpcResponse::Error {
            diagnostic: diag_err(
                DiagnosticCode::Detached,
                "trace recording is not active; run `farsite trace start` first",
            ),
        };
    };
    let mut failed_requests: Vec<String> = session.net.filter_map_history(|e| {
        (e.failed || e.status >= 400)
            .then(|| format!("{} {} -> {}", e.method, e.final_url, e.status))
    });
    let mut js_errors = Vec::new();

    for engine in [
        EngineKind::Chrome,
        EngineKind::Firefox,
        EngineKind::Webkit,
    ] {
        if let Ok(mut tab) = EngineTab::from_session(session, engine) {
            let diag = tab.diagnostics().await;
            if let Some(arr) = diag["js_errors"].as_array() {
                for e in arr {
                    if let Some(msg) = e.as_str() {
                        js_errors.push(msg.to_string());
                    }
                }
            }
            {
                for entry in tab.network_history_json(true).await {
                    let m = entry["method"].as_str().unwrap_or("GET");
                    let u = entry["url"].as_str().unwrap_or("");
                    let st = entry["status"].as_u64().unwrap_or(0);
                    failed_requests.push(format!("{m} {u} -> {st}"));
                }
            }
        }
    }
    let bundle = TraceBundle {
        version: 1,
        session: session_id.to_string(),
        steps: recorder.steps,
        failed_requests,
        js_errors,
    };
    if let Some(parent) = norm.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    match std::fs::write(
        &norm,
        serde_json::to_string_pretty(&bundle).unwrap_or_default(),
    ) {
        Ok(()) => IpcResponse::Json {
            value: serde_json::json!({
                "tracing": false,
                "out": farsite_proto::format_display_path(&norm),
                "steps": bundle.steps.len(),
                "failed_requests": bundle.failed_requests.len(),
                "js_errors": bundle.js_errors.len(),
            }),
        },
        Err(e) => IpcResponse::Error {
            diagnostic: diag_err(
                DiagnosticCode::Detached,
                format!("failed to write trace bundle: {e}"),
            ),
        },
    }
}

pub fn inspect_trace_op(op: &TraceOp) -> Option<IpcResponse> {
    if let TraceOp::Inspect {
        path,
        failures_only,
    } = op
    {
        return Some(
            match inspect_trace_file(farsite_proto::normalize_os_path(path).as_path(), *failures_only)
            {
                Ok(value) => IpcResponse::Json { value },
                Err(d) => IpcResponse::Error { diagnostic: d },
            },
        );
    }
    None
}

/// Resolve the exact owning frame URL for a `target` ref inside a [`PageSnapshot`],
/// failing closed (`None`) if a child frame's URL cannot be verified.
pub fn resolve_target_frame_url(
    snap: &PageSnapshot,
    target: SnapshotRef,
    frame_override: Option<u64>,
) -> Option<String> {
    let target_frame_id = farsite_runtime::split_frame_node_id(target.node_id).0;
    let node = snap.nodes.iter().find(|node| node.id == target.node_id)?;
    if node.frame_id != target_frame_id {
        return None;
    }
    if !target.matches_snapshot(snap)
        || frame_override.is_some_and(|frame| frame != target_frame_id)
    {
        return None;
    }
    if target_frame_id == 0 {
        return (!snap.url.is_empty()).then(|| snap.url.clone());
    }
    snap.frames
        .iter()
        .find(|f| f.frame_id == target_frame_id)
        .map(|f| f.url.clone())
        .filter(|u| !u.is_empty())
}

pub enum VaultDispatchAction {
    Immediate(Box<IpcResponse>),
    ExecuteFill {
        fill_req: Box<IpcRequest>,
        success_payload: serde_json::Value,
    },
}

fn immediate(resp: IpcResponse) -> VaultDispatchAction {
    VaultDispatchAction::Immediate(Box::new(resp))
}

/// Handle `VaultOp` commands, enforcing frame-aware origin binding on `Fill`/`FillTotp`.
pub fn prepare_vault_action(
    session: Option<&mut Session>,
    req: &IpcRequest,
    op: &VaultOp,
) -> VaultDispatchAction {
    let vp = default_vault_path();
    let frame_override = req
        .options
        .frame
        .or_else(|| session.as_ref().and_then(|s| s.active_frame));
    match op {
        VaultOp::Set {
            name,
            value,
            origin,
        } => match vault_set_with_origin(&vp, name, value, origin.as_deref()) {
            Ok(()) => {
                let bound = origin
                    .as_deref()
                    .and_then(|o| normalize_vault_origin(o).ok());
                immediate(IpcResponse::Json {
                    value: serde_json::json!({
                        "vault": "set",
                        "name": name,
                        "origin": bound,
                    }),
                })
            }
            Err(e) => immediate(IpcResponse::Error {
                diagnostic: diag_err(DiagnosticCode::Detached, e),
            }),
        },
        VaultOp::List => match vault_list(&vp) {
            Ok(names) => immediate(IpcResponse::Json {
                value: serde_json::json!({ "count": names.len(), "names": names }),
            }),
            Err(e) => immediate(IpcResponse::Error {
                diagnostic: diag_err(DiagnosticCode::Detached, e),
            }),
        },
        VaultOp::Delete { name } => match vault_delete(&vp, name) {
            Ok(deleted) => immediate(IpcResponse::Json {
                value: serde_json::json!({ "name": name, "deleted": deleted }),
            }),
            Err(e) => immediate(IpcResponse::Error {
                diagnostic: diag_err(DiagnosticCode::Detached, e),
            }),
        },
        VaultOp::SetTotp {
            name,
            secret,
            digits,
            period,
            origin,
        } => match vault_set_totp_with_origin(
            &vp,
            name,
            secret,
            *digits,
            *period,
            origin.as_deref(),
        ) {
            Ok(()) => {
                let bound = origin
                    .as_deref()
                    .and_then(|o| normalize_vault_origin(o).ok());
                immediate(IpcResponse::Json {
                    value: serde_json::json!({
                        "vault": "set_totp",
                        "name": name,
                        "digits": digits,
                        "period": period,
                        "origin": bound,
                    }),
                })
            }
            Err(e) => immediate(IpcResponse::Error {
                diagnostic: diag_err(DiagnosticCode::Detached, e),
            }),
        },
        VaultOp::Fill { name, target } => {
            if req.options.dry_run {
                return immediate(IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        format!("DRY_RUN: would fill vault secret '{name}' into {target}"),
                    ),
                });
            }
            let target_url = session
                .and_then(|s| EngineTab::from_session(s, req.options.engine).ok())
                .and_then(|t| resolve_target_frame_url(&t.snapshot(), *target, frame_override));
            let Some(target_url) = target_url else {
                return immediate(IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        "vault target frame cannot be verified",
                    ),
                });
            };
            let secret = match vault_resolve_secret_for_origin(&vp, name, Some(&target_url)) {
                Ok(s) => s,
                Err(VaultResolveError::OriginMismatch(msg)) => {
                    return immediate(IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::BlockedByGuardrail, msg),
                    });
                }
                Err(VaultResolveError::Other(e)) => {
                    return immediate(IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e),
                    });
                }
            };
            let mut fill_req = req.clone();
            fill_req.options.capture = None;
            fill_req.options.listen = None;
            fill_req.command = IpcCommand::Act {
                target: *target,
                action: ActionOp::Type {
                    text: secret,
                    clear: true,
                },
                adaptive_key: None,
            };
            VaultDispatchAction::ExecuteFill {
                fill_req: Box::new(fill_req),
                success_payload: serde_json::json!({
                    "filled": true,
                    "vault_name": name,
                    "target": target,
                }),
            }
        }
        VaultOp::FillTotp { name, target } => {
            if req.options.dry_run {
                return immediate(IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        format!("DRY_RUN: would fill TOTP code for vault entry '{name}' into {target}"),
                    ),
                });
            }
            let target_url = session
                .and_then(|s| EngineTab::from_session(s, req.options.engine).ok())
                .and_then(|t| resolve_target_frame_url(&t.snapshot(), *target, frame_override));
            let Some(target_url) = target_url else {
                return immediate(IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        "vault target frame cannot be verified",
                    ),
                });
            };
            let totp = match vault_generate_totp_for_origin(&vp, name, Some(&target_url)) {
                Ok(t) => t,
                Err(VaultResolveError::OriginMismatch(msg)) => {
                    return immediate(IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::BlockedByGuardrail, msg),
                    });
                }
                Err(VaultResolveError::Other(e)) => {
                    return immediate(IpcResponse::Error {
                        diagnostic: diag_err(DiagnosticCode::Detached, e),
                    });
                }
            };
            let mut fill_req = req.clone();
            fill_req.options.capture = None;
            fill_req.options.listen = None;
            fill_req.command = IpcCommand::Act {
                target: *target,
                action: ActionOp::Type {
                    text: totp.code,
                    clear: true,
                },
                adaptive_key: None,
            };
            VaultDispatchAction::ExecuteFill {
                fill_req: Box::new(fill_req),
                success_payload: serde_json::json!({
                    "filled": true,
                    "vault_name": name,
                    "target": target,
                    "digits": totp.digits,
                    "period": totp.period,
                    "remaining_seconds": totp.remaining_seconds,
                }),
            }
        }
    }
}

/// Convert the inner `Act` response from `VaultOp::Fill`/`FillTotp`, preserving both
/// hard errors AND `--expect` guardrail diagnostics without echoing any secret text.
pub fn finalize_vault_fill_response(
    inner: IpcResponse,
    success_payload: serde_json::Value,
) -> IpcResponse {
    match inner {
        IpcResponse::Error { diagnostic } => IpcResponse::Error { diagnostic },
        IpcResponse::Diff {
            diagnostic: Some(diagnostic),
            ..
        } => IpcResponse::Error { diagnostic },
        _ => IpcResponse::Json {
            value: success_payload,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{FrameInfo, RawNode};

    #[test]
    fn resolve_target_frame_url_tracks_cross_origin_iframes_and_fails_closed() {
        let child_id = farsite_runtime::FRAME_ID_STRIDE + 5;
        let mut snap = PageSnapshot {
            url: "https://app.example.com/login".into(),
            title: "Login".into(),
            generation: 1, tab_id: 0, doc_epoch: 0,
            engine: EngineKind::Chrome,
            viewport: (1280, 720),
            frames: vec![FrameInfo {
                frame_id: 1,
                parent_frame_id: Some(0),
                url: "https://evil.attacker.com/phish".into(),
                offset_x: 0.0,
                offset_y: 0.0,
            }],
            nodes: vec![RawNode {
                id: child_id, parent_id: None, frame_id: 1, tag: "input".into(),
                role: "textbox".into(), name: None, value: None, attrs: vec![], text: String::new(),
                states: vec![], rect: None, occluded_by: None, listeners: vec![],
                opacity: 1.0, offscreen: false, untrusted_content: false,
            aria_level: None, aria_controls: None, aria_owns: None, aria_activedescendant: None,
            aria_describedby: None, aria_errormessage: None, is_modal_top_layer: false,
            is_popover_open: false, is_content_editable: false,
            }],
            dirty_ids: vec![], removed_refs: vec![], active_dialog: None,
        };
        let mut main = snap.nodes[0].clone();
        main.id = 2;
        main.frame_id = 0;
        snap.nodes.push(main);
        assert_eq!(resolve_target_frame_url(&snap, SnapshotRef::new(1, 2), None).as_deref(), Some("https://app.example.com/login"));
        assert_eq!(resolve_target_frame_url(&snap, SnapshotRef::new(1, child_id), None).as_deref(), Some("https://evil.attacker.com/phish"));
        assert_eq!(resolve_target_frame_url(&snap, SnapshotRef::new(1, 2 * farsite_runtime::FRAME_ID_STRIDE + 1), None), None);
    }
}
