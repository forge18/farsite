//! Side-effect guardrails (`--dry-run` and `--confirm-writes`).

use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, PageSnapshot, RawNode, RequestOptions, SnapshotRef,
};
use std::collections::HashMap;

const DESTRUCTIVE_KEYWORDS: &[&str] = &[
    "delete",
    "destroy",
    "remove",
    "charge",
    "purchase",
    "pay ",
    "place order",
    "confirm order",
    "terminate",
];

/// Format an [`ActionOp`] for guardrail diagnostics without echoing raw typed secrets.
pub fn redacted_action_summary(action: &ActionOp) -> String {
    match action {
        ActionOp::Type { clear, .. } => format!("Type {{ text: \"[REDACTED]\", clear: {clear} }}"),
        other => format!("{other:?}"),
    }
}

/// Guard commands that can cause writes without a statically identifiable target.
pub fn check_command_guardrail(
    options: &RequestOptions,
    command: &str,
) -> Option<ActionDiagnostic> {
    let reason = if options.dry_run {
        "DRY_RUN"
    } else if options.confirm_writes {
        "CONFIRM_WRITES"
    } else {
        return None;
    };
    Some(ActionDiagnostic {
        code: DiagnosticCode::BlockedByGuardrail,
        message: format!("{reason}: blocked {command}"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })
}

/// Evaluate side-effect guardrails against a snapshot-qualified action.
pub fn check_snapshot_action_guardrail(
    snapshot: &PageSnapshot,
    target_ref: SnapshotRef,
    action: &ActionOp,
    options: &RequestOptions,
) -> Option<ActionDiagnostic> {
    let by_id: HashMap<u64, &RawNode> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
    let node = by_id.get(&target_ref.node_id).copied();
    let role = node
        .map(|n| {
            if n.role.is_empty() {
                "element"
            } else {
                n.role.as_str()
            }
        })
        .unwrap_or("element");
    let label = node
        .and_then(|n| {
            n.name
                .as_deref()
                .filter(|s| !s.is_empty())
                .or_else(|| (!n.text.is_empty()).then_some(n.text.as_str()))
        })
        .unwrap_or("");

    if options.dry_run {
        let action_desc = redacted_action_summary(action);
        return Some(ActionDiagnostic {
            code: DiagnosticCode::BlockedByGuardrail,
            message: format!(
                "DRY_RUN: would execute {action_desc} on {role} \"{label}\" ({target_ref})"
            ),
            target: Some(target_ref),
            blocking_ref: None,
            suggested_ref: None,
        });
    }

    if !options.confirm_writes {
        return None;
    }

    if matches!(
        action,
        ActionOp::Press { .. } | ActionOp::KeyDown { .. } | ActionOp::KeyUp { .. }
    ) {
        return check_command_guardrail(options, "keyboard action");
    }

    let node = node?;
    if matches!(
        action,
        ActionOp::Click { .. }
            | ActionOp::ClickAt { .. }
            | ActionOp::DoubleClick
            | ActionOp::RightClick
            | ActionOp::Tap
            | ActionOp::Check
            | ActionOp::Uncheck
            | ActionOp::DragTo { .. }
    ) {
        let low = label.to_ascii_lowercase();
        let is_danger_class = raw_attr(node, "class")
            .is_some_and(|c| c.contains("danger") || c.contains("destructive"));
        let has_destructive_word = DESTRUCTIVE_KEYWORDS.iter().any(|kw| low.contains(kw));
        let form_info = find_snapshot_mutating_form_info(snapshot, &by_id, node);

        if is_danger_class || has_destructive_word || form_info.is_some() {
            let detail = form_info
                .map(|(m, act)| format!(" (form {m} {act})"))
                .unwrap_or_default();
            return Some(ActionDiagnostic {
                code: DiagnosticCode::BlockedByGuardrail,
                message: format!(
                    "CONFIRM_WRITES: blocked mutating click on {role} \"{label}\" ({target_ref}){detail}; re-run without --confirm-writes to commit"
                ),
                target: Some(target_ref),
                blocking_ref: None,
                suggested_ref: None,
            });
        }
    }

    None
}

fn raw_attr<'a>(node: &'a RawNode, key: &str) -> Option<&'a str> {
    node.attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

fn find_snapshot_mutating_form_info(
    snapshot: &PageSnapshot,
    by_id: &HashMap<u64, &RawNode>,
    node: &RawNode,
) -> Option<(String, String)> {
    let tag = node.tag.to_ascii_lowercase();
    let input_type = raw_attr(node, "type").unwrap_or("").to_ascii_lowercase();
    let is_submit = (tag == "button" && input_type != "button" && input_type != "reset")
        || (tag == "input" && input_type == "submit");
    if !is_submit {
        return None;
    }

    let mut cur = node.parent_id;
    while let Some(id) = cur {
        let Some(anc) = by_id.get(&id).copied() else {
            break;
        };
        if anc.tag.eq_ignore_ascii_case("form") {
            let mut method = raw_attr(anc, "method")
                .unwrap_or("GET")
                .to_ascii_uppercase();
            // Respect hidden `_method` overrides inside the form subtree in O(N).
            let mut children_by_parent: HashMap<u64, Vec<&RawNode>> = HashMap::new();
            for n in &snapshot.nodes {
                if let Some(pid) = n.parent_id {
                    children_by_parent.entry(pid).or_default().push(n);
                }
            }
            let mut stack = vec![anc.id];
            while let Some(fid) = stack.pop() {
                if let Some(children) = children_by_parent.get(&fid) {
                    for child in children {
                        if child.tag.eq_ignore_ascii_case("input")
                            && raw_attr(child, "name") == Some("_method")
                            && let Some(val) = raw_attr(child, "value")
                        {
                            method = val.to_ascii_uppercase();
                        }
                        stack.push(child.id);
                    }
                }
            }
            if matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
                let action = raw_attr(anc, "action").unwrap_or("(self)").to_string();
                return Some((method, action));
            }
            return None;
        }
        cur = anc.parent_id;
    }
    None
}
