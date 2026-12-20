//! Bookend `T_before -> T_after` causal diffing and predicate comparison for `wait`/`assert`.

use farsite_game_proto::{
    CompareOp, EntityMoveDelta, LogLevel, PropertyDelta, UiChange, WorldDiff, WorldSnapshot,
};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::fmt::Write as _;

/// Compute a causal `WorldDiff` between bookend snapshots `before` and `after`.
pub fn diff_snapshots(before: &WorldSnapshot, after: &WorldSnapshot, move_epsilon: f32) -> WorldDiff {
    let scene_changed = (before.scene != after.scene)
        .then(|| (before.scene.clone(), after.scene.clone()));

    let same_epoch = before.scene_epoch == after.scene_epoch;
    let before_entities: HashMap<u64, _> = if same_epoch {
        before.entities.iter().map(|e| (e.id, e)).collect()
    } else {
        HashMap::new()
    };
    let after_entities: HashMap<u64, _> = if same_epoch {
        after.entities.iter().map(|e| (e.id, e)).collect()
    } else {
        HashMap::new()
    };

    let mut spawned = Vec::new();
    let mut despawned = Vec::new();
    let mut moved = Vec::new();
    let mut property_changes = Vec::new();

    for e in &after.entities {
        let r = after.entity_ref(e.id);
        match before_entities.get(&e.id) {
            None => spawned.push(r),
            Some(prev) => {
                let displacement = prev.transform.position.distance_to(e.transform.position);
                if displacement > move_epsilon {
                    moved.push(EntityMoveDelta {
                        r#ref: r,
                        name: e.name.clone(),
                        from: prev.transform.position,
                        to: e.transform.position,
                        displacement,
                    });
                }
                for (k, after_val) in &e.properties {
                    let prev_val = prev.properties.get(k).cloned().unwrap_or(Value::Null);
                    if &prev_val != after_val {
                        property_changes.push(PropertyDelta {
                            r#ref: r,
                            key: k.clone(),
                            before: prev_val,
                            after: after_val.clone(),
                        });
                    }
                }
                for (k, prev_val) in &prev.properties {
                    if !e.properties.contains_key(k) {
                        property_changes.push(PropertyDelta {
                            r#ref: r,
                            key: k.clone(),
                            before: prev_val.clone(),
                            after: Value::Null,
                        });
                    }
                }
            }
        }
    }
    for e in &before.entities {
        if !after_entities.contains_key(&e.id) {
            despawned.push(before.entity_ref(e.id));
        }
    }

    let before_ui: HashMap<u64, _> = if same_epoch {
        before.ui.iter().map(|u| (u.id, u)).collect()
    } else {
        HashMap::new()
    };
    let after_ui: HashMap<u64, _> = if same_epoch {
        after.ui.iter().map(|u| (u.id, u)).collect()
    } else {
        HashMap::new()
    };
    let mut ui_changes = Vec::new();
    for u in &after.ui {
        let r = after.entity_ref(u.id);
        match before_ui.get(&u.id) {
            None => ui_changes.push(UiChange {
                r#ref: r,
                role: u.role.clone(),
                field: "added".into(),
                before: Value::Null,
                after: json!(u.name.as_deref().unwrap_or("")),
            }),
            Some(prev) => {
                if prev.name != u.name {
                    ui_changes.push(UiChange {
                        r#ref: r,
                        role: u.role.clone(),
                        field: "name".into(),
                        before: json!(prev.name),
                        after: json!(u.name),
                    });
                }
                if prev.value != u.value {
                    ui_changes.push(UiChange {
                        r#ref: r,
                        role: u.role.clone(),
                        field: "value".into(),
                        before: json!(prev.value),
                        after: json!(u.value),
                    });
                }
                if prev.states != u.states {
                    ui_changes.push(UiChange {
                        r#ref: r,
                        role: u.role.clone(),
                        field: "states".into(),
                        before: json!(prev.states),
                        after: json!(u.states),
                    });
                }
                if rects_differ(prev.rect, u.rect, move_epsilon) {
                    ui_changes.push(UiChange {
                        r#ref: r,
                        role: u.role.clone(),
                        field: "rect".into(),
                        before: json!(prev.rect),
                        after: json!(u.rect),
                    });
                }
            }
        }
    }
    for u in &before.ui {
        if !after_ui.contains_key(&u.id) {
            ui_changes.push(UiChange {
                r#ref: before.entity_ref(u.id),
                role: u.role.clone(),
                field: "removed".into(),
                before: json!(u.name.as_deref().unwrap_or("")),
                after: Value::Null,
            });
        }
    }

    let max_before_seq = before.telemetry.logs.iter().map(|l| l.seq).max().unwrap_or(0);
    let errors_appeared: Vec<_> = if max_before_seq > 0 {
        after
            .telemetry
            .logs
            .iter()
            .filter(|l| l.seq > max_before_seq && l.level == LogLevel::Error)
            .cloned()
            .collect()
    } else {
        after
            .telemetry
            .logs
            .iter()
            .skip(before.telemetry.logs.len())
            .filter(|l| l.level == LogLevel::Error)
            .cloned()
            .collect()
    };

    let no_effect = scene_changed.is_none()
        && spawned.is_empty()
        && despawned.is_empty()
        && moved.is_empty()
        && property_changes.is_empty()
        && ui_changes.is_empty()
        && errors_appeared.is_empty();

    WorldDiff {
        from_tick: before.clock.tick,
        to_tick: after.clock.tick,
        scene_changed,
        spawned,
        despawned,
        moved,
        property_changes,
        ui_changes,
        errors_appeared,
        no_effect,
    }
}

