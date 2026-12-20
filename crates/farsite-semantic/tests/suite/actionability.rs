//! Prevent actions from aliasing nodes across documents or bypassing action-specific checks.
use crate::common::{node, snapshot};
use farsite_proto::{ActionOp, DiagnosticCode, NodeState, SnapshotRef};
use farsite_semantic::{validate_action_target_in_snapshot, validate_target_in_snapshot};

fn click(force: bool) -> ActionOp {
    ActionOp::Click {
        modifiers: Vec::new(),
        force,
        trial: false,
        button: None,
        click_count: None,
    }
}

fn click_at(force: bool) -> ActionOp {
    ActionOp::ClickAt {
        x: 5.0,
        y: 5.0,
        modifiers: Vec::new(),
        force,
        trial: true,
        button: None,
        click_count: None,
    }
}

#[test]
fn both_validators_reject_tab_epoch_and_generation_mismatches() {
    let mut snap = snapshot(vec![node(1, None, "button", "button", "Save")]);
    snap.tab_id = 7;
    snap.doc_epoch = 3;
    for wire in [
        "@t8:d3:g1:e1",
        "@t7:d4:g1:e1",
        "@t7:d3:g2:e1",
        "@t0:g1:e1",
        "@d0:g1:e1",
        "@t7:g1:e1",
        "@d3:g1:e1",
    ] {
        let target: SnapshotRef = wire.parse().unwrap();
        assert_eq!(
            validate_target_in_snapshot(&snap, target).unwrap_err().code,
            DiagnosticCode::StaleRef
        );
        assert_eq!(
            validate_action_target_in_snapshot(&snap, target, &click(true))
                .unwrap_err()
                .code,
            DiagnosticCode::StaleRef
        );
    }
    for wire in ["@g1:e1", "@t7:d3:g1:e1"] {
        let target = wire.parse().unwrap();
        assert!(validate_target_in_snapshot(&snap, target).is_ok());
        assert!(validate_action_target_in_snapshot(&snap, target, &click(false)).is_ok());
    }
}

#[test]
fn drag_destination_cannot_alias_a_node_from_another_tab() {
    let mut snap = snapshot(vec![
        node(1, None, "div", "button", "Source"),
        node(2, None, "div", "button", "Destination"),
    ]);
    snap.tab_id = 7;
    let action = ActionOp::DragTo {
        target: "@t8:g1:e2".parse().unwrap(),
    };
    let diagnostic =
        validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action).unwrap_err();
    assert_eq!(diagnostic.code, DiagnosticCode::StaleRef);
    assert_eq!(diagnostic.target, Some("@t8:g1:e2".parse().unwrap()));
}

#[test]
fn uploads_require_an_attached_file_input_only() {
    let mut file = node(1, None, "input", "button", "");
    file.attrs.push(("type".into(), "FILE".into()));
    file.states = vec![NodeState::Hidden, NodeState::Disabled, NodeState::Inert];
    file.rect = None;
    file.occluded_by = Some(SnapshotRef::new(1, 2));
    let mut impostor = node(2, None, "div", "button", "");
    impostor.attrs = file.attrs.clone();
    let snap = snapshot(vec![file, impostor, node(3, None, "input", "textbox", "")]);
    for action in [
        ActionOp::Upload {
            path: "one.txt".into(),
        },
        ActionOp::UploadFiles {
            paths: vec!["one.txt".into(), "two.txt".into()],
        },
    ] {
        assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action).is_ok());
        for id in [2, 3, 4] {
            assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(id), &action).is_err());
        }
        let stale = SnapshotRef::new(2, 1);
        assert_eq!(
            validate_action_target_in_snapshot(&snap, stale, &action)
                .unwrap_err()
                .code,
            DiagnosticCode::StaleRef
        );
    }
}

#[test]
fn hover_focus_and_blur_allow_disabled_controls() {
    let mut disabled = node(1, None, "button", "button", "Disabled");
    disabled.states.push(NodeState::Disabled);
    let snap = snapshot(vec![disabled]);
    for action in [ActionOp::Hover, ActionOp::Focus, ActionOp::Blur] {
        assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action).is_ok());
    }
    assert_eq!(
        validate_target_in_snapshot(&snap, snap.node_ref(1))
            .unwrap_err()
            .code,
        DiagnosticCode::Disabled
    );
}

