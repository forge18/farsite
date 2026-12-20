//! Wire regressions guard against stale-ref aliasing, dropped action options, and old JSON failing to decode.
use super::*;
use serde_json::json;

#[test]
fn response_failure_finds_wrapped_expectation_and_batch_failures() {
    for value in [
        json!({"expectations": [{"passed": false}]}),
        json!({"result": {"failed": true}, "capture": {}}),
        json!({"metadata": {"listen": {"wrapped": {"failed": true}}}}),
        json!({"steps": [{"ok": false}], "all_ok": false}),
    ] {
        assert!(IpcResponse::Json { value }.is_failure());
    }
    let net_list = json!({"requests": [{"id": 1, "url": "https://example.com/favicon.ico", "failed": true, "status": 0}]});
    assert!(!IpcResponse::Json { value: net_list }.is_failure());
}

#[test]
fn snapshot_ref_roundtrip() {
    let r = SnapshotRef::new(4, 12);
    assert_eq!(r.to_string(), "@g4:e12");
    assert_eq!("@g4:e12".parse::<SnapshotRef>().unwrap(), r);
    assert!(r.is_fresh(4));
    assert!(!r.is_fresh(5));

    let json = serde_json::to_string(&r).unwrap();
    assert_eq!(json, "\"@g4:e12\"");
    let back: SnapshotRef = serde_json::from_str(&json).unwrap();
    assert_eq!(back, r);
}

#[test]
fn snapshot_ref_rejects_malformed() {
    for bad in ["e12", "@g4", "@g:e12", "@g4:e", "g4:e12", "@g-1:e2"] {
        assert!(
            bad.parse::<SnapshotRef>().is_err(),
            "expected err for {bad}"
        );
    }
}

#[test]
fn qualified_refs_roundtrip_all_optional_prefixes() {
    for (wire, tab_id, doc_epoch) in [
        ("@g4:e12", None, None),
        ("@t7:g4:e12", Some(7), None),
        ("@d3:g4:e12", None, Some(3)),
        ("@t7:d3:g4:e12", Some(7), Some(3)),
        ("@t0:d0:g4:e12", Some(0), Some(0)),
    ] {
        let target: SnapshotRef = wire.parse().unwrap();
        assert_eq!(target.tab_id, tab_id);
        assert_eq!(target.doc_epoch, doc_epoch);
        assert_eq!(target.generation, 4);
        assert_eq!(target.node_id, 12);
        assert_eq!(target.to_string(), wire);
        let value = serde_json::to_value(target).unwrap();
        assert_eq!(value, json!(wire));
        assert_eq!(
            serde_json::from_value::<SnapshotRef>(value).unwrap(),
            target
        );
    }
}

#[test]
fn qualified_refs_reject_malformed_prefixes() {
    for bad in [
        "@t:g4:e12",
        "@t-1:g4:e12",
        "@d:g4:e12",
        "@t7:d3:d4:g4:e12",
        "@t7:t8:g4:e12",
        "@t7:d3:g4:e12:extra",
        "@d3:t7:g4:e12",
    ] {
        assert!(
            bad.parse::<SnapshotRef>().is_err(),
            "expected err for {bad}"
        );
    }
}

#[test]
fn legacy_click_actions_default_new_options() {
    let click: ActionOp = serde_json::from_value(json!({"op": "click"})).unwrap();
    assert_eq!(
        click,
        ActionOp::Click {
            modifiers: vec![],
            force: false,
            trial: false,
            button: None,
            click_count: None,
        }
    );
    let click_at: ActionOp =
        serde_json::from_value(json!({"op": "click_at", "x": 12.0, "y": 8.0})).unwrap();
    assert_eq!(
        click_at,
        ActionOp::ClickAt {
            x: 12.0,
            y: 8.0,
            modifiers: vec![],
            force: false,
            trial: false,
            button: None,
            click_count: None,
        }
    );
}

#[test]
fn click_action_options_survive_wire_roundtrip() {
    for op in ["click", "click_at"] {
        let mut wire = json!({
            "op": op, "modifiers": ["Alt", "Shift"],
            "force": true, "trial": true, "button": "right", "click_count": 2
        });
        if op == "click_at" {
            wire["x"] = json!(12.0);
            wire["y"] = json!(8.0);
        }
        let action: ActionOp = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(action).unwrap(), wire);
    }
}