pub fn format_diff_compact(diff: &WorldDiff) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "diff t{} -> t{}", diff.from_tick, diff.to_tick);
    if diff.no_effect {
        let _ = writeln!(out, "  (no effect)");
        return out;
    }
    if let Some((from, to)) = &diff.scene_changed {
        let _ = writeln!(out, "  scene: {from} -> {to}");
    }
    for r in &diff.spawned {
        let _ = writeln!(out, "  + spawned {r}");
    }
    for r in &diff.despawned {
        let _ = writeln!(out, "  - despawned {r}");
    }
    for m in &diff.moved {
        let _ = writeln!(
            out,
            "  ~ moved {} ({}) d={:.2}m -> ({:.1},{:.1},{:.1})",
            m.r#ref, m.name, m.displacement, m.to.x, m.to.y, m.to.z
        );
    }
    for p in &diff.property_changes {
        let _ = writeln!(out, "  ~ {}.{} = {} -> {}", p.r#ref, p.key, p.before, p.after);
    }
    for u in &diff.ui_changes {
        let _ = writeln!(out, "  ~ ui {} [{}].{}: {} -> {}", u.r#ref, u.role, u.field, u.before, u.after);
    }
    for e in &diff.errors_appeared {
        let _ = writeln!(out, "  ! error [{}]: {}", e.source, e.message);
    }
    out
}

/// Evaluate a typed comparison predicate used by `wait` and `assert`.
pub fn compare_value(actual: &Value, op: CompareOp, expected: &Value) -> bool {
    let eq_vals = |a: &Value, b: &Value| -> bool {
        if a == b {
            return true;
        }
        if let (Some(fa), Some(fb)) = (a.as_f64(), b.as_f64()) {
            return (fa - fb).abs() <= f64::EPSILON * fa.abs().max(fb.abs()).max(1.0);
        }
        false
    };
    match op {
        CompareOp::Eq => eq_vals(actual, expected),
        CompareOp::Ne => !eq_vals(actual, expected),
        CompareOp::Contains => match (actual.as_str(), expected.as_str()) {
            (Some(a), Some(e)) => a.to_ascii_lowercase().contains(&e.to_ascii_lowercase()),
            _ => false,
        },
        CompareOp::Lt | CompareOp::Le | CompareOp::Gt | CompareOp::Ge => {
            let (Some(a), Some(e)) = (actual.as_f64(), expected.as_f64()) else {
                return false;
            };
            match op {
                CompareOp::Lt => a < e,
                CompareOp::Le => a <= e,
                CompareOp::Gt => a > e,
                CompareOp::Ge => a >= e,
                _ => false,
            }
        }
    }
}

fn rects_differ(
    a: Option<farsite_game_proto::Rect>,
    b: Option<farsite_game_proto::Rect>,
    eps: f32,
) -> bool {
    match (a, b) {
        (None, None) => false,
        (Some(ra), Some(rb)) => {
            (ra.x - rb.x).abs() > eps
                || (ra.y - rb.y).abs() > eps
                || (ra.width - rb.width).abs() > eps
                || (ra.height - rb.height).abs() > eps
        }
        _ => true,
    }
}
