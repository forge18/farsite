//! Session trace recorder, PII-free `export --recipe`, and verified native-speed `replay`.

use crate::engine_tab::EngineTab;
use farsite_cache::{RecipeMatch, RouteCache, normalize_route, resolve_target_fingerprint};
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, EngineKind, IpcRequest, IpcResponse, Recipe,
    RecipeStep, RegionSummary, SemanticNode, SnapshotRef, TargetFingerprint,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

/// Collect bounded, viewport-sized forensic evidence around a daemon action.
pub async fn capture_trace_page(tab: &mut EngineTab<'_>) -> crate::trace_bundle::TracePageEvidence {
    use farsite_paint::optimize_frame;
    use farsite_proto::ShotFormat;
    use serde_json::json;
    let snapshot = tab.snapshot();
    let regions: Vec<_> = tab
        .graph()
        .regions()
        .iter()
        .take(12)
        .map(|r| {
            json!({"id": r.summary.id, "kind": r.summary.kind,
            "label": r.summary.label.as_deref().map(|label| bounded_text(label, 100)),
            "interactive_count": r.summary.interactive_count})
        })
        .collect();
    let dom = json!({"title": bounded_text(&snapshot.title, 160), "generation": snapshot.generation,
        "nodes": snapshot.nodes.len(), "frames": snapshot.frames.len(), "regions": regions});
    let thumbnail = match tab.capture_inline_frame().await {
        Ok(frame) => {
            let width =
                320.min((frame.width as u64 * 240 / u64::from(frame.height.max(1))).max(1) as u32);
            optimize_frame(&frame, ShotFormat::Jpeg, 55, Some(width), None)
                .ok()
                .map(|img| img.to_data_uri())
        }
        Err(_) => None,
    };
    let diagnostics = tab.diagnostics().await;
    let mut console_errors: Vec<String> = diagnostics["js_errors"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_str())
        .rev()
        .take(10)
        .map(|s| bounded_text(s, 240))
        .collect();
    console_errors.extend(
        diagnostics["console"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|v| v["level"] == "error")
            .rev()
            .take(10)
            .map(|v| bounded_text(&v.to_string(), 240)),
    );
    let mut network = Vec::new();
    for entry in tab
        .network_history_json(false)
        .await
        .into_iter()
        .rev()
        .take(8)
    {
        let body_summary = if let Some(body) = entry["body"].as_str() {
            Some(summarize_trace_body(body))
        } else if let Some(id) = entry["id"].as_u64() {
            tokio::time::timeout(Duration::from_millis(250), tab.response_body(id))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|body| summarize_trace_body(&body))
        } else {
            None
        };
        network.push(json!({"id": entry["id"], "method": entry["method"],
            "url": bounded_text(entry["url"].as_str().unwrap_or_default(), 400),
            "status": entry["status"], "failed": entry["failed"], "mime_type": entry["mime_type"],
            "request_body_bytes": entry["request_body"].as_str().map(str::len), "response_body": body_summary}));
    }
    crate::trace_bundle::TracePageEvidence {
        url: snapshot.url,
        dom,
        thumbnail,
        console_errors,
        network,
    }
}

// Retain response size and JSON structure without storing arbitrary secret values.
fn summarize_trace_body(body: &str) -> serde_json::Value {
    use serde_json::{Value, json};
    let mut summary = json!({"bytes": body.len()});
    if body.len() <= 16_384 {
        match serde_json::from_str::<Value>(body) {
            Ok(Value::Object(fields)) => {
                summary["json_fields"] = json!(
                    fields
                        .keys()
                        .take(12)
                        .map(|key| bounded_text(key, 80))
                        .collect::<Vec<_>>()
                );
            }
            Ok(Value::Array(items)) => summary["json_items"] = json!(items.len()),
            _ => {}
        }
    }
    summary
}