#[test]
fn new_input_operations_survive_wire_roundtrip() {
    for wire in [
        json!({"type": "mouse", "op": {"op": "click", "x": 1.0, "y": 2.0,
            "button": "left", "click_count": 2, "modifiers": ["Shift"]}}),
        json!({"type": "mouse", "op": {"op": "double_click", "x": 1.0, "y": 2.0, "button": "left"}}),
        json!({"type": "touch", "op": {"op": "tap", "x": 1.0, "y": 2.0}}),
        json!({"type": "touch", "op": {"op": "pinch", "x": 1.0, "y": 2.0,
            "start_distance": 4.0, "end_distance": 8.0, "steps": 2, "angle_deg": 90.0}}),
        json!({"type": "file_chooser", "op": {"op": "set", "paths": ["a.txt"]}}),
        json!({"type": "file_chooser", "op": {"op": "clear"}}),
        json!({"type": "file_chooser", "op": {"op": "status"}}),
    ] {
        let command: IpcCommand = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(command).unwrap(), wire);
    }
    let values = vec!["a".into(), "b".into()];
    let action = ActionOp::SelectMultiple { values };
    assert_eq!(
        serde_json::to_value(&action).unwrap(),
        json!({"op": "select_multiple", "values": ["a", "b"]})
    );
    assert_eq!(
        serde_json::from_value::<ActionOp>(serde_json::to_value(&action).unwrap()).unwrap(),
        action
    );
}

#[test]
fn legacy_snapshot_defaults_identity_and_modern_node_fields() {
    let snapshot: PageSnapshot = serde_json::from_value(json!({
        "url": "https://example.test/", "title": "Example", "generation": 1,
        "engine": "chrome", "viewport": [800, 600],
        "nodes": [{
            "id": 2, "tag": "button", "role": "button",
            "opacity": 1.0, "offscreen": false, "untrusted_content": false
        }]
    }))
    .unwrap();
    assert_eq!((snapshot.tab_id, snapshot.doc_epoch), (0, 0));
    let node = &snapshot.nodes[0];
    assert_eq!(node.frame_id, 0);
    assert_eq!(node.aria_level, None);
    assert_eq!(node.aria_controls, None);
    assert_eq!(node.aria_owns, None);
    assert_eq!(node.aria_activedescendant, None);
    assert_eq!(node.aria_describedby, None);
    assert_eq!(node.aria_errormessage, None);
    assert!(!node.is_modal_top_layer && !node.is_popover_open && !node.is_content_editable);
    assert_eq!(snapshot.node_ref(2), SnapshotRef::new(1, 2));
}

#[test]
fn modern_node_fields_and_states_survive_wire_roundtrip() {
    let wire = json!({
        "id": 2, "parent_id": null, "tag": "div", "role": "treeitem",
        "frame_id": 4, "aria_level": 2, "aria_controls": "a", "aria_owns": "b",
        "aria_activedescendant": "c", "aria_describedby": "d", "aria_errormessage": "e",
        "is_modal_top_layer": true, "is_popover_open": true, "is_content_editable": true,
        "opacity": 1.0, "offscreen": false, "untrusted_content": false,
        "states": ["inert", "mixed", "pressed"], "attrs": [], "text": "", "listeners": []
    });
    let node: RawNode = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(
        node.states,
        vec![NodeState::Inert, NodeState::Mixed, NodeState::Pressed]
    );
    assert_eq!(serde_json::to_value(node).unwrap(), wire);
}

#[test]
fn legacy_map_and_find_default_identity_fields() {
    let map: RegionMap = serde_json::from_value(json!({
        "url": "https://example.test/", "title": "Example", "generation": 1, "regions": []
    }))
    .unwrap();
    assert_eq!((map.tab_id, map.doc_epoch), (0, 0));
    let query: FindQuery = serde_json::from_value(json!({})).unwrap();
    assert_eq!(query, FindQuery::default());
    let query: FindQuery = serde_json::from_value(json!({"frame_id": 7})).unwrap();
    assert_eq!(query.frame_id, Some(7));
}

