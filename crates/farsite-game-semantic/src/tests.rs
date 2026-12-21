use super::*;
use farsite_game_proto::{
    CompareOp, FindGameQuery, LogEntry, LogLevel, Rect, Transform3D, UiNode, UiState, Vec3,
    WorldEntity, WorldSnapshot, ZoomScope,
};
use serde_json::json;
use std::collections::BTreeMap;

fn sample_snapshot() -> WorldSnapshot {
    let mut snap = WorldSnapshot::empty("Arena", 1, 10);
    snap.ui = vec![
        UiNode {
            id: 1, parent_id: None, role: "button".into(), name: Some("Play".into()),
            value: None, rect: Some(Rect { x: 10.0, y: 10.0, width: 100.0, height: 40.0 }),
            states: vec![UiState::Visible, UiState::Enabled], actions: vec!["click".into()],
        },
        UiNode {
            id: 2, parent_id: None, role: "button".into(), name: None,
            value: None, rect: Some(Rect { x: 50.0, y: 20.0, width: 100.0, height: 40.0 }),
            states: vec![UiState::Visible], actions: vec!["click".into()],
        },
    ];
    let mut props = BTreeMap::new();
    props.insert("hp".into(), json!(100));
    props.insert("target_ref".into(), json!(null));
    snap.entities = vec![
        WorldEntity {
            id: 10, parent_id: None, name: "Player".into(), kind: "CharacterBody3D".into(),
            path: "/root/Player".into(), tags: vec!["player".into()], components: vec!["Health".into()],
            active: true, transform: Transform3D::default(), screen_rect: None,
            in_frustum: true, distance_to_camera: Some(5.0), properties: props,
        },
        WorldEntity {
            id: 11, parent_id: None, name: "Goblin".into(), kind: "Enemy".into(),
            path: "/root/Goblin".into(), tags: vec!["hostile".into()], components: vec![],
            active: true, transform: Transform3D { position: Vec3 { x: 12.0, y: 0.0, z: 0.0 }, ..Default::default() },
            screen_rect: None, in_frustum: false, distance_to_camera: Some(12.0), properties: BTreeMap::new(),
        },
    ];
    snap
}

#[test]
fn map_clusters_entities_and_zoom_filters_by_frustum_and_radius() {
    let snap = sample_snapshot();
    let map = build_world_map(&snap);
    assert_eq!(map.entity_count, 2);
    assert_eq!(map.clusters.len(), 2);
    assert!(!map.health.healthy);
    assert!(format_map_compact(&map).contains("scene: Arena"));

    let frustum = zoom_snapshot(&snap, &ZoomScope::Frustum).unwrap();
    assert_eq!(frustum.entities.len(), 1);
    let near = zoom_snapshot(&snap, &ZoomScope::Radius { meters: 6.0 }).unwrap();
    assert_eq!(near.entities.len(), 1);
}

#[test]
fn find_supports_strict_spatial_near_and_rejects_stale_refs() {
    let snap = sample_snapshot();
    let player_ref = snap.entity_ref(10);
    let hits = find_targets(&snap, &FindGameQuery {
        query: "Goblin".into(), near: Some(player_ref), within: Some(15.0), strict: true, ..Default::default()
    }).unwrap();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0].r#ref.entity_id, 11);

    let stale = farsite_game_proto::EntityRef::new(1, 9, 10);
    assert!(find_targets(&snap, &FindGameQuery { near: Some(stale), ..Default::default() }).is_err());
}

#[test]
fn diff_tracks_movement_properties_ui_and_errors() {
    let before = sample_snapshot();
    let mut after = before.clone();
    after.clock.tick = 11;
    after.entities[0].transform.position.x = 3.5;
    after.entities[0].properties.insert("hp".into(), json!(80));
    after.ui[0].value = Some("Started".into());
    after.telemetry.logs.push(LogEntry {
        seq: 1, timestamp_ms: 100, level: LogLevel::Error, source: "ai".into(), message: "null ref".into(), stack: None,
    });
    let diff = diff_snapshots(&before, &after, 0.01);
    assert!(!diff.no_effect);
    assert_eq!(diff.moved.len(), 1);
    assert_eq!(diff.property_changes.len(), 1);
    assert_eq!(diff.ui_changes.len(), 1);
    assert_eq!(diff.errors_appeared.len(), 1);
    assert!(compare_value(&json!(80), CompareOp::Lt, &json!(100)));
}

#[test]
fn ui_and_wiring_audits_catch_overlaps_missing_labels_and_stuck_input() {
    let snap = sample_snapshot();
    let ui_report = audit_ui(&snap);
    assert!(!ui_report.passed);
    assert!(ui_report.issues.iter().any(|i| i.code == "missing_label"));
    assert!(ui_report.issues.iter().any(|i| i.code == "overlapping_ui"));

    let no_op = diff_snapshots(&snap, &snap, 0.01);
    let wiring = audit_wiring(&snap, Some(&no_op), true);
    assert!(wiring.issues.iter().any(|i| i.code == "null_property_ref"));
    assert!(wiring.issues.iter().any(|i| i.code == "zero_displacement_under_input"));
    assert!(!wiring.healthy);

    // Zero-displacement alone is diagnostic/advisory and must not mark a clean scene unhealthy.
    let mut clean = WorldSnapshot::empty("Clean", 1, 1);
    clean.entities.push(WorldEntity {
        id: 1,
        parent_id: None,
        name: "Hero".into(),
        kind: "Player".into(),
        path: "/Hero".into(),
        tags: Vec::new(),
        components: Vec::new(),
        active: true,
        transform: Transform3D::default(),
        screen_rect: None,
        in_frustum: true,
        distance_to_camera: Some(1.0),
        properties: BTreeMap::new(),
    });
    let clean_wiring = audit_wiring(&clean, Some(&no_op), true);
    assert!(clean_wiring.issues.iter().any(|i| i.code == "zero_displacement_under_input"));
    assert!(clean_wiring.healthy);
}
