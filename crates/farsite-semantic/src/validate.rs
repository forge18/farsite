//! Fail-closed snapshot-qualified ref validation with rich root-cause diagnostics.
#![allow(
    clippy::result_large_err,
    reason = "Preserve the ActionDiagnostic API with three fully qualified refs."
)]

use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, NodeState, PageSnapshot, RawNode, SnapshotRef,
};
use std::collections::HashMap;

/// Cross-engine fail-closed target validation directly over [`PageSnapshot`].
pub fn validate_target_in_snapshot(
    snapshot: &PageSnapshot,
    target: SnapshotRef,
) -> Result<&RawNode, ActionDiagnostic> {
    validate_target(snapshot, target, None)
}

/// Validate the target using the action's specific visibility and state requirements.
pub fn validate_action_target_in_snapshot<'a>(
    snapshot: &'a PageSnapshot,
    target: SnapshotRef,
    action: &ActionOp,
) -> Result<&'a RawNode, ActionDiagnostic> {
    let node = validate_target(snapshot, target, Some(action))?;
    if let ActionOp::DragTo {
        target: destination,
    } = action
    {
        validate_target(snapshot, *destination, Some(action))?;
    }
    Ok(node)
}

fn validate_target<'a>(
    snapshot: &'a PageSnapshot,
    target: SnapshotRef,
    action: Option<&ActionOp>,
) -> Result<&'a RawNode, ActionDiagnostic> {
    if !target.matches_snapshot(snapshot) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::StaleRef,
            message: format!(
                "ref {target} is stale (document is now at t{}:d{}:g{}); re-run map/zoom",
                snapshot.tab_id, snapshot.doc_epoch, snapshot.generation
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

    if matches!(
        action,
        Some(ActionOp::Upload { .. } | ActionOp::UploadFiles { .. })
    ) {
        return if node.tag.eq_ignore_ascii_case("input")
            && node
                .attr("type")
                .is_some_and(|ty| ty.eq_ignore_ascii_case("file"))
        {
            Ok(node)
        } else {
            Err(ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("target {target} is not a file input"),
                target: Some(target),
                blocking_ref: None,
                suggested_ref: None,
            })
        };
    }

    if node.states.contains(&NodeState::Inert) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Disabled,
            message: format!("target {target} is inert"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    let forced = matches!(
        action,
        Some(ActionOp::Click { force: true, .. } | ActionOp::ClickAt { force: true, .. })
    );
    let allow_disabled = forced
        || matches!(
            action,
            Some(ActionOp::Hover | ActionOp::Focus | ActionOp::Blur)
        );
    if !allow_disabled && node.states.contains(&NodeState::Disabled) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Disabled,
            message: format!("target {target} is disabled"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if matches!(
        action,
        Some(ActionOp::Type { .. } | ActionOp::Select { .. } | ActionOp::SelectMultiple { .. })
    ) && node.states.contains(&NodeState::Readonly)
    {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Disabled,
            message: format!("target {target} is readonly"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if matches!(action, Some(ActionOp::Type { .. })) && !is_text_editable(node) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Disabled,
            message: format!("target {target} is not editable"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    let pointer = matches!(action, None | Some(
        ActionOp::Click { .. } | ActionOp::ClickAt { .. } | ActionOp::DoubleClick
        | ActionOp::RightClick | ActionOp::Hover | ActionOp::Check | ActionOp::Uncheck
        | ActionOp::Drag { .. } | ActionOp::DragTo { .. } | ActionOp::Tap
        | ActionOp::Swipe { .. } | ActionOp::Scroll { .. }
    ));
    if node.states.contains(&NodeState::Hidden) || node.opacity <= 0.01 {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("target {target} is hidden"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if node.rect.is_none_or(|r| r.width <= 0.0 || r.height <= 0.0)
        || (pointer && (node.offscreen || node.rect.is_some_and(|r| {
            r.x + r.width <= 0.0 || r.y + r.height <= 0.0
                || r.x >= snapshot.viewport.0 as f32 || r.y >= snapshot.viewport.1 as f32
        }))) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("target {target} has zero layout area or is outside viewport"),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if pointer && !forced && let Some(by_ref) = node.occluded_by {
        let suggested = if by_ref.matches_snapshot(snapshot) {
            find_dismiss_in_snapshot(snapshot, by_ref.node_id)
        } else {
            None
        };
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

fn is_text_editable(node: &RawNode) -> bool {
    node.is_content_editable
        || node.attr("contenteditable").is_some_and(|value| {
            matches!(value.to_ascii_lowercase().as_str(), "" | "true" | "plaintext-only")
        })
        || node.tag == "textarea"
        || (node.tag == "input" && matches!(
            node.attr("type").unwrap_or("text").to_ascii_lowercase().as_str(),
            "text" | "search" | "email" | "url" | "tel" | "password" | "number"
        ))
}

pub fn find_dismiss_in_snapshot(snapshot: &PageSnapshot, blocker_id: u64) -> Option<SnapshotRef> {
    let by_id: HashMap<u64, &RawNode> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
    let mut overlay_root = blocker_id;
    let mut found_dialog = false;
    let mut cur = Some(blocker_id);
    while let Some(id) = cur {
        let Some(n) = by_id.get(&id) else {
            break;
        };
        if n.attr("role") == Some("dialog")
            || n.attr("aria-modal") == Some("true")
            || n.is_modal_top_layer
            || n.is_popover_open
        {
            overlay_root = id;
            found_dialog = true;
            break;
        }
        cur = n.parent_id;
    }

    let is_dismiss_label = |label: &str| {
        let low = label.to_ascii_lowercase();
        low.contains("accept")
            || low.contains("close")
            || low.contains("dismiss")
            || low.contains("ok")
            || low.contains("reject")
    };

    let find_under = |root_id: u64| -> Option<SnapshotRef> {
        for n in &snapshot.nodes {
            if n.role != "button" {
                continue;
            }
            let mut inside = false;
            let mut walk = Some(n.id);
            while let Some(id) = walk {
                if id == root_id {
                    inside = true;
                    break;
                }
                walk = by_id.get(&id).and_then(|x| x.parent_id);
            }
            if inside && n.name.as_deref().is_some_and(is_dismiss_label) {
                return Some(snapshot.node_ref(n.id));
            }
        }
        None
    };

    if let Some(hit) = find_under(overlay_root) {
        return Some(hit);
    }
    if !found_dialog {
        for n in &snapshot.nodes {
            if (n.attr("role") == Some("dialog")
                || n.attr("aria-modal") == Some("true")
                || n.is_modal_top_layer
                || n.is_popover_open)
                && let Some(hit) = find_under(n.id)
            {
                return Some(hit);
            }
        }
    }
    None
}
