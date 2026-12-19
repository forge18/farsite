//! Fail-closed snapshot-qualified ref validation with rich root-cause diagnostics.

use farsite_dom::{DomError, DomNodeId, SimDocument};
use farsite_layout::{OcclusionStatus, check_occlusion, is_ancestor_or_self};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, NodeState, PageSnapshot, RawNode, SnapshotRef,
};
use std::collections::HashMap;

/// Cross-engine fail-closed target validation directly over [`PageSnapshot`].
pub fn validate_target_in_snapshot(
    snapshot: &PageSnapshot,
    target: SnapshotRef,
) -> Result<&RawNode, ActionDiagnostic> {
    if !target.is_fresh(snapshot.generation) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::StaleRef,
            message: format!(
                "ref {target} is stale (document is now at g{}); re-run map/zoom",
                snapshot.generation
            ),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    let Some(node) = snapshot.nodes.iter().find(|n| n.id == target.node_id) else {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("ref {target} is detached or no longer exists in snapshot"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    };

    if node.states.contains(&NodeState::Disabled) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Disabled,
            message: format!("target {target} is disabled"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if node.states.contains(&NodeState::Hidden) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("target {target} is hidden"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if node.rect.is_none_or(|r| r.width <= 0.0 || r.height <= 0.0) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("target {target} has zero layout area or is outside viewport"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if let Some(by_ref) = node.occluded_by {
        let suggested = find_dismiss_in_snapshot(snapshot, by_ref.node_id);
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Occluded,
            message: format!("target {target} is occluded by {by_ref}"),
            target: Some(target),
            blocking_ref: Some(by_ref),
            suggested_ref: suggested,
        });
    }

    Ok(node)
}

fn find_dismiss_in_snapshot(snapshot: &PageSnapshot, blocker_id: u64) -> Option<SnapshotRef> {
    let by_id: HashMap<u64, &RawNode> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
    let mut overlay_root = blocker_id;
    let mut cur = Some(blocker_id);
    while let Some(id) = cur {
        let Some(n) = by_id.get(&id) else {
            break;
        };
        if n.attr("role") == Some("dialog") || n.attr("aria-modal") == Some("true") {
            overlay_root = id;
            break;
        }
        cur = n.parent_id;
    }

    for n in &snapshot.nodes {
        if n.role != "button" {
            continue;
        }
        // Check ancestor chain up to overlay_root
        let mut inside = false;
        let mut walk = Some(n.id);
        while let Some(id) = walk {
            if id == overlay_root {
                inside = true;
                break;
            }
            walk = by_id.get(&id).and_then(|x| x.parent_id);
        }
        if !inside {
            continue;
        }
        if let Some(label) = &n.name {
            let low = label.to_ascii_lowercase();
            if low.contains("accept")
                || low.contains("close")
                || low.contains("dismiss")
                || low.contains("ok")
                || low.contains("reject")
            {
                return Some(SnapshotRef::new(snapshot.generation, n.id));
            }
        }
    }
    None
}

/// Validate that `target` is fresh, attached, enabled, visible, and unoccluded.
/// Fails closed with a structured [`ActionDiagnostic`] on any mismatch.
pub fn validate_action_target(
    doc: &SimDocument,
    target: SnapshotRef,
) -> Result<DomNodeId, ActionDiagnostic> {
    let node_id = doc.resolve_ref(target).map_err(|err| match err {
        DomError::StaleRef { provided, current } => ActionDiagnostic {
            code: DiagnosticCode::StaleRef,
            message: format!(
                "ref {provided} is stale (document is now at g{current}); re-run map/zoom"
            ),
            target: Some(provided),
            blocking_ref: None,
            suggested_ref: None,
        },
        DomError::DetachedNode(provided) => ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("ref {provided} is detached or no longer exists in DOM"),
            target: Some(provided),
            blocking_ref: None,
            suggested_ref: None,
        },
        DomError::InvalidSelector(msg) => ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: msg,
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        },
    })?;

    let states = doc.node_states(node_id);
    if states.contains(&NodeState::Disabled) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Disabled,
            message: format!("target {target} is disabled"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if states.contains(&NodeState::Hidden) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("target {target} is hidden"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    match check_occlusion(doc, node_id) {
        OcclusionStatus::Clear => Ok(node_id),
        OcclusionStatus::Hidden => Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("target {target} has zero layout area or is outside viewport"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        }),
        OcclusionStatus::Occluded { by, by_ref } => {
            let suggested = find_dismiss_control_in_overlay(doc, by);
            Err(ActionDiagnostic {
                code: DiagnosticCode::Occluded,
                message: format!("target {target} is occluded by {by_ref}"),
                target: Some(target),
                blocking_ref: Some(by_ref),
                suggested_ref: suggested,
            })
        }
    }
}

/// If an occluding node sits inside a dialog/overlay, suggest its primary dismiss/accept button.
fn find_dismiss_control_in_overlay(doc: &SimDocument, blocker: DomNodeId) -> Option<SnapshotRef> {
    // Walk up to find an enclosing dialog if present; otherwise search inside blocker itself.
    let mut overlay_root = blocker;
    let mut cur = Some(blocker);
    while let Some(id) = cur {
        if doc.attr_value(id, "role") == Some("dialog")
            || doc.attr_value(id, "aria-modal") == Some("true")
        {
            overlay_root = id;
            break;
        }
        cur = doc.get_node(id).and_then(|n| n.parent);
    }

    for id in doc.all_element_ids() {
        if !is_ancestor_or_self(doc, overlay_root, id) {
            continue;
        }
        let Some((role, name)) = doc.semantic_role_and_name(id) else {
            continue;
        };
        if role != "button" {
            continue;
        }
        if let Some(label) = name {
            let low = label.to_ascii_lowercase();
            if low.contains("accept")
                || low.contains("close")
                || low.contains("dismiss")
                || low.contains("ok")
                || low.contains("reject")
            {
                return Some(doc.snapshot_ref(id));
            }
        }
    }
    None
}
