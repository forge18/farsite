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

    let before_entities: HashMap<u64, _> = before.entities.iter().map(|e| (e.id, e)).collect();
    let after_entities: HashMap<u64, _> = after.entities.iter().map(|e| (e.id, e)).collect();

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

    let before_ui: HashMap<u64, _> = before.ui.iter().map(|u| (u.id, u)).collect();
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
            }
        }
    }

    let max_before_seq = before.telemetry.logs.iter().map(|l| l.seq).max().unwrap_or(0);
    let errors_appeared: Vec<_> = after
        .telemetry
        .logs
        .iter()
        .filter(|l| l.seq > max_before_seq && l.level == LogLevel::Error)
        .cloned()
        .collect();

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
    match op {
        CompareOp::Eq => actual == expected,
        CompareOp::Ne => actual != expected,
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
