//! Daemon middleware for inline capture/listen, cross-engine trace recording (`EngineTab`),
//! and frame-origin-aware Vault secret resolution.

use crate::capture::{FilmstripSchedule, encode_inline_capture};
use crate::engine_tab::EngineTab;
use crate::listen::{clamp_listen_duration_ms, finalize_listen_payload};
use crate::session_state::Session;
use crate::trace_bundle::{inspect_trace_file, save_trace_recording};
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
    let mut tab = EngineTab::from_session(session, preferred_engine).ok()?;
    tab.capture_inline_frame().await.ok()
}

pub(crate) async fn capture_active_annotated_frame(
    session: &mut Session,
    engine: EngineKind,
    annotate: bool,
) -> Option<RenderedFrame> {
    let mut tab = EngineTab::from_session(session, engine).ok()?;
    tab.capture_inline_annotated_frame(annotate).await.ok()
}

fn inline_tab(
    session: &mut Session,
    engine: EngineKind,
    tab_id: Option<u64>,
) -> Result<EngineTab<'_>, String> {
    let Some(tab_id) = tab_id else {
        return EngineTab::from_session(session, engine).map_err(|d| d.message);
    };
    match engine {
        EngineKind::Chrome => session.chrome_tabs.get_mut(&tab_id).map(EngineTab::Chrome),
        EngineKind::Firefox => session.firefox_tabs.get_mut(&tab_id).map(EngineTab::Firefox),
        EngineKind::Webkit => session.webkit_tabs.get_mut(&tab_id).map(EngineTab::WebKit),
    }.ok_or_else(|| format!("inline capture/listen tab {tab_id} is no longer available"))
}

pub async fn run_inline_capture(
    session: &mut Session,
    preferred_engine: EngineKind,
    pre_frame: Option<RenderedFrame>,
    cap: &InlineCaptureOptions,
) -> Result<serde_json::Value, String> {
    run_inline_capture_on_tab(session, preferred_engine, None, pre_frame, cap).await
}

pub(crate) async fn run_inline_capture_on_tab(
    session: &mut Session,
    preferred_engine: EngineKind,
    tab_id: Option<u64>,
    pre_frame: Option<RenderedFrame>,
    cap: &InlineCaptureOptions,
) -> Result<serde_json::Value, String> {
    let mut tab = inline_tab(session, preferred_engine, tab_id)?;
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
            let frame = tab.capture_inline_annotated_frame(cap.annotate).await?;
            let ts = if has_pre {
                started.elapsed().as_millis().max(1) as u64
            } else {
                schedule.delay_ms.saturating_add(offset)
            };
            captured.push((ts, frame));
        }
        captured
    } else {
        vec![(0, tab.capture_inline_annotated_frame(cap.annotate).await?)]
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
    if let Ok(mut tab) = EngineTab::from_session(session, preferred_engine) {
        let _ = tab.eval_js(&js, None, Duration::from_millis(500)).await;
    }
}

pub async fn collect_active_listen(
    session: &mut Session,
    preferred_engine: EngineKind,
    opts: &ListenOptions,
) -> Result<serde_json::Value, String> {
    collect_listen_on_tab(session, preferred_engine, None, opts).await
}

pub(crate) async fn collect_listen_on_tab(
    session: &mut Session,
    preferred_engine: EngineKind,
    tab_id: Option<u64>,
    opts: &ListenOptions,
) -> Result<serde_json::Value, String> {
    let duration_ms = clamp_listen_duration_ms(opts.duration_ms);
    let mut tab = inline_tab(session, preferred_engine, tab_id)?;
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
        EngineTab::from_session(session, preferred_engine).ok().map(|t| t.url());
    let (summary, error) = match resp {
        IpcResponse::Error { diagnostic } => (
            None,
            Some(format!("{:?}: {}", diagnostic.code, diagnostic.message)),
        ),
        IpcResponse::Diff { diff, diagnostic } => (
            Some(format!(
                "+{} ~{} -{}",
                diff.added.len(),
                diff.updated.len(),
                diff.removed.len()
            )),
            diagnostic.as_ref().map(|d| d.message.clone()),
        ),
        IpcResponse::Map(map) => (
            Some(format!("url={} regions={}", map.url, map.regions.len())),
            None,
        ),
        IpcResponse::Json { value } => (
            None,
            value.get("detail").and_then(|v| v.as_str()).filter(|_| resp.is_failure()).map(ToString::to_string),
        ),
        _ => (None, None),
    };
    if let Some(rec) = session.trace_recording.as_mut() {
        let ok = !resp.is_failure();
        rec.push(command, duration_ms, ok, active_url, summary,
            error.or_else(|| (!ok).then(|| "command failed".into())));
    }
}

