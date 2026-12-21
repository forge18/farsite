//! Zero-VLM geometric UI/accessibility audits (`audit ui`) and runtime wiring health checks (`audit wiring`).

use crate::map::is_interactive_ui;
use farsite_game_proto::{
    LogLevel, Rect, UiAuditIssue, UiAuditReport, UiState, WorldDiff, WorldHealthIssue,
    WorldHealthReport, WorldSnapshot,
};
use serde_json::Value;

/// Audit visible UI controls for missing labels, zero-size bounds, clipping, off-screen placement,
/// and overlapping interactive siblings.
pub fn audit_ui(snap: &WorldSnapshot) -> UiAuditReport {
    let mut issues = Vec::new();
    let (vw, vh) = (snap.viewport.0 as f32, snap.viewport.1 as f32);
    let visible: Vec<_> = snap
        .ui
        .iter()
        .filter(|n| {
            n.states.is_empty()
                || n.states.contains(&UiState::Visible)
                || n.states.contains(&UiState::Offscreen)
                || n.states.contains(&UiState::Enabled)
        })
        .collect();
    let parent_map: std::collections::HashMap<u64, Option<u64>> =
        snap.ui.iter().map(|n| (n.id, n.parent_id)).collect();
    let is_ancestor = |anc: u64, mut cur: Option<u64>| -> bool {
        for _ in 0..64 {
            match cur {
                Some(p) if p == anc => return true,
                Some(p) => cur = parent_map.get(&p).copied().flatten(),
                None => return false,
            }
        }
        false
    };

    for node in &visible {
        let target = snap.entity_ref(node.id);
        let interactive = is_interactive_ui(node);
        if interactive && node.name.as_deref().is_none_or(|s| s.trim().is_empty()) {
            issues.push(UiAuditIssue {
                code: "missing_label".into(),
                message: format!("interactive [{}] has no accessible name", node.role),
                target,
                other: None,
                rect: node.rect,
            });
        }
        let Some(r) = node.rect else {
            continue;
        };
        if interactive && (r.width <= 0.0 || r.height <= 0.0) {
            issues.push(UiAuditIssue {
                code: "zero_size".into(),
                message: format!("interactive [{}] has non-positive size", node.role),
                target,
                other: None,
                rect: Some(r),
            });
            continue;
        }
        if vw > 0.0 && vh > 0.0 {
            let completely_out = r.x + r.width <= 0.0 || r.y + r.height <= 0.0 || r.x >= vw || r.y >= vh;
            let partially_out = r.x < 0.0 || r.y < 0.0 || r.x + r.width > vw || r.y + r.height > vh;
            if completely_out {
                issues.push(UiAuditIssue {
                    code: "offscreen_ui".into(),
                    message: format!("UI [{}] is completely outside viewport", node.role),
                    target,
                    other: None,
                    rect: Some(r),
                });
            } else if partially_out {
                issues.push(UiAuditIssue {
                    code: "clipped_ui".into(),
                    message: format!("UI [{}] is clipped by viewport edge", node.role),
                    target,
                    other: None,
                    rect: Some(r),
                });
            }
        }
    }

    for i in 0..visible.len() {
        let a = visible[i];
        let (Some(ra), true) = (a.rect, is_interactive_ui(a)) else {
            continue;
        };
        for b in &visible[(i + 1)..] {
            if !is_interactive_ui(b)
                || is_ancestor(a.id, b.parent_id)
                || is_ancestor(b.id, a.parent_id)
            {
                continue;
            }
            let Some(rb) = b.rect else { continue };
            if overlap_area(ra, rb) > 4.0 {
                issues.push(UiAuditIssue {
                    code: "overlapping_ui".into(),
                    message: format!(
                        "interactive controls '{}' and '{}' overlap",
                        a.name.as_deref().unwrap_or(&a.role),
                        b.name.as_deref().unwrap_or(&b.role)
                    ),
                    target: snap.entity_ref(a.id),
                    other: Some(snap.entity_ref(b.id)),
                    rect: Some(ra),
                });
            }
        }
    }

    UiAuditReport {
        passed: issues.is_empty(),
        checked_nodes: visible.len(),
        issues,
    }
}

/// Detect common coding-agent game-dev failures: runtime errors, null reference properties,
/// zero-scale active entities, and zero-displacement after gameplay input.
pub fn audit_wiring(
    snap: &WorldSnapshot,
    last_diff: Option<&WorldDiff>,
    had_input: bool,
) -> WorldHealthReport {
    let mut issues = Vec::new();
    for log in snap.telemetry.logs.iter().filter(|l| l.level == LogLevel::Error) {
        issues.push(WorldHealthIssue {
            code: "runtime_error".into(),
            message: format!("[{}] {}", log.source, log.message),
            target: None,
        });
    }
    for entity in &snap.entities {
        let r = snap.entity_ref(entity.id);
        let s = entity.transform.scale;
        if entity.active && (s.x == 0.0 || s.y == 0.0 || s.z == 0.0) {
            issues.push(WorldHealthIssue {
                code: "zero_scale_entity".into(),
                message: format!("active entity '{}' has zero scale", entity.name),
                target: Some(r),
            });
        }
        for (k, v) in &entity.properties {
            if matches!(v, Value::Null) && looks_like_ref_key(k) {
                issues.push(WorldHealthIssue {
                    code: "null_property_ref".into(),
                    message: format!("entity '{}' has unassigned ref property '{k}'", entity.name),
                    target: Some(r),
                });
            }
        }
    }
    if had_input && last_diff.is_some_and(|d| d.no_effect) {
        issues.push(WorldHealthIssue {
            code: "zero_displacement_under_input".into(),
            message: "diagnostic: input produced no observable scene, UI, or property diff (transient effects or uninspected state are not captured in snapshots)".into(),
            target: None,
        });
    }
    let blocking = issues
        .iter()
        .any(|i| i.code != "zero_displacement_under_input");
    WorldHealthReport {
        healthy: !blocking,
        issues,
    }
}

fn overlap_area(a: Rect, b: Rect) -> f32 {
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    if x1 <= x0 || y1 <= y0 {
        0.0
    } else {
        (x1 - x0) * (y1 - y0)
    }
}

fn looks_like_ref_key(key: &str) -> bool {
    let k = key.to_ascii_lowercase();
    // Stock engine nodes legitimately leave built-in `script` / `material` overrides unset (`null`).
    if matches!(k.as_str(), "script" | "material") {
        return false;
    }
    ["ref", "target", "script", "material", "mesh", "camera", "prefab", "scene", "controller"]
        .iter()
        .any(|needle| k.contains(needle))
}
