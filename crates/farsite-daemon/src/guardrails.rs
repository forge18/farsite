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

/// Block commands whose side effects cannot be classified from an element target.
pub(crate) fn check_request_guardrail(req: &farsite_proto::IpcRequest) -> Option<ActionDiagnostic> {
    use farsite_proto::*;
    if !req.options.dry_run && !req.options.confirm_writes {
        return None;
    }
    let read_only = match &req.command {
        IpcCommand::Batch { .. } | IpcCommand::Act { .. } => true,
        IpcCommand::Tabs | IpcCommand::Map | IpcCommand::Zoom { .. }
        | IpcCommand::FindSelector { .. } | IpcCommand::Frames
        | IpcCommand::Get { .. } | IpcCommand::Is { .. } | IpcCommand::Query { .. }
        | IpcCommand::ScanJs { .. } | IpcCommand::ApiList
        | IpcCommand::DomInspect { .. } | IpcCommand::Workers | IpcCommand::Perf
        | IpcCommand::Vitals | IpcCommand::Read { .. } | IpcCommand::Links { .. }
        | IpcCommand::AuditSecurity | IpcCommand::AuditUi { .. } | IpcCommand::Crawl { .. } | IpcCommand::Diag | IpcCommand::Tail { .. }
        | IpcCommand::Targets | IpcCommand::Scene { .. } | IpcCommand::A11y(_)
        | IpcCommand::SessionList { .. } | IpcCommand::DaemonStatus | IpcCommand::DaemonLogs { .. }
        | IpcCommand::InstallList | IpcCommand::Doctor => true,
        IpcCommand::Extract { out, .. } => out.is_none(),
        IpcCommand::Collect { out, scroll_all, next_ref, .. } => {
            out.is_none() && !*scroll_all && next_ref.is_none()
        }
        IpcCommand::Cassette { op } => matches!(op, CassetteOp::Status),
        IpcCommand::Extension { op } => matches!(op, farsite_proto::ExtensionOp::List),
        IpcCommand::Find(query) => query.adaptive_key.is_none(),
        IpcCommand::Assert { op, .. } => {
            let mut op = op;
            while let AssertOp::Not { inner } = op {
                op = inner;
            }
            !matches!(op, AssertOp::Snapshot { update: true, .. })
        }
        IpcCommand::Wait(spec) => spec.fn_expr.is_none(),
        IpcCommand::Tab { op } => matches!(op, TabOp::List | TabOp::Switch { .. }),
        IpcCommand::Frame { .. } => true,
        IpcCommand::FileChooser { op } => matches!(op, FileChooserOp::Status),
        IpcCommand::InitScript { op } => matches!(op, InitScriptOp::List),
        IpcCommand::Vault { op } => matches!(op, VaultOp::List),
        IpcCommand::Clipboard { op } => matches!(op, ClipboardOp::Read),
        IpcCommand::Net { op } => matches!(op, NetOp::List | NetOp::Inspect { .. }
            | NetOp::Body { .. } | NetOp::RouteList | NetOp::Curl { .. }
            | NetOp::HeadersList | NetOp::RouteHits { .. }),
        IpcCommand::Storage { op, .. } => matches!(op, StorageOp::List | StorageOp::Get { .. }
            | StorageOp::IndexedDb { operation: IndexedDbOp::Inspect { .. } | IndexedDbOp::Get { .. } }
            | StorageOp::CacheStorage { .. }),
        IpcCommand::Req { method, .. } => matches!(method.to_ascii_uppercase().as_str(), "GET" | "HEAD" | "OPTIONS"),
        IpcCommand::Env { op } => matches!(op, EnvOp::List | EnvOp::Get { .. }),
        IpcCommand::Memory { set_baseline, .. } => !set_baseline,
        IpcCommand::Window { op } => matches!(op, WindowOp::Get),
        IpcCommand::Shot(opts) => opts.out.is_none()
            && (opts.base64 || opts.stdout)
            && !opts.disable_animations
            && !opts.omit_background,
        IpcCommand::DiffShot { out, .. } => out.is_none(),
        IpcCommand::Probe(ProbeOp::Refs { out, base64, .. }) => out.is_none() && *base64,
        IpcCommand::Probe(_) => true,
        IpcCommand::Listen(opts) => opts.out.is_none(),
        IpcCommand::Download { op } => match op {
            DownloadOp::List => true,
            DownloadOp::Wait { out, .. } => out.is_none(),
            DownloadOp::Trigger { .. } => false,
        },
        IpcCommand::Media { op } => matches!(op, MediaOp::List),
        IpcCommand::Video { op } => matches!(op, VideoOp::Status),
        IpcCommand::Clock { op } => matches!(op, ClockOp::Pending),
        IpcCommand::Ws { op } => matches!(op, WsOp::List | WsOp::Messages { .. } | WsOp::Wait { .. }),
        IpcCommand::Sw { op } => matches!(op, SwOp::List),
        IpcCommand::WebAuthn { op } => matches!(op, WebAuthnOp::List),
        IpcCommand::Trace { op } => matches!(op, TraceOp::Inspect { .. }),
        _ => false,
    };
    if read_only
        && !req.options.capture.as_ref().is_some_and(|opts| opts.out.is_some())
        && !req.options.listen.as_ref().is_some_and(|opts| opts.out.is_some())
    {
        None
    } else {
        check_command_guardrail(&req.options, "command with side effects")
    }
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
            | ActionOp::Type { .. } | ActionOp::Upload { .. } | ActionOp::UploadFiles { .. }
            | ActionOp::Select { .. } | ActionOp::SelectMultiple { .. } | ActionOp::Drag { .. }
            | ActionOp::Swipe { .. } | ActionOp::Scroll { .. }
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
        || (tag == "input" && matches!(input_type.as_str(), "submit" | "image"));
    if !is_submit {
        return None;
    }

    let form_override = raw_attr(node, "formmethod").map(str::to_ascii_uppercase);
    let form_node = if let Some(form_id) = raw_attr(node, "form") {
        match snapshot.nodes.iter().find(|n| {
            n.frame_id == node.frame_id
                && n.tag.eq_ignore_ascii_case("form")
                && raw_attr(n, "id") == Some(form_id)
        }) {
            Some(form) => Some(form),
            None => {
                let method = form_override.unwrap_or_else(|| "POST".to_string());
                if matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
                    let action = raw_attr(node, "formaction")
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("#{form_id}"));
                    return Some((method, action));
                }
                return None;
            }
        }
    } else {
        let mut cur = node.parent_id;
        let mut found = None;
        while let Some(id) = cur {
            let Some(anc) = by_id.get(&id).copied() else {
                break;
            };
            if anc.tag.eq_ignore_ascii_case("form") {
                found = Some(anc);
                break;
            }
            cur = anc.parent_id;
        }
        found
    };

    let form = form_node?;
    let mut method = raw_attr(form, "method")
        .unwrap_or("GET")
        .to_ascii_uppercase();
    // Respect hidden `_method` overrides inside the form subtree in O(N).
    let mut children_by_parent: HashMap<u64, Vec<&RawNode>> = HashMap::new();
    for n in &snapshot.nodes {
        if let Some(pid) = n.parent_id {
            children_by_parent.entry(pid).or_default().push(n);
        }
    }
    let mut stack = vec![form.id];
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
    if let Some(override_method) = form_override {
        method = override_method;
    }
    if matches!(method.as_str(), "POST" | "PUT" | "PATCH" | "DELETE") {
        let action = raw_attr(node, "formaction")
            .or_else(|| raw_attr(form, "action"))
            .unwrap_or("(self)")
            .to_string();
        return Some((method, action));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{IpcCommand, IpcRequest, MouseOp};

    #[test]
    fn unclassified_browser_writes_are_blocked_before_dispatch() {
        let commands = [
            IpcCommand::Open { url: "https://example.test".into(), headed: false },
            IpcCommand::Back,
            IpcCommand::Cdp { method: "Runtime.evaluate".into(), params: serde_json::json!({}) },
            IpcCommand::Mouse { op: MouseOp::Down { button: "left".into() } },
            IpcCommand::SetContent { html: "<script></script>".into() },
        ];
        for command in commands {
            for options in [
                RequestOptions { dry_run: true, ..Default::default() },
                RequestOptions { confirm_writes: true, ..Default::default() },
            ] {
                let req = IpcRequest { command: command.clone(), options };
                assert_eq!(check_request_guardrail(&req).unwrap().code, DiagnosticCode::BlockedByGuardrail);
            }
        }
    }

    #[test]
    fn collect_pagination_and_background_omission_are_guarded() {
        let options = [
            RequestOptions { dry_run: true, ..Default::default() },
            RequestOptions { confirm_writes: true, ..Default::default() },
        ];
        let collect = |scroll_all, next_ref| IpcCommand::Collect {
            list: farsite_proto::RegionId(1), limit: None, out: None, format: None, schema: None,
            scroll_all, next_ref, max_pages: None,
        };
        for options in options {
            for command in [
                collect(false, Some(farsite_proto::SnapshotRef::new(1, 2))),
                collect(true, None),
                IpcCommand::Shot(farsite_proto::ShotOptions { base64: true, omit_background: true, ..Default::default() }),
            ] {
                assert!(check_request_guardrail(&IpcRequest { command, options: options.clone() }).is_some());
            }
            assert!(check_request_guardrail(&IpcRequest { command: collect(false, None), options: options.clone() }).is_none());
            assert!(check_request_guardrail(&IpcRequest { command: IpcCommand::Shot(farsite_proto::ShotOptions { base64: true, ..Default::default() }), options }).is_none());
        }
    }

    #[test]
    fn confirm_writes_blocks_image_external_form_and_formmethod_submits() {
        let mk = |id: u64, parent: Option<u64>, tag: &str, attrs: &[(&str, &str)]| serde_json::json!({
            "id": id, "parent_id": parent, "frame_id": 0, "tag": tag, "role": "button",
            "name": null, "value": null, "attrs": attrs, "text": "", "states": [], "rect": null,
            "occluded_by": null, "listeners": [], "opacity": 1.0, "offscreen": false, "untrusted_content": false
        });
        let snap: PageSnapshot = serde_json::from_value(serde_json::json!({
            "url": "https://example.test/", "title": "", "generation": 1, "tab_id": 1, "doc_epoch": 1,
            "engine": "chrome", "viewport": [800, 600], "nodes": [
                mk(1, None, "form", &[("id", "f1"), ("method", "POST"), ("action", "/pay")]),
                mk(2, Some(1), "input", &[("type", "image")]),
                mk(3, None, "button", &[("form", "f1")]),
                mk(4, None, "button", &[("form", "absent")]),
                mk(5, None, "form", &[("method", "GET")]),
                mk(6, Some(5), "button", &[("formmethod", "POST")]),
            ]
        })).unwrap();
        let opts = RequestOptions { confirm_writes: true, ..RequestOptions::default() };
        let click = ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None };
        for id in [2, 3, 4, 6] {
            let diag = check_snapshot_action_guardrail(&snap, SnapshotRef::new(1, id), &click, &opts);
            assert_eq!(diag.expect("mutating submit blocked").code, DiagnosticCode::BlockedByGuardrail);
        }
    }
}