#[test]
fn typing_and_selecting_reject_readonly_disabled_and_inert() {
    for state in [NodeState::Readonly, NodeState::Disabled, NodeState::Inert] {
        let mut target = node(1, None, "input", "textbox", "");
        target.states.push(state);
        let snap = snapshot(vec![target]);
        for action in [
            ActionOp::Type {
                text: "edit".into(),
                clear: true,
            },
            ActionOp::Select { value: "a".into() },
            ActionOp::SelectMultiple {
                values: vec!["a".into(), "b".into()],
            },
        ] {
            let diagnostic =
                validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action).unwrap_err();
            assert_eq!(diagnostic.code, DiagnosticCode::Disabled);
        }
    }
}

#[test]
fn force_click_bypasses_disabled_and_occlusion_checks() {
    let mut disabled = node(1, None, "button", "button", "Save");
    disabled.states.push(NodeState::Disabled);
    let mut occluded = node(2, None, "button", "button", "Continue");
    occluded.occluded_by = Some(SnapshotRef::new(1, 3));
    let snap = snapshot(vec![
        disabled,
        occluded,
        node(3, None, "div", "generic", ""),
    ]);
    for action in [click(false), click_at(false)] {
        assert_eq!(
            validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action)
                .unwrap_err()
                .code,
            DiagnosticCode::Disabled
        );
        assert_eq!(
            validate_action_target_in_snapshot(&snap, snap.node_ref(2), &action)
                .unwrap_err()
                .code,
            DiagnosticCode::Occluded
        );
    }
    for action in [click(true), click_at(true)] {
        assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action).is_ok());
        assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(2), &action).is_ok());
    }
}

#[test]
fn force_never_permits_inert_hidden_or_detached_targets() {
    let mut inert = node(1, None, "button", "button", "Inert");
    inert.states.push(NodeState::Inert);
    let mut hidden = node(2, None, "button", "button", "Hidden");
    hidden.states.push(NodeState::Hidden);
    let mut empty = node(3, None, "button", "button", "Empty");
    empty.rect = None;
    let snap = snapshot(vec![inert, hidden, empty]);
    for action in [
        click(true),
        click_at(true),
        ActionOp::Hover,
        ActionOp::Focus,
        ActionOp::Blur,
    ] {
        assert_eq!(
            validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action)
                .unwrap_err()
                .code,
            DiagnosticCode::Disabled
        );
        for id in [2, 3, 4] {
            assert_eq!(
                validate_action_target_in_snapshot(&snap, snap.node_ref(id), &action)
                    .unwrap_err()
                    .code,
                DiagnosticCode::Detached
            );
        }
    }
}

#[test]
fn dismiss_suggestion_carries_the_snapshot_identity() {
    let mut target = node(1, None, "button", "button", "Save");
    target.occluded_by = Some("@t7:d3:g1:e2".parse().unwrap());
    let mut modal = node(2, None, "dialog", "dialog", "");
    modal.is_modal_top_layer = true;
    let mut snap = snapshot(vec![
        target,
        modal,
        node(3, Some(2), "button", "button", "Close"),
    ]);
    snap.tab_id = 7;
    snap.doc_epoch = 3;
    let diagnostic =
        validate_action_target_in_snapshot(&snap, snap.node_ref(1), &click(false)).unwrap_err();
    assert_eq!(diagnostic.suggested_ref, Some(snap.node_ref(3)));

    snap.nodes[0].occluded_by = Some("@t8:d3:g1:e2".parse().unwrap());
    let diagnostic =
        validate_action_target_in_snapshot(&snap, snap.node_ref(1), &click(false)).unwrap_err();
    assert_eq!(diagnostic.code, DiagnosticCode::Occluded);
    assert_eq!(diagnostic.suggested_ref, None);
}

#[test]
fn pointer_actions_require_viewport_and_hit_test_but_keyboard_actions_do_not() {
    let mut input = node(1, None, "input", "textbox", "Email");
    input.occluded_by = Some(SnapshotRef::new(1, 2));
    input.offscreen = true;
    let snap = snapshot(vec![input, node(2, None, "button", "button", "Cover")]);
    for action in [ActionOp::Focus, ActionOp::Blur, ActionOp::Press { key: "Tab".into() },
        ActionOp::KeyDown { key: "Tab".into() }, ActionOp::KeyUp { key: "Tab".into() },
        ActionOp::Type { text: "hello".into(), clear: true }] {
        assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action).is_ok());
    }
    for action in [click(false), ActionOp::Hover, ActionOp::DragTo { target: snap.node_ref(2) }] {
        assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(1), &action).is_err());
    }
    assert!(validate_action_target_in_snapshot(&snap, snap.node_ref(2),
        &ActionOp::Type { text: "hello".into(), clear: false }).is_err());
}
