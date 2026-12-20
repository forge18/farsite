//! Compact response formatting and `--fields` JSON projection for agent-minimal token output.

use farsite_proto::IpcResponse;

pub fn project_json_fields(value: &serde_json::Value, fields: &[String]) -> serde_json::Value {
    farsite_core::project_json_fields_with(value, fields, response_value_failed)
}

pub fn format_response(resp: &IpcResponse, as_json: bool) -> String {
    format_response_with_fields(resp, as_json, &[])
}

pub fn format_response_with_fields(
    resp: &IpcResponse,
    as_json: bool,
    fields: &[String],
) -> String {
    let attached_capture =
        matches!(resp, IpcResponse::Json { value } if value.get("capture").is_some());
    if as_json || !fields.is_empty() || attached_capture {
        let val = serde_json::to_value(resp).unwrap_or_default();
        let projected = if fields.is_empty() {
            val
        } else {
            let mut projected = project_json_fields(&val, fields);
            if as_json || attached_capture {
                projected["status"] = val["status"].clone();
                if matches!(resp, IpcResponse::Json { .. }) && projected.get("value").is_none() {
                    projected["value"] = serde_json::json!({});
                }
            }
            projected
        };
        return serde_json::to_string_pretty(&projected)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
            + "\n";
    }
    match resp {
        IpcResponse::Map(map) => map.format_compact(),
        IpcResponse::Zoom(view) => view.format_compact(),
        IpcResponse::Diff { diff, diagnostic } => {
            let mut out = diff.format_compact();
            if let Some(d) = diagnostic {
                out.push_str(&format!("diagnostic [{:?}]: {}\n", d.code, d.message));
            }
            out
        }
        IpcResponse::Text { content } => format!("{content}\n"),
        IpcResponse::Json { value } => {
            serde_json::to_string_pretty(value).unwrap_or_default() + "\n"
        }
        IpcResponse::Error { diagnostic } => {
            format!("error [{:?}]: {}\n", diagnostic.code, diagnostic.message)
        }
    }
}

pub fn apply_output_budget(
    formatted: String,
    as_json: bool,
    max_bytes: Option<usize>,
    cursor: Option<usize>,
) -> String {
    if max_bytes.is_none() && cursor.is_none() {
        return formatted;
    }
    let total = formatted.len();
    let mut offset = cursor.unwrap_or(0).min(total);
    while !formatted.is_char_boundary(offset) {
        offset += 1;
    }
    let requested_end = offset.saturating_add(max_bytes.unwrap_or(total)).min(total);
    let mut end = requested_end;
    while !formatted.is_char_boundary(end) {
        end -= 1;
    }
    let chunk = &formatted[offset..end];
    let truncated = end < total || offset > 0 || cursor.unwrap_or(0) > 0;
    if !truncated {
        return formatted;
    }
    if as_json {
        serde_json::to_string(&serde_json::json!({
            "truncated": true,
            "total_bytes": total,
            "cursor": offset,
            "next_cursor": (end < total).then_some(end),
            "chunk": chunk,
        }))
        .unwrap_or_else(|_| "{}".to_owned())
    } else {
        format!(
            "{chunk}\n[truncated: bytes {offset}..{end}/{total}; pass --cursor {end} to continue]\n"
        )
    }
}

/// Recognize command-result failures even when inline capture/listen wraps the result.
pub(crate) fn response_value_failed(value: &serde_json::Value) -> bool {
    IpcResponse::Json {
        value: value.clone(),
    }
    .is_failure()
}

#[cfg(test)]
mod tests {
    use super::apply_output_budget;

    #[test]
    fn output_budget_keeps_utf8_and_emits_continuation_envelope() {
        let first: serde_json::Value =
            serde_json::from_str(&apply_output_budget("éclair".into(), true, Some(3), None))
                .unwrap();
        assert_eq!(first["chunk"], "éc");
        assert_eq!(first["next_cursor"], 3);
        let next: serde_json::Value = serde_json::from_str(&apply_output_budget(
            "éclair".into(),
            true,
            Some(3),
            Some(3),
        ))
        .unwrap();
        assert_eq!(next["chunk"], "lai");
        assert_eq!(next["next_cursor"], 6);
        let empty = apply_output_budget(String::new(), true, None, Some(1));
        assert!(serde_json::from_str::<serde_json::Value>(&empty).unwrap()["truncated"] == true);
    }
}