/// Capture command shape and target parameters while omitting credential-bearing payloads.
pub fn trace_parameters(command: &farsite_proto::IpcCommand) -> serde_json::Value {
    use farsite_proto::IpcCommand;
    use serde_json::{Value, json};
    if matches!(
        command,
        IpcCommand::Vault { .. } | IpcCommand::Env { .. } | IpcCommand::Storage { .. }
    ) {
        return json!({"redacted": true});
    }
    fn bound(value: &mut Value) {
        match value {
            Value::Object(object) => {
                for (key, value) in object {
                    if matches!(
                        key.as_str(),
                        "text"
                            | "value"
                            | "values"
                            | "fields"
                            | "data"
                            | "headers"
                            | "secret"
                            | "password"
                            | "token"
                            | "private_key_b64"
                            | "expression"
                            | "html"
                            | "script"
                            | "content"
                    ) {
                        *value = json!("[redacted]");
                    } else {
                        bound(value);
                    }
                }
            }
            Value::Array(items) => {
                items.truncate(25);
                items.iter_mut().for_each(bound);
            }
            Value::String(s) => *s = bounded_text(s, 400),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(command).unwrap_or(Value::Null);
    bound(&mut value);
    value
}

fn bounded_text(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

#[derive(Debug, Clone)]
pub struct RecordedStep {
    pub origin: String,
    pub route_template: String,
    pub step: RecipeStep,
}

/// Engine-agnostic PII-free [`RecipeStep`] recorder shared across all three engines.
pub fn record_step_from_graph(
    url: &str,
    graph: &SemanticGraph,
    target_ref: SnapshotRef,
    action: &ActionOp,
) -> Option<RecordedStep> {
    let (origin, route_template) = normalize_route(url);
    let mut found_fp: Option<TargetFingerprint> = None;

    for region in graph.regions() {
        for node in &region.nodes {
            if node.r#ref.node_id == target_ref.node_id {
                found_fp = Some(TargetFingerprint {
                    region_kind: region.summary.kind,
                    role: node.role.clone(),
                    name: node.name.clone(),
                });
                break;
            }
        }
        if found_fp.is_some() {
            break;
        }
    }

    let target = found_fp?;
    let (action_str, param_slot) = match action {
        ActionOp::Click { trial: true, .. } | ActionOp::ClickAt { trial: true, .. } => return None,
        ActionOp::Click { .. } | ActionOp::ClickAt { .. } => ("click".to_string(), None),
        ActionOp::DoubleClick => ("dblclick".to_string(), None),
        ActionOp::RightClick => ("rightclick".to_string(), None),
        ActionOp::Hover => ("hover".to_string(), None),
        ActionOp::Focus => ("focus".to_string(), None),
        ActionOp::Blur => ("blur".to_string(), None),
        ActionOp::Check => ("check".to_string(), None),
        ActionOp::Uncheck => ("uncheck".to_string(), None),
        ActionOp::Drag { .. } | ActionOp::DragTo { .. } => ("drag".to_string(), None),
        ActionOp::Press { key } => (format!("press:{key}"), None),
        ActionOp::KeyDown { key } => (format!("keydown:{key}"), None),
        ActionOp::KeyUp { key } => (format!("keyup:{key}"), None),
        ActionOp::Tap => ("tap".to_string(), None),
        ActionOp::Swipe { .. } => ("swipe".to_string(), None),
        ActionOp::Type { clear, .. } => (
            if *clear { "type-clear" } else { "type" }.to_string(),
            Some("input_value".to_string()),
        ),
        ActionOp::Select { .. } => ("select".to_string(), Some("option_value".to_string())),
        ActionOp::SelectMultiple { .. } => ("select-multiple".to_string(), Some("option_values".to_string())),
        ActionOp::Scroll { .. } => ("scroll".to_string(), None),
        ActionOp::Upload { .. } => ("upload".to_string(), Some("file_path".to_string())),
        ActionOp::UploadFiles { .. } => ("upload-files".to_string(), Some("file_paths".to_string())),
    };

    Some(RecordedStep {
        origin,
        route_template,
        step: RecipeStep {
            target,
            action: action_str,
            param_slot,
            expected_url_pattern: None,
        },
    })
}

/// Export recorded steps into a validated, PII-free [`Recipe`] JSON file.
pub fn export_recipe_to_path(
    steps: &[RecordedStep],
    path: &Path,
) -> Result<Recipe, ActionDiagnostic> {
    let first = steps.first().ok_or_else(|| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: "no recorded actions in session trace to export".into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;

    if steps.iter().any(|step| step.origin != first.origin) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::BlockedByGuardrail,
            message: "cannot export a recipe spanning multiple origins".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        });
    }
    let recipe = Recipe {
        version: 1,
        origin: first.origin.clone(),
        route_template: first.route_template.clone(),
        steps: steps.iter().map(|s| s.step.clone()).collect(),
    };

    // Validate through RouteCache PII check before saving.
    let mut validator = RouteCache::new();
    validator
        .upsert_recipe(recipe.clone())
        .map_err(|e| ActionDiagnostic {
            code: DiagnosticCode::BlockedByGuardrail,
            message: format!("recipe export blocked: {e}"),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        })?;

    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let json = serde_json::to_string_pretty(&recipe).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("serialize recipe failed: {e}"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    std::fs::write(path, format!("{json}\n")).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("write recipe failed: {e}"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    Ok(recipe)
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct ReplayReport {
    pub replayed: bool,
    pub steps_completed: usize,
    pub total_steps: usize,
    pub fallback_reason: Option<String>,
}

#[derive(serde::Deserialize)]
struct ReplayInput {
    #[serde(flatten)]
    recipe: Recipe,
    #[serde(default)]
    params: BTreeMap<String, String>,
}

/// Load and parse a [`Recipe`] JSON file from disk.
pub fn load_recipe_from_path(path: &Path) -> Result<Recipe, ActionDiagnostic> {
    Ok(load_replay_input(path)?.recipe)
}

fn load_replay_input(path: &Path) -> Result<ReplayInput, ActionDiagnostic> {
    let raw = std::fs::read_to_string(path).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("read recipe '{}': {e}", path.display()),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    serde_json::from_str(&raw).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("parse recipe: {e}"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })
}

/// Convert a recorded recipe action string back into a concrete [`ActionOp`].
pub fn step_action_to_op(action: &str) -> Option<ActionOp> {
    match action {
        "click" => Some(ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }),
        "dblclick" => Some(ActionOp::DoubleClick),
        "rightclick" => Some(ActionOp::RightClick),
        "hover" => Some(ActionOp::Hover),
        "focus" => Some(ActionOp::Focus),
        "blur" => Some(ActionOp::Blur),
        "check" => Some(ActionOp::Check),
        "uncheck" => Some(ActionOp::Uncheck),
        "tap" => Some(ActionOp::Tap),
        "swipe" => Some(ActionOp::Swipe {
            dx: -200,
            dy: 0,
            steps: 8,
        }),
        "type" => Some(ActionOp::Type {
            text: String::new(),
            clear: false,
        }),
        "scroll" => Some(ActionOp::Scroll { dx: 0, dy: 400 }),
        s if s.starts_with("press:") => Some(ActionOp::Press {
            key: s["press:".len()..].to_string(),
        }),
        s if s.starts_with("keydown:") => Some(ActionOp::KeyDown {
            key: s["keydown:".len()..].to_string(),
        }),
        s if s.starts_with("keyup:") => Some(ActionOp::KeyUp {
            key: s["keyup:".len()..].to_string(),
        }),
        _ => None,
    }
}

/// Resolve placeholders once, failing before dispatch if a required parameter is missing.
fn substitute(input: &str, params: &BTreeMap<String, String>) -> Result<String, String> {
    let mut rest = input;
    while let Some((_, after)) = rest.split_once("{{") {
        let (key, tail) = after.split_once("}}").ok_or("unterminated recipe parameter")?;
        if !params.contains_key(key.trim()) {
            return Err(format!("missing recipe parameter '{}'", key.trim()));
        }
        rest = tail;
    }
    Ok(crate::api_tools::interpolate_vars(input, params))
}

fn parameterized_op(step: &RecipeStep, params: &BTreeMap<String, String>) -> Result<ActionOp, String> {
    let (action, inline) = step.action.split_once(':').unwrap_or((&step.action, ""));
    let value = || {
        if let Some(slot) = &step.param_slot {
            if slot.contains("{{") {
                substitute(slot, params)
            } else {
                params.get(slot).cloned().ok_or_else(|| format!("missing recipe parameter '{slot}'"))
            }
        } else if step.action.contains(':') {
            substitute(inline, params)
        } else {
            Err(format!("missing parameter slot for '{action}'"))
        }
    };
    match action {
        "type" | "type-clear" => Ok(ActionOp::Type {
            text: value()?,
            clear: action == "type-clear",
        }),
        "select" => Ok(ActionOp::Select { value: value()? }),
        "upload" => Ok(ActionOp::Upload {
            path: farsite_proto::format_display_path(&farsite_proto::normalize_os_path(&value()?)),
        }),
        "press" | "keydown" | "keyup" if step.action.contains(':') => {
            step_action_to_op(&format!("{action}:{}", substitute(inline, params)?))
                .ok_or_else(|| format!("unsupported replay action '{action}'"))
        }
        _ => step_action_to_op(&step.action)
            .ok_or_else(|| format!("unsupported replay action '{action}'")),
    }
}

fn replay_origin(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
}

impl ReplayReport {
    fn failed(steps_completed: usize, total_steps: usize, reason: impl Into<String>) -> Self {
        Self {
            replayed: false,
            steps_completed,
            total_steps,
            fallback_reason: Some(reason.into()),
        }
    }
}

/// Execute a verified recipe, rechecking the live origin and policy before each action.
#[allow(clippy::too_many_arguments)]
pub async fn replay_recipe_from_path(
    session: &mut crate::session_state::Session,
    engine: EngineKind,
    req: &IpcRequest,
    path: &Path,
    settle_timeout: Duration,
    sem_opts: SemanticOptions,
    max_tabs: usize,
    default_viewport: (u32, u32),
) -> Result<ReplayReport, ActionDiagnostic> {
    let ReplayInput { recipe, mut params } = load_replay_input(path)?;
    params.extend(session.env_vars.clone());
    let total_steps = recipe.steps.len();
    let Some(origin) = replay_origin(&recipe.origin) else {
        return Ok(ReplayReport::failed(0, total_steps, "invalid recipe origin"));
    };
    if total_steps == 0 {
        return Ok(ReplayReport::failed(0, total_steps, "empty recipe"));
    }
    if req.options.dry_run {
        return Ok(ReplayReport::failed(0, total_steps, "DRY_RUN: blocked replay"));
    }

    let initial_route = if recipe.route_template.contains("{{") {
        match substitute(&recipe.route_template, &params) {
            Ok(route) => Some(route),
            Err(reason) => return Ok(ReplayReport::failed(0, total_steps, reason)),
        }
    } else {
        None
    };

    // Session variables override optional recipe parameters. Resolve every step
    // before dispatch so a missing value cannot leave a partially executed recipe.
    let mut prepared = Vec::with_capacity(total_steps);
    for (idx, step) in recipe.steps.iter().enumerate() {
        let resolved = (|| {
            let op = parameterized_op(step, &params)?;
            let mut target = step.target.clone();
            target.name = target.name.as_deref().map(|name| substitute(name, &params)).transpose()?;
            let expected = step.expected_url_pattern.as_deref()
                .map(|pattern| substitute(pattern, &params)).transpose()?;
            Ok::<_, String>((op, target, expected))
        })();
        match resolved {
            Ok(step) => prepared.push(step),
            Err(reason) => return Ok(ReplayReport::failed(0, total_steps, format!("step {idx}: {reason}"))),
        }
    }

    let policy = session.net.policy();
    for (idx, (op, target, expected)) in prepared.iter().enumerate() {
        let mut tab = match EngineTab::from_session(session, engine) {
            Ok(tab) => tab,
            Err(d) => return Ok(ReplayReport::failed(idx, total_steps, d.message)),
        };
        if let Err(d) = tab.refresh_snapshot_checked(sem_opts).await {
            return Ok(ReplayReport::failed(idx, total_steps, d.message));
        }
        let current_url = tab.url();
        if replay_origin(&current_url).as_deref() != Some(&origin) {
            return Ok(ReplayReport::failed(idx, total_steps, format!("step {idx}: recipe origin mismatch")));
        }
        if idx == 0 && let Some(route) = &initial_route
            && !crate::wait::url_matches_glob(&current_url, route)
        {
            return Ok(ReplayReport::failed(0, total_steps, "parameterized route did not match"));
        }
        if let Err(reason) = policy.check("GET", &current_url) {
            return Ok(ReplayReport::failed(idx, total_steps, reason));
        }
        let region_pairs: Vec<(RegionSummary, Vec<SemanticNode>)> = tab.graph()
            .regions()
            .iter()
            .map(|r| (r.summary.clone(), r.nodes.clone()))
            .collect();
        let matched_ref = match resolve_target_fingerprint(&region_pairs, target) {
            RecipeMatch::Matched(sref) => sref,
            RecipeMatch::FallbackRequired { reason } => {
                return Ok(ReplayReport::failed(idx, total_steps, format!("step {idx}: {reason}")));
            }
        };

        let target_url = crate::middleware::resolve_target_frame_url(
            &tab.snapshot(), matched_ref, req.options.frame,
        );
        let Some(target_url) = target_url.filter(|url| replay_origin(url).as_deref() == Some(&origin)) else {
            return Ok(ReplayReport::failed(idx, total_steps, format!("step {idx}: target frame origin mismatch")));
        };
        if let Err(reason) = policy.check("GET", &target_url) {
            return Ok(ReplayReport::failed(idx, total_steps, reason));
        }

        let response = crate::dispatch::interact::dispatch_act(
            session, engine, req, matched_ref, op, None, sem_opts, settle_timeout, max_tabs,
            default_viewport,
        )
        .await;
        match response {
            IpcResponse::Error { diagnostic } | IpcResponse::Diff { diagnostic: Some(diagnostic), .. } => {
                return Ok(ReplayReport::failed(idx, total_steps, format!("step {idx}: {}", diagnostic.message)));
            }
            IpcResponse::Diff { .. } => {}
            _ => return Ok(ReplayReport::failed(idx, total_steps, format!("step {idx}: unexpected action response"))),
        }
        let tab = match EngineTab::from_session(session, engine) {
            Ok(tab) => tab,
            Err(d) => return Ok(ReplayReport::failed(idx, total_steps, d.message)),
        };
        let url = tab.url();
        if replay_origin(&url).as_deref() != Some(&origin) {
            return Ok(ReplayReport::failed(idx, total_steps, format!("step {idx}: navigation left recipe origin")));
        }
        if let Some(pattern) = expected
            && !crate::wait::url_matches_glob(&url, pattern)
            && normalize_route(&url).1 != *pattern
        {
            return Ok(ReplayReport::failed(idx, total_steps, format!("step {idx}: expected URL pattern did not match")));
        }
    }

    Ok(ReplayReport {
        replayed: true,
        steps_completed: total_steps,
        total_steps,
        fallback_reason: None,
    })
}


#[cfg(test)]
mod tests {
    //! Missing values and an origin mismatch must not cause unintended writes.
    use super::*;

    #[test]
    fn missing_recipe_param_fails_before_typing_and_values_are_not_expanded_twice() {
        let params = BTreeMap::from([("name".into(), "{{other}}".into())]);
        assert_eq!(substitute("Hello {{name}}", &params).unwrap(), "Hello {{other}}");
        assert!(substitute("{{missing}}", &params).is_err());
        assert!(substitute("\u{7b}\u{7b}name", &params).is_err());
    }

    #[test]
    fn recorded_type_and_url_parameters_are_resolved() {
        let recipe = serde_json::json!({
            "version": 1, "origin": "https://example.test", "route_template": "/",
            "params": {"name": "Alice", "id": "42"},
            "steps": [{
                "action": "type-clear:Hello {{name}}",
                "target": {"region_kind": "form", "role": "textbox"},
                "expected_url_pattern": "/users/{{id}}"
            }]
        });
        let input: ReplayInput = serde_json::from_value(recipe).unwrap();
        let step = &input.recipe.steps[0];
        assert_eq!(
            parameterized_op(step, &input.params).unwrap(),
            ActionOp::Type { text: "Hello Alice".into(), clear: true },
        );
        assert_eq!(substitute(step.expected_url_pattern.as_deref().unwrap(), &input.params).unwrap(), "/users/42");
    }

    #[test]
    fn replay_origin_verification_uses_scheme_host_and_port() {
        assert_eq!(replay_origin("https://EXAMPLE.test:443/a"), Some("https://example.test".into()));
        assert_ne!(replay_origin("https://example.test:444/a"), replay_origin("https://example.test/a"));
        assert_ne!(replay_origin("http://example.test/a"), replay_origin("https://example.test/a"));
        assert_eq!(replay_origin("file:///example.test"), None);
    }
}
