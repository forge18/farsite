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
    dispatch_unified(
        session, engine, req, sem_opts, settle_timeout, max_tabs, default_viewport,
    ).await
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
        IpcCommand::StorageStateSave { path, encrypt } => {
            Some(storage::dispatch_storage_state_save(session, engine, path, *encrypt).await)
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
        | IpcCommand::Extension { .. }
        | IpcCommand::Env { .. }
        | IpcCommand::Cassette { .. } => net::dispatch_net_cmd(session, engine, req).await,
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
        | IpcCommand::AuditUi { .. }
        | IpcCommand::Memory { .. }
        | IpcCommand::Assert { .. }
        | IpcCommand::A11y(_)
        | IpcCommand::Extract { .. }
        | IpcCommand::DomInspect { .. }
        | IpcCommand::Perf
        | IpcCommand::Diag
        | IpcCommand::Tail { .. }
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
        | IpcCommand::Goto { .. }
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

/// Typed command and inherited options prepared before batch routing.
#[derive(Debug, Clone)]
pub struct PreparedBatchStep {
    pub command: IpcCommand,
    pub options: RequestOptions,
    references: Vec<(String, String)>,
}

pub fn prepare_batch_step(
    command: IpcCommand,
    base: &RequestOptions,
) -> Result<PreparedBatchStep, ActionDiagnostic> {
    let (command, options, references) = match command {
        IpcCommand::BatchStep(step) => {
            let mut raw = step.command;
            let mut references = Vec::new();
            encode_batch_refs(&mut raw, &mut references);
            let command: IpcCommand = serde_json::from_value(raw)
                .map_err(|error| diag(DiagnosticCode::InvalidQuery, format!("invalid batch step: {error}")))?;
            let mut options = base.clone();
            options.session = step.options.session.or(options.session);
            options.state_path = step.options.state_path.or(options.state_path);
            options.proxy = step.options.proxy.or(options.proxy);
            options.mask_untrusted |= step.options.mask_untrusted;
            if step.options.http_policy != farsite_proto::HttpPolicy::default() {
                options.http_policy = step.options.http_policy;
            }
            options.engine = step.options.engine.unwrap_or(options.engine);
            options.dry_run |= step.options.dry_run;
            options.confirm_writes |= step.options.confirm_writes;
            options.expect.extend(step.options.expect);
            options.frame = step.options.frame.or(options.frame);
            options.timeout_ms = step.options.timeout_ms.or(options.timeout_ms);
            (command, options, references)
        }
        command => (command, base.clone(), Vec::new()),
    };
    if matches!(command, IpcCommand::BatchStep(_)) {
        return Err(diag(DiagnosticCode::InvalidQuery, "nested batch step"));
    }
    Ok(PreparedBatchStep { command, options, references })
}

pub fn resolve_batch_step(
    prepared: PreparedBatchStep,
    results: &[serde_json::Value],
) -> Result<IpcRequest, ActionDiagnostic> {
    let mut raw = serde_json::to_value(prepared.command)
        .map_err(|error| diag(DiagnosticCode::InvalidQuery, format!("invalid batch step: {error}")))?;
    for (sentinel, variable) in prepared.references {
        replace_batch_ref(&mut raw, &sentinel, &variable);
    }
    substitute_batch_refs(&mut raw, results)?;
    let command = serde_json::from_value(raw)
        .map_err(|error| diag(DiagnosticCode::InvalidQuery, format!("invalid batch step: {error}")))?;
    Ok(IpcRequest { command, options: prepared.options })
}

fn encode_batch_refs(value: &mut serde_json::Value, references: &mut Vec<(String, String)>) {
    match value {
        serde_json::Value::String(raw) if raw == "$last_ref" || raw.strip_prefix("$step")
            .and_then(|value| value.strip_suffix(".ref"))
            .is_some_and(|index| index.parse::<usize>().is_ok_and(|index| index > 0)) => {
                let sentinel = format!("@g0:e{}", references.len());
                references.push((sentinel.clone(), raw.clone()));
                *raw = sentinel;
            }
        serde_json::Value::Array(values) => values.iter_mut().for_each(|item| encode_batch_refs(item, references)),
        serde_json::Value::Object(values) => values.values_mut().for_each(|item| encode_batch_refs(item, references)),
        _ => {}
    }
}

fn replace_batch_ref(value: &mut serde_json::Value, sentinel: &str, variable: &str) {
    match value {
        serde_json::Value::String(raw) if raw == sentinel => *raw = variable.into(),
        serde_json::Value::Array(values) => values.iter_mut().for_each(|item| replace_batch_ref(item, sentinel, variable)),
        serde_json::Value::Object(values) => values.values_mut().for_each(|item| replace_batch_ref(item, sentinel, variable)),
        _ => {}
    }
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
                        scope_active_modal: false,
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
            let prepared = prepare_batch_step(step, &base).unwrap();
            let request = resolve_batch_step(prepared, &results).unwrap();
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
            assert!(IpcResponse::Json { value }.is_failure());
        }
        assert!(!IpcResponse::Json { value: json!({"passed": true}) }.is_failure());
    }

    #[test]
    fn batch_preparation_preserves_engine_for_global_and_path_steps() {
        let base = RequestOptions { engine: EngineKind::Firefox, ..Default::default() };
        let global = IpcCommand::BatchStep(BatchStep {
            command: json!({"type": "session_list"}),
            options: BatchStepOptions { engine: Some(EngineKind::Chrome), ..Default::default() },
        });
        let prepared = prepare_batch_step(global, &base).unwrap();
        assert!(matches!(prepared.command, IpcCommand::SessionList { .. }));
        assert_eq!(prepared.options.engine, EngineKind::Chrome);
        let mut shot_json = serde_json::to_value(IpcCommand::Shot(Default::default())).unwrap();
        shot_json["out"] = json!("b.png");
        let shot = IpcCommand::BatchStep(BatchStep {
            command: shot_json,
            options: BatchStepOptions { engine: Some(EngineKind::Chrome), ..Default::default() },
        });
        let prepared = prepare_batch_step(shot, &base).unwrap();
        assert!(matches!(prepared.command, IpcCommand::Shot(ref opts) if opts.out.as_deref() == Some("b.png")));
        assert_eq!(prepared.options.engine, EngineKind::Chrome);
    }

    #[test]
    fn plain_batch_commands_use_the_same_typed_preparation() {
        let base = RequestOptions { engine: EngineKind::Chrome, session: Some("demo".into()), ..Default::default() };
        let prepared = prepare_batch_step(IpcCommand::SessionList { owner: None }, &base).unwrap();
        assert!(matches!(prepared.command, IpcCommand::SessionList { .. }));
        assert_eq!(prepared.options.engine, EngineKind::Chrome);
        assert_eq!(prepared.options.session.as_deref(), Some("demo"));
    }
}
