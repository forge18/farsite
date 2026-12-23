//! Trace recording and compact trace digest inspection.

use super::{err_resp, resolve_path};
use crate::session::GameSession;
use farsite_game_proto::{DiagnosticCode, GameIpcResponse, TraceBundle, TraceDigest};
use serde_json::Value;

pub(super) fn record_response_into_trace(session: &mut GameSession, cmd_label: &str, resp: &GameIpcResponse) {
    let (passed, summary, diff, filmstrip, errors) = match resp {
        GameIpcResponse::Diff {
            diff, filmstrip, ..
        } => {
            let errs: Vec<String> = diff
                .errors_appeared
                .iter()
                .map(|e| e.message.clone())
                .collect();
            let fs_note = filmstrip
                .as_ref()
                .map(|f| format!(" fs={}f/{}iv", f.frames_analyzed, f.intervals.len()))
                .unwrap_or_default();
            let sum = format!(
                "tick {}->{} moved={} props={} ui={} errs={}{fs_note}",
                diff.from_tick,
                diff.to_tick,
                diff.moved.len(),
                diff.property_changes.len(),
                diff.ui_changes.len(),
                errs.len()
            );
            (
                errs.is_empty(),
                sum,
                Some((**diff).clone()),
                filmstrip.as_deref().cloned(),
                errs,
            )
        }
        GameIpcResponse::Error { diagnostic } => (
            false,
            diagnostic.message.clone(),
            None,
            None,
            vec![diagnostic.message.clone()],
        ),
        GameIpcResponse::Json { value } => {
            let failed = value.get("passed").and_then(Value::as_bool) == Some(false)
                || value.get("healthy").and_then(Value::as_bool) == Some(false)
                || value.get("ok").and_then(Value::as_bool) == Some(false);
            let sum = value
                .get("detail")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| {
                    if failed {
                        "check failed".into()
                    } else {
                        "ok".into()
                    }
                });
            let errs = if failed {
                vec![sum.clone()]
            } else {
                Vec::new()
            };
            let fs = serde_json::from_value::<farsite_game_proto::FilmstripReport>(value.clone())
                .ok()
                .filter(|f| f.frames_analyzed > 0);
            (!failed, sum, None, fs, errs)
        }
        _ => (true, "ok".into(), None, None, Vec::new()),
    };
    session.record_trace_step(cmd_label, passed, summary, diff, filmstrip, errors);
}

pub(super) fn build_trace_digest(
    bundle: &TraceBundle,
    failures_only: bool,
    out_path: Option<String>,
) -> TraceDigest {
    let failed_steps = bundle.steps.iter().filter(|s| !s.passed).count();
    let iter = bundle.steps.iter().filter(|s| !failures_only || !s.passed);
    // Keep digest compact (<400 tokens) by capping highlights and stripping bulky raw diffs.
    let highlights = iter
        .take(8)
        .map(|s| {
            let mut compact = s.clone();
            compact.diff = None;
            if let Some(ref mut fs) = compact.filmstrip {
                for iv in &mut fs.intervals {
                    iv.diff_boxes.clear();
                }
            }
            compact
        })
        .collect();
    TraceDigest {
        session: bundle.session.clone(),
        engine: bundle.engine.clone(),
        total_steps: bundle.steps.len(),
        failed_steps,
        out_path,
        highlights,
    }
}

pub(super) fn handle_trace_inspect(
    file: &str,
    caller_cwd: Option<&str>,
    failures_only: bool,
) -> GameIpcResponse {
    let p = resolve_path(caller_cwd, file);
    let raw = match std::fs::read_to_string(&p) {
        Ok(s) => s,
        Err(e) => {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("read trace {file}: {e}"),
            );
        }
    };
    let bundle: TraceBundle = match serde_json::from_str(&raw) {
        Ok(b) => b,
        Err(e) => {
            return err_resp(
                DiagnosticCode::InvalidQuery,
                format!("parse trace {file}: {e}"),
            );
        }
    };
    let digest = build_trace_digest(
        &bundle,
        failures_only,
        Some(farsite_core::format_display_path(&p)),
    );
    GameIpcResponse::Json {
        value: serde_json::to_value(&digest).unwrap_or_default(),
    }
}