#[test]
fn region_id_roundtrip() {
    let id = RegionId(3);
    assert_eq!(id.to_string(), "r3");
    assert_eq!("r3".parse::<RegionId>().unwrap(), id);
    assert!("x3".parse::<RegionId>().is_err());
}

#[test]
fn ipc_request_roundtrip() {
    let req = IpcRequest {
        options: RequestOptions {
            session: Some("work".into()),
            dry_run: true,
            confirm_writes: true,
            clear_overlays: false,
            ..RequestOptions::default()
        },
        command: IpcCommand::Act {
            target: SnapshotRef::new(2, 9),
            action: ActionOp::Click {
                modifiers: Vec::new(),
                force: false,
                trial: false,
                button: None,
                click_count: None,
            },
            adaptive_key: None,
        },
    };
    let encoded = serde_json::to_string(&req).unwrap();
    let decoded: IpcRequest = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, req);
}

#[test]
fn ipc_response_roundtrip() {
    let resp = IpcResponse::Map(RegionMap {
        url: "https://example.com".into(),
        title: "Example".into(),
        generation: 1,
        tab_id: 0,
        doc_epoch: 0,
        regions: vec![RegionSummary {
            id: RegionId(1),
            kind: RegionKind::Form,
            label: Some("Sign In".into()),
            interactive_count: 3,
            hint: None,
        }],
        page_health: None,
    });
    let resp_json = serde_json::to_string(&resp).unwrap();
    let resp_back: IpcResponse = serde_json::from_str(&resp_json).unwrap();
    assert_eq!(resp_back, resp);
}

#[test]
fn recipe_roundtrip() {
    let recipe = Recipe {
        version: 1,
        origin: "https://example.com".into(),
        route_template: "/items/:id".into(),
        steps: vec![RecipeStep {
            target: TargetFingerprint {
                region_kind: RegionKind::Form,
                role: "button".into(),
                name: Some("Submit".into()),
            },
            action: "click".into(),
            param_slot: None,
            expected_url_pattern: Some("/items/:id/done".into()),
        }],
    };
    let encoded = serde_json::to_string(&recipe).unwrap();
    let decoded: Recipe = serde_json::from_str(&encoded).unwrap();
    assert_eq!(decoded, recipe);
}

#[test]
fn legacy_intercept_and_curl_default_phase_three_fields() {
    let route: NetOp = serde_json::from_value(serde_json::json!({
        "cmd": "intercept", "url_pattern": "*/api"
    }))
    .unwrap();
    assert!(matches!(
        route,
        NetOp::Intercept {
            status: 200,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
            ..
        }
    ));
    let curl: NetOp = serde_json::from_value(serde_json::json!({
        "cmd": "curl", "request_id": 7
    }))
    .unwrap();
    assert!(matches!(
        curl,
        NetOp::Curl {
            request_id: 7,
            include_auth: false
        }
    ));
}

#[test]
fn strict_snapshot_matching_requires_complete_document_identity() {
    let mut snapshot: PageSnapshot = serde_json::from_value(json!({
        "url": "about:blank", "title": "", "generation": 4, "tab_id": 7, "doc_epoch": 3,
        "engine": "chrome", "viewport": [800, 600]
    })).unwrap();
    let qualified = snapshot.node_ref(12);
    assert!(qualified.matches_snapshot_strict(&snapshot));
    let legacy = SnapshotRef::new(4, 12);
    assert!(legacy.matches_snapshot(&snapshot));
    assert!(!legacy.matches_snapshot_strict(&snapshot));
    for wire in ["@t7:g4:e12", "@d3:g4:e12", "@t8:d3:g4:e12", "@t7:d4:g4:e12"] {
        let r: SnapshotRef = wire.parse().unwrap();
        assert!(!r.matches_snapshot(&snapshot));
        assert!(!r.matches_snapshot_strict(&snapshot));
    }
    snapshot.tab_id = 0;
    snapshot.doc_epoch = 0;
    assert!(legacy.matches_snapshot_strict(&snapshot));
    assert!(!qualified.matches_snapshot_strict(&snapshot));
}
