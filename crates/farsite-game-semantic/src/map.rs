//! Skeleton-and-drill `map` and `zoom` over `WorldSnapshot`.

use crate::audit::audit_wiring;
use farsite_game_proto::{
    DiagnosticCode, EntityCluster, GameDiagnostic, UiNode, UiState, UiSummaryItem, Vec3,
    WorldMap, WorldSnapshot, WorldZoomView, ZoomScope,
};
use std::collections::BTreeMap;
use std::fmt::Write as _;

/// Build a token-minimal dual-tree summary of UI controls, clustered world entities, and health.
pub fn build_world_map(snap: &WorldSnapshot) -> WorldMap {
    let ui: Vec<UiSummaryItem> = snap
        .ui
        .iter()
        .filter(|n| is_interactive_ui(n) || n.name.as_deref().is_some_and(|s| !s.trim().is_empty()))
        .take(32)
        .map(|n| UiSummaryItem {
            r#ref: snap.entity_ref(n.id),
            role: n.role.clone(),
            name: n.name.clone(),
            rect: n.rect,
            interactive: is_interactive_ui(n),
        })
        .collect();

    let mut grouped: BTreeMap<String, EntityCluster> = BTreeMap::new();
    for entity in &snap.entities {
        let entry = grouped.entry(entity.kind.clone()).or_insert_with(|| EntityCluster {
            kind: entity.kind.clone(),
            count: 0,
            in_frustum: 0,
            nearest_distance: None,
            sample_ref: Some(snap.entity_ref(entity.id)),
        });
        entry.count += 1;
        if entity.in_frustum {
            entry.in_frustum += 1;
        }
        if let Some(d) = entity.distance_to_camera {
            let closer = entry.nearest_distance.is_none_or(|cur| d < cur);
            if closer {
                entry.nearest_distance = Some(d);
                entry.sample_ref = Some(snap.entity_ref(entity.id));
            }
        }
    }

    let mut clusters: Vec<EntityCluster> = grouped.into_values().collect();
    clusters.sort_by(|a, b| b.count.cmp(&a.count).then_with(|| a.kind.cmp(&b.kind)));

    WorldMap {
        scene: snap.scene.clone(),
        scene_epoch: snap.scene_epoch,
        tick: snap.clock.tick,
        paused: snap.clock.paused,
        viewport: snap.viewport,
        ui_count: snap.ui.len(),
        entity_count: snap.entities.len(),
        ui,
        clusters,
        health: audit_wiring(snap, None, false),
    }
}

/// Drill into a specific slice of `WorldSnapshot` (`ui`, `frustum`, `radius`, or `@ref` subtree).
pub fn zoom_snapshot(
    snap: &WorldSnapshot,
    scope: &ZoomScope,
) -> Result<WorldZoomView, GameDiagnostic> {
    let mut ui = Vec::new();
    let mut entities = Vec::new();
    let label = match scope {
        ZoomScope::Ui => {
            for node in &snap.ui {
                ui.push((snap.entity_ref(node.id), node.clone()));
            }
            "ui".to_string()
        }
        ZoomScope::Frustum => {
            for entity in snap.entities.iter().filter(|e| e.in_frustum) {
                entities.push((snap.entity_ref(entity.id), entity.clone()));
            }
            "frustum".to_string()
        }
        ZoomScope::Radius { meters } => {
            let origin = snap
                .camera
                .as_ref()
                .map(|c| c.transform.position)
                .unwrap_or(Vec3::ZERO);
            for entity in &snap.entities {
                let d = entity
                    .distance_to_camera
                    .unwrap_or_else(|| origin.distance_to(entity.transform.position));
                if d <= *meters {
                    entities.push((snap.entity_ref(entity.id), entity.clone()));
                }
            }
            format!("radius:{meters}m")
        }
        ZoomScope::Entity { target } => {
            if !target.matches_snapshot(snap) {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::StaleRef,
                    message: format!("stale zoom target {target}"),
                    target: Some(*target),
                });
            }
            if let Some(root) = snap.entities.iter().find(|e| e.id == target.entity_id) {
                let mut queue = std::collections::VecDeque::from([root.id]);
                let mut seen = std::collections::HashSet::from([root.id]);
                entities.push((*target, root.clone()));
                while let Some(pid) = queue.pop_front() {
                    for child in snap.entities.iter().filter(|e| e.parent_id == Some(pid)) {
                        if seen.insert(child.id) {
                            entities.push((snap.entity_ref(child.id), child.clone()));
                            queue.push_back(child.id);
                        }
                    }
                }
            } else if let Some(root_ui) = snap.ui.iter().find(|u| u.id == target.entity_id) {
                let mut queue = std::collections::VecDeque::from([root_ui.id]);
                let mut seen = std::collections::HashSet::from([root_ui.id]);
                ui.push((*target, root_ui.clone()));
                while let Some(pid) = queue.pop_front() {
                    for child in snap.ui.iter().filter(|u| u.parent_id == Some(pid)) {
                        if seen.insert(child.id) {
                            ui.push((snap.entity_ref(child.id), child.clone()));
                            queue.push_back(child.id);
                        }
                    }
                }
            } else {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: format!("entity {target} not found in snapshot"),
                    target: Some(*target),
                });
            }
            target.to_string()
        }
    };

    Ok(WorldZoomView {
        scene: snap.scene.clone(),
        tick: snap.clock.tick,
        scope: label,
        ui,
        entities,
    })
}