pub async fn stop_trace_session(
    session: &mut Session,
    session_id: &str,
    out: &str,
) -> IpcResponse {
    let norm = farsite_proto::normalize_os_path(out);
    if session.trace_recording.is_some() {
        crate::trace::TraceEvents::sample(session).await;
    }
    match save_trace_recording(
        &mut session.trace_recording,
        session_id,
        &norm,
        session.trace_events.failed_requests.clone(),
        session.trace_events.js_errors.clone(),
    ) {
        Ok(value) => {
            session.trace_events = Default::default();
            IpcResponse::Json { value }
        }
        Err(diagnostic) => IpcResponse::Error { diagnostic },
    }
}

pub fn inspect_trace_op(op: &TraceOp) -> Option<IpcResponse> {
    match op {
        TraceOp::Inspect { path, failures_only } => Some(
            match inspect_trace_file(farsite_proto::normalize_os_path(path).as_path(), *failures_only) {
                Ok(value) => IpcResponse::Json { value },
                Err(diagnostic) => IpcResponse::Error { diagnostic },
            },
        ),
        TraceOp::View { path, out } => Some(
            match crate::trace_bundle::write_trace_viewer_file(
                farsite_proto::normalize_os_path(path).as_path(),
                farsite_proto::normalize_os_path(out).as_path(),
            ) {
                Ok(value) => IpcResponse::Json { value },
                Err(diagnostic) => IpcResponse::Error { diagnostic },
            },
        ),
        _ => None,
    }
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

/// Revalidate the reference against the live browser before resolving a secret.
pub(crate) async fn verify_live_vault_target(
    session: &mut Session,
    req: &mut IpcRequest,
) -> Result<String, ActionDiagnostic> {
    use farsite_semantic::SemanticOptions;
    let target = match &mut req.command {
        IpcCommand::Vault { op: VaultOp::Fill { target, .. } | VaultOp::FillTotp { target, .. } } => target,
        _ => return Err(diag_err(DiagnosticCode::InvalidQuery, "invalid vault fill")),
    };
    let active = EngineTab::from_session(session, req.options.engine).ok()
        .map(|tab| (tab.tab_id(), tab.snapshot().doc_epoch));
    let frame_override = req.options.frame.or_else(|| {
        active.and_then(|(id, epoch)| session.active_frame_for_tab(id, epoch))
    });
    let mut tab = EngineTab::from_session(session, req.options.engine)?;
    let before = tab.snapshot();
    let blocked = || diag_err(DiagnosticCode::BlockedByGuardrail, "vault target frame cannot be verified");
    resolve_target_frame_url(&before, *target, frame_override).ok_or_else(blocked)?;
    let frame = farsite_runtime::split_frame_node_id(target.node_id).0;
    tab.refresh_snapshot_checked(SemanticOptions {
        mask_untrusted: req.options.mask_untrusted,
        scope_active_modal: false,
        collapse_repeating: true,
    }).await?;
    let refreshed = tab.snapshot();
    if before.tab_id != refreshed.tab_id || before.doc_epoch != refreshed.doc_epoch {
        return Err(blocked());
    }
    let current = refreshed.node_ref(target.node_id);
    let snapshot_url = resolve_target_frame_url(&refreshed, current, frame_override).ok_or_else(blocked)?;
    let live_url = tab.eval_js("location.href", Some(frame), Duration::from_millis(500)).await?;
    let same_location = match (normalize_vault_origin(&snapshot_url), normalize_vault_origin(&live_url)) {
        (Ok(snapshot), Ok(live)) => snapshot == live,
        _ => snapshot_url == live_url,
    };
    if !same_location {
        return Err(blocked());
    }
    req.options.clear_overlays = false;
    *target = current;
    Ok(live_url)
}

/// Set the value in one frame-routed evaluation with an origin check in that same
/// evaluation. Native pointer focus followed by keyboard input could type into a
/// new document if a focus or click listener navigates between protocol messages.
pub(crate) async fn execute_verified_vault_fill(
    session: &mut Session,
    req: &IpcRequest,
    settle_timeout: Duration,
) -> IpcResponse {
    let IpcCommand::Act { target, action: ActionOp::Type { text, .. }, .. } = &req.command else {
        return IpcResponse::Error { diagnostic: diag_err(DiagnosticCode::InvalidQuery, "invalid vault fill") };
    };
    let mut tab = match EngineTab::from_session(session, req.options.engine) {
        Ok(tab) => tab,
        Err(diagnostic) => return IpcResponse::Error { diagnostic },
    };
    let snapshot = tab.snapshot();
    let blocked = || diag_err(DiagnosticCode::BlockedByGuardrail, "vault target frame cannot be verified");
    let Some(url) = resolve_target_frame_url(&snapshot, *target, req.options.frame) else {
        return IpcResponse::Error { diagnostic: blocked() };
    };
    if let Err(diagnostic) = farsite_semantic::validate_action_target_in_snapshot(
        &snapshot, *target, &ActionOp::Type { text: String::new(), clear: true },
    ) {
        return IpcResponse::Error { diagnostic };
    }
    let (frame, local) = farsite_runtime::split_frame_node_id(target.node_id);
    let guard = match normalize_vault_origin(&url) {
        Ok(origin) => format!("location.origin === {}", serde_json::json!(origin)),
        Err(_) => format!("location.href === {}", serde_json::json!(url)),
    };
    let set = farsite_runtime::set_value_js(local, text, true);
    let expression = format!("(() => {{ if (!({guard})) return 'origin-mismatch'; return {set} ? 'filled' : 'detached'; }})()");
    match tab.eval_js(&expression, Some(frame), settle_timeout).await.as_deref() {
        Ok("filled") => {}
        Ok("origin-mismatch") => return IpcResponse::Error { diagnostic: blocked() },
        _ => return IpcResponse::Error {
            diagnostic: diag_err(DiagnosticCode::Detached, "vault fill failed in target frame"),
        },
    }
    if let Err(diagnostic) = tab.settle(settle_timeout).await {
        return IpcResponse::Error { diagnostic };
    }
    let sem_opts = farsite_semantic::SemanticOptions {
        mask_untrusted: req.options.mask_untrusted,
        scope_active_modal: false,
        collapse_repeating: true,
    };
    if let Err(diagnostic) = tab.refresh_snapshot_checked(sem_opts).await {
        return IpcResponse::Error { diagnostic };
    }
    IpcResponse::Json { value: serde_json::json!({"filled": true}) }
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
    _session: Option<&mut Session>,
    req: &IpcRequest,
    op: &VaultOp,
) -> VaultDispatchAction {
    prepare_vault_action_verified(req, op, None)
}

pub(crate) fn prepare_vault_action_verified(
    req: &IpcRequest,
    op: &VaultOp,
    verified_url: Option<&str>,
) -> VaultDispatchAction {
    let vp = default_vault_path();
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
                        "digits": if *digits == 0 { 6 } else { (*digits).clamp(6, 8) },
                        "period": if *period == 0 { 30 } else { *period },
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
            let Some(target_url) = verified_url else {
                return immediate(IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        "vault target frame cannot be verified",
                    ),
                });
            };
            let secret = match vault_resolve_secret_for_origin(&vp, name, Some(target_url)) {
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
            fill_req.options.clear_overlays = false;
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
            let Some(target_url) = verified_url else {
                return immediate(IpcResponse::Error {
                    diagnostic: diag_err(
                        DiagnosticCode::BlockedByGuardrail,
                        "vault target frame cannot be verified",
                    ),
                });
            };
            let totp = match vault_generate_totp_for_origin(&vp, name, Some(target_url)) {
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
            fill_req.options.clear_overlays = false;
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
