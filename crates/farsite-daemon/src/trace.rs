//! Session trace recorder, PII-free `export --recipe`, and verified native-speed `replay`.

use crate::engine_tab::EngineTab;
use farsite_cache::{RecipeMatch, RouteCache, normalize_route, resolve_target_fingerprint};
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, EngineKind, IpcRequest, IpcResponse, Recipe,
    RecipeStep, RegionSummary, SemanticNode, SnapshotRef, TargetFingerprint,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use std::path::Path;
use std::time::Duration;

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
        ActionOp::Type { .. } => ("type".to_string(), Some("input_value".to_string())),
        ActionOp::Select { .. } | ActionOp::SelectMultiple { .. } => ("select".to_string(), Some("option_value".to_string())),
        ActionOp::Scroll { .. } => ("scroll".to_string(), None),
        ActionOp::Upload { .. } | ActionOp::UploadFiles { .. } => {
            ("upload".to_string(), Some("file_path".to_string()))
        }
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

/// Load and parse a [`Recipe`] JSON file from disk.
pub fn load_recipe_from_path(path: &Path) -> Result<Recipe, ActionDiagnostic> {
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

/// Execute a verified [`Recipe`] across any engine adapter, failing closed with `fallback_reason` on drift.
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
    let recipe = load_recipe_from_path(path)?;
    EngineTab::from_session(session, engine)?;

    let total_steps = recipe.steps.len();
    for (idx, step) in recipe.steps.iter().enumerate() {
        let region_pairs: Vec<(RegionSummary, Vec<SemanticNode>)> =
            EngineTab::from_session(session, engine)?
                .graph()
                .regions()
                .iter()
                .map(|r| (r.summary.clone(), r.nodes.clone()))
                .collect();

        let matched_ref = match resolve_target_fingerprint(&region_pairs, &step.target) {
            RecipeMatch::Matched(sref) => sref,
            RecipeMatch::FallbackRequired { reason } => {
                return Ok(ReplayReport {
                    replayed: false,
                    steps_completed: idx,
                    total_steps,
                    fallback_reason: Some(format!("step {idx}: {reason}")),
                });
            }
        };

        let Some(op) = step_action_to_op(&step.action) else {
            return Ok(ReplayReport {
                replayed: false,
                steps_completed: idx,
                total_steps,
                fallback_reason: Some(format!("unsupported replay action '{}'", step.action)),
            });
        };

        let response = crate::dispatch::interact::dispatch_act(
            session,
            engine,
            req,
            matched_ref,
            &op,
            None,
            sem_opts,
            settle_timeout,
            max_tabs,
            default_viewport,
        )
        .await;
        if let IpcResponse::Error { diagnostic: d }
        | IpcResponse::Diff {
            diagnostic: Some(d),
            ..
        } = response
        {
            return Ok(ReplayReport {
                replayed: false,
                steps_completed: idx,
                total_steps,
                fallback_reason: Some(format!("step {idx}: {}", d.message)),
            });
        }
    }

    Ok(ReplayReport {
        replayed: true,
        steps_completed: total_steps,
        total_steps,
        fallback_reason: None,
    })
}