pub fn format_map_compact(map: &WorldMap) -> String {
    let mut out = String::new();
    let state = if map.paused { "paused" } else { "running" };
    let _ = writeln!(
        out,
        "scene: {} (s{}:t{}, {state}, {}x{}) ui={} entities={}",
        map.scene,
        map.scene_epoch,
        map.tick,
        map.viewport.0,
        map.viewport.1,
        map.ui_count,
        map.entity_count
    );
    if !map.health.healthy {
        let _ = writeln!(out, "health: {} issue(s)", map.health.issues.len());
        for issue in map.health.issues.iter().take(5) {
            let _ = writeln!(out, "  ! [{}] {}", issue.code, issue.message);
        }
    }
    if !map.ui.is_empty() {
        let _ = writeln!(out, "ui:");
        for item in &map.ui {
            let name = item.name.as_deref().unwrap_or("");
            let _ = writeln!(out, "  {} [{}] {name}", item.r#ref, item.role);
        }
    }
    if !map.clusters.is_empty() {
        let _ = writeln!(out, "world:");
        for c in &map.clusters {
            let near = c
                .nearest_distance
                .map(|d| format!(" nearest={d:.1}m"))
                .unwrap_or_default();
            let sample = c.sample_ref.map(|r| format!(" {r}")).unwrap_or_default();
            let _ = writeln!(
                out,
                "  {} x{} (frustum={}){near}{sample}",
                c.kind, c.count, c.in_frustum
            );
        }
    }
    out
}

pub fn format_zoom_compact(view: &WorldZoomView) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "zoom [{}] scene={} tick={}", view.scope, view.scene, view.tick);
    for (r, node) in &view.ui {
        let name = node.name.as_deref().unwrap_or("");
        let val = node.value.as_deref().map(|v| format!(" val={v:?}")).unwrap_or_default();
        let _ = writeln!(out, "  ui {r} [{}] {name}{val}", node.role);
    }
    for (r, entity) in &view.entities {
        let p = entity.transform.position;
        let _ = writeln!(
            out,
            "  world {r} [{}] {} pos=({:.1},{:.1},{:.1})",
            entity.kind, entity.name, p.x, p.y, p.z
        );
    }
    out
}

pub(crate) fn is_interactive_ui(node: &UiNode) -> bool {
    !node.actions.is_empty()
        || node.states.contains(&UiState::Editable)
        || matches!(
            node.role.to_ascii_lowercase().as_str(),
            "button" | "checkbox" | "slider" | "textbox" | "textinput" | "tab" | "menuitem"
                | "combobox" | "toggle" | "link" | "spinbutton"
        )
}
