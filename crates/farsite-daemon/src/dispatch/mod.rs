//! Single unified cross-engine command dispatcher sitting directly above the [`EngineTab`] seam.
//! Every engine-agnostic command runs ONCE here for Chrome, Firefox, and WebKit —
//! ending three-way bridge copy-paste structurally.

mod capture;
mod inspect;
pub(crate) mod interact;
mod net;
mod storage;

pub use capture::{dispatch_video, sample_video};

use crate::session_state::Session;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, IpcCommand, IpcRequest, IpcResponse, RequestOptions, SnapshotRef,
};
use farsite_semantic::SemanticOptions;
use std::time::Duration;

/// Dispatch every engine-agnostic command once across Chrome, Firefox, and WebKit.
/// Returns `Some(IpcResponse)` if handled here, or `None` ONLY for true host/tab lifecycle
/// commands (`Open`, `Tab`, `Tabs`, `Checkpoint`, `Fork`, `Rewind`, `StorageStateLoad`).
#[allow(clippy::too_many_arguments)]
pub async fn try_dispatch_unified(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    sem_opts: SemanticOptions,
    settle_timeout: Duration,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> Option<IpcResponse> {
    let dispatch = dispatch_unified(
        session, engine, req, sem_opts, settle_timeout, max_tabs, default_viewport,
    );
    // Assertions manage their own retry deadline so the final failed assertion survives.
    if let Some(ms) = req.options.timeout_ms.filter(|ms| *ms > 0)
        && !matches!(req.command,
            IpcCommand::Assert { .. } | IpcCommand::Net { op: farsite_proto::NetOp::Mock { .. }
                | farsite_proto::NetOp::Intercept { .. } | farsite_proto::NetOp::Unroute { .. }
                | farsite_proto::NetOp::HeadersSet { .. } | farsite_proto::NetOp::HeadersClear
                | farsite_proto::NetOp::ReplayHar { .. } })
    {
        tokio::time::timeout(Duration::from_millis(ms), dispatch).await.unwrap_or_else(|_| {
            Some(IpcResponse::Error {
                diagnostic: diag(DiagnosticCode::SettleTimeout, format!("request timed out after {ms}ms")),
            })
        })
    } else {
        dispatch.await
    }
}

#[allow(clippy::too_many_arguments)]
async fn dispatch_unified(
    session: &mut Session,
    engine: EngineKind,
    req: &IpcRequest,
    sem_opts: SemanticOptions,
    settle_timeout: Duration,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> Option<IpcResponse> {
    match &req.command {
        IpcCommand::Net { op } => Some(Box::pin(net::dispatch_net(session, engine, req, op)).await),
        IpcCommand::Shot(opts) => Some(capture::dispatch_shot(session, engine, opts).await),
        IpcCommand::Query { include } => {
            Some(capture::dispatch_query(session, engine, include, sem_opts).await)
        }
        IpcCommand::Wait(spec) => {
            Some(crate::wait::dispatch_wait_in_frame(session, engine, spec, sem_opts, req.options.frame).await)
        }
        IpcCommand::Clipboard { op } => {
            Some(storage::dispatch_clipboard(session, engine, op, settle_timeout, sem_opts).await)
        }
        IpcCommand::Download { op } => Some(net::dispatch_download(session, engine, op, settle_timeout, sem_opts, max_tabs, default_viewport).await),
        IpcCommand::Storage { scope, op } => {
            Some(storage::dispatch_storage(session, engine, *scope, op, &req.options).await)
        }
        IpcCommand::StorageStateSave { path } => {
            Some(storage::dispatch_storage_state_save(session, engine, path).await)
        }
        IpcCommand::Pdf(_) | IpcCommand::DiffShot { .. } | IpcCommand::Probe(_) | IpcCommand::Media { .. } => {
            capture::dispatch_capture_cmd(session, engine, req, sem_opts).await
        }
        IpcCommand::Har { .. }
        | IpcCommand::ScanJs { .. }
        | IpcCommand::ApiList
        | IpcCommand::ApiCall { .. }
        | IpcCommand::Req { .. }
        | IpcCommand::Cdp { .. }
        | IpcCommand::Bidi { .. }
        | IpcCommand::Workers
        | IpcCommand::WorkerEval { .. }
        | IpcCommand::Env { .. } => net::dispatch_net_cmd(session, engine, req).await,
        IpcCommand::Map
        | IpcCommand::Zoom { .. }
        | IpcCommand::Find(_)
        | IpcCommand::FindSelector { .. }
        | IpcCommand::Frames
        | IpcCommand::Frame { .. }
        | IpcCommand::Get { .. }
        | IpcCommand::Is { .. }
        | IpcCommand::Vitals
        | IpcCommand::Read { .. }
        | IpcCommand::Links { .. }
        | IpcCommand::AuditSecurity
        | IpcCommand::Memory { .. }
        | IpcCommand::Assert { .. }
        | IpcCommand::A11y(_)
        | IpcCommand::Extract { .. }
        | IpcCommand::DomInspect { .. }
        | IpcCommand::Perf
        | IpcCommand::Diag
        | IpcCommand::Scene { .. }
        | IpcCommand::Coverage { .. } => {
            inspect::dispatch_inspect_cmd(session, engine, req, sem_opts).await
        }
        IpcCommand::Window { .. }
        | IpcCommand::Mouse { .. }
        | IpcCommand::Touch { .. }
        | IpcCommand::FileChooser { .. }
        | IpcCommand::ScrollPage { .. }
        | IpcCommand::ScrollIntoView { .. }
        | IpcCommand::Highlight { .. }
        | IpcCommand::AddStyleTag { .. }
        | IpcCommand::AddScriptTag { .. }
        | IpcCommand::Clock { .. }
        | IpcCommand::Sw { .. }
        | IpcCommand::Ws { .. }
        | IpcCommand::Speech { .. }
        | IpcCommand::Attach { .. }
        | IpcCommand::Detach { .. }
        | IpcCommand::Back
        | IpcCommand::Forward
        | IpcCommand::Reload
        | IpcCommand::SetContent { .. }
        | IpcCommand::Eval { .. }
        | IpcCommand::InitScript { .. }
        | IpcCommand::Emulate(_)
        | IpcCommand::Dialog { .. }
        | IpcCommand::WebAuthn { .. }
        | IpcCommand::Press { .. }
        | IpcCommand::KeyDown { .. }
        | IpcCommand::KeyUp { .. }
        | IpcCommand::TypeFocused { .. }
        | IpcCommand::Act { .. }
        | IpcCommand::Fill { .. }
        | IpcCommand::Pick { .. }
        | IpcCommand::SetDate { .. }
        | IpcCommand::Collect { .. }
        | IpcCommand::ExportRecipe { .. }
        | IpcCommand::Replay { .. } => {
            interact::dispatch_interact_cmd(
                session, engine, req, sem_opts, settle_timeout, max_tabs, default_viewport,
            ).await
        }
        _ => None,
    }
}

pub(super) fn engine_label(engine: EngineKind) -> &'static str {
    match engine {
        EngineKind::Chrome => "chrome",
        EngineKind::Firefox => "firefox",
        EngineKind::Webkit => "webkit",
    }
}

pub(super) fn resolve_tag_text(
    content: Option<&str>,
    path: Option<&str>,
    kind: &str,
) -> Result<String, ActionDiagnostic> {
    if let Some(c) = content {
        return Ok(c.to_string());
    }
    if let Some(p) = path {
        let norm = farsite_proto::normalize_os_path(p);
        return std::fs::read_to_string(&norm).map_err(|e| {
            diag(
                DiagnosticCode::Detached,
                format!("failed to read {kind} file '{}': {e}", norm.display()),
            )
        });
    }
    Err(diag(
        DiagnosticCode::Detached,
        format!("provide --content or --path for add-{kind}-tag"),
    ))
}

pub(super) fn diag(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

/// Resolve a declarative step against completed batch results and inherit omitted options.
/// Legacy command-only steps continue to use the batch's request options.
pub fn resolve_batch_step(
    command: IpcCommand,
    base: &RequestOptions,
    results: &[serde_json::Value],
) -> Result<IpcRequest, ActionDiagnostic> {
    let mut options = base.clone();
    let command = match command {
        IpcCommand::BatchStep(mut step) => {
            substitute_batch_refs(&mut step.command, results)?;
            let command: IpcCommand = serde_json::from_value(step.command)
                .map_err(|error| diag(DiagnosticCode::InvalidQuery, format!("invalid batch step: {error}")))?;
            if matches!(command, IpcCommand::BatchStep(_)) {
                return Err(diag(DiagnosticCode::InvalidQuery, "nested batch step"));
            }
            options.engine = step.options.engine.unwrap_or(options.engine);
            options.dry_run |= step.options.dry_run;
            options.confirm_writes |= step.options.confirm_writes;
            options.expect.extend(step.options.expect);
            options.frame = step.options.frame.or(options.frame);
            options.timeout_ms = step.options.timeout_ms.or(options.timeout_ms);
            command
        }
        command => command,
    };
    Ok(IpcRequest { command, options })
}

fn substitute_batch_refs(
    value: &mut serde_json::Value,
    results: &[serde_json::Value],
) -> Result<(), ActionDiagnostic> {
    use serde_json::Value;
    match value {
        Value::String(raw) => {
            let reference = if raw == "$last_ref" {
                results.iter().rev().find_map(batch_result_ref)
            } else if let Some(index) = raw.strip_prefix("$step").and_then(|raw| raw.strip_suffix(".ref")) {
                index.parse::<usize>().ok()
                    .and_then(|index| index.checked_sub(1))
                    .and_then(|index| results.get(index))
                    .and_then(batch_result_ref)
            } else {
                return Ok(());
            };
            *raw = reference.ok_or_else(|| {
                diag(DiagnosticCode::InvalidQuery, format!("unresolved batch reference {raw}"))
            })?;
        }
        Value::Object(values) => {
            for value in values.values_mut() { substitute_batch_refs(value, results)?; }
        }
        Value::Array(values) => {
            for value in values { substitute_batch_refs(value, results)?; }
        }
        _ => {}
    }
    Ok(())
}

fn batch_result_ref(result: &serde_json::Value) -> Option<String> {
    let response = result.get("response").unwrap_or(result);
    fn find_ref(value: &serde_json::Value) -> Option<SnapshotRef> {
        match value {
            serde_json::Value::Object(values) => {
                values.get("ref").or_else(|| values.get("target"))
                    .and_then(|value| value.as_str())
                    .and_then(|raw| raw.parse().ok())
                    .or_else(|| values.values().find_map(find_ref))
            }
            serde_json::Value::Array(values) => values.iter().find_map(find_ref),
            _ => None,
        }
    }
    find_ref(response).map(|reference| reference.to_string())
}

/// A semantic assertion or expectation can fail in a successful IPC response, including
/// a response carrying inline capture or listen data.
pub fn batch_response_failed(response: &IpcResponse) -> bool {
    fn failed(value: &serde_json::Value) -> bool {
        value["ok"] == false || value["passed"] == false || value["replayed"] == false
            || value.get("diagnostic").is_some_and(|diagnostic| !diagnostic.is_null())
            || value["expectations"].as_array().is_some_and(|items| {
                items.iter().any(|item| item["passed"] == false)
            })
            || value.get("result").is_some_and(failed)
    }
    match response {
        IpcResponse::Error { .. } => true,
        IpcResponse::Diff { diff, diagnostic } => {
            diagnostic.is_some() || diff.expectations.iter().any(|outcome| !outcome.passed)
        }
        IpcResponse::Json { value } => failed(value),
        _ => false,
    }
}

/// Network cursors are captured before dispatch, including inactive tabs that a command
/// might activate. A newly opened tab has no earlier events to exclude.
#[derive(Default)]
pub(crate) struct CommandExpectations {
    cursors: std::collections::HashMap<u64, u64>,
    deadline: Option<tokio::time::Instant>,
    before: Option<(u64, farsite_semantic::SemanticGraph, String)>,
}

impl CommandExpectations {
    pub(crate) async fn capture(session: &mut Session, options: &RequestOptions) -> Self {
        let mut scope = Self {
            deadline: options.timeout_ms.map(|ms| tokio::time::Instant::now() + Duration::from_millis(ms)),
            ..Self::default()
        };
        for mut tab in crate::engine_tab::EngineTab::all_tabs(session) {
            scope.cursors.insert(tab.tab_id(), tab.network_events_after(0).await.0);
        }
        if options.expect.iter().any(|expr| !network_expectation(expr))
            && let Ok(tab) = crate::engine_tab::EngineTab::from_session(session, options.engine)
        {
            scope.before = Some((tab.tab_id(), tab.graph().clone(), tab.url()));
        }
        scope
    }

    pub(crate) async fn attach(
        self, session: &mut Session, engine: EngineKind, expressions: &[String], response: IpcResponse,
    ) -> IpcResponse {
        if expressions.is_empty() || matches!(response, IpcResponse::Error { .. }) {
            return response;
        }
        let masked_tabs = session.masked_tabs.clone();
        let mut tab = match crate::engine_tab::EngineTab::from_session(session, engine) {
            Ok(tab) => tab,
            Err(diagnostic) => return IpcResponse::Error { diagnostic },
        };
        let cursor = self.cursors.get(&tab.tab_id()).copied().unwrap_or(0);
        let net = tab.completed_network_events_after(cursor).await;
        let mut expectations = crate::assertions::evaluate_expectations(
            expressions, &tab.snapshot(), tab.graph(), &net,
        );
        while expectations.iter().any(|outcome| !outcome.passed)
            && let Some(deadline) = self.deadline
            && tokio::time::Instant::now() < deadline
        {
            let refresh_dom = expectations.iter().any(|outcome| !outcome.passed && !network_expectation(&outcome.expr));
            let poll = async {
                tokio::time::sleep(Duration::from_millis(20)).await;
                if refresh_dom {
                    tab.refresh_snapshot_checked(SemanticOptions {
                        mask_untrusted: masked_tabs.contains(&tab.tab_id()),
                        scope_active_modal: true,
                        collapse_repeating: true,
                    }).await?;
                }
                let net = tab.completed_network_events_after(cursor).await;
                Ok::<_, ActionDiagnostic>(crate::assertions::evaluate_expectations(
                    expressions, &tab.snapshot(), tab.graph(), &net,
                ))
            };
            match tokio::time::timeout_at(deadline, poll).await {
                Ok(Ok(outcomes)) => expectations = outcomes,
                Ok(Err(diagnostic)) => return IpcResponse::Error { diagnostic },
                Err(_) => break,
            }
        }
        let failure = expectations.iter().any(|outcome| !outcome.passed)
            .then(|| diag(DiagnosticCode::BlockedByGuardrail, "--expect failed"));
        if let IpcResponse::Diff { mut diff, diagnostic } = response {
            if diff.to_gen != tab.generation() && diff.popup_opened.is_none()
                && let Some((id, before, url)) = &self.before
                && *id == tab.tab_id()
            {
                diff = farsite_semantic::compute_diff_from_snapshot(&tab.snapshot(), before, tab.graph(), url);
            }
            diff.expectations = expectations;
            return IpcResponse::Diff { diff, diagnostic: diagnostic.or(failure) };
        }
        let mut value = match response {
            IpcResponse::Map(map) => {
                let map = if map.generation != tab.generation() { tab.graph().region_map() } else { map };
                serde_json::json!({"result": map, "text": map.format_compact()})
            },
            IpcResponse::Text { content } => serde_json::json!({"text": content}),
            IpcResponse::Json { value } => serde_json::json!({"result": value}),
            other => serde_json::json!({"result": other}),
        };
        value["expectations"] = serde_json::json!(expectations);
        if let Some(failure) = failure {
            value["diagnostic"] = serde_json::json!(failure);
        }
        IpcResponse::Json { value }
    }
}

fn network_expectation(expr: &str) -> bool {
    let expr = expr.trim();
    expr.starts_with("net-ok:") || expr.eq_ignore_ascii_case("no-net-error")
}

/// Attach postconditions to commands that return a map or text, including open and eval.
pub async fn attach_command_expectations(
    session: &mut Session,
    engine: EngineKind,
    expressions: &[String],
    response: IpcResponse,
) -> IpcResponse {
    CommandExpectations::default().attach(session, engine, expressions, response).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{ActionOp, BatchStep, BatchStepOptions};
    use serde_json::json;

    #[test]
    fn declarative_refs_use_completed_steps_and_preserve_outer_options() {
        let results = [
            json!({"response": {"status": "json", "value": {"hits": [{"ref": "@g1:e7"}]}}}),
            json!({"response": {"status": "text", "content": "ready"}}),
        ];
        let base = RequestOptions { dry_run: true, session: Some("demo".into()), ..Default::default() };
        for variable in ["$step1.ref", "$last_ref"] {
            let step = IpcCommand::BatchStep(BatchStep {
                command: json!({"type": "act", "target": variable, "action": {"op": "focus"}}),
                options: BatchStepOptions { timeout_ms: Some(100), ..Default::default() },
            });
            let request = resolve_batch_step(step, &base, &results).unwrap();
            assert!(request.options.dry_run);
            assert_eq!(request.options.session.as_deref(), Some("demo"));
            assert_eq!(request.options.timeout_ms, Some(100));
            assert!(matches!(request.command, IpcCommand::Act {
                target, action: ActionOp::Focus, ..
            } if target == SnapshotRef::new(1, 7)));
        }
    }

    #[test]
    fn failed_assertions_stop_batch_even_with_capture() {
        for value in [json!({"passed": false}), json!({"result": {"passed": false}, "capture": {}})] {
            assert!(batch_response_failed(&IpcResponse::Json { value }));
        }
        assert!(!batch_response_failed(&IpcResponse::Json { value: json!({"passed": true}) }));
    }
}
