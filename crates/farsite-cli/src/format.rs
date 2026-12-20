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

/// Recognize command-result failures even when inline capture/listen wraps the result.
pub(crate) fn response_value_failed(value: &serde_json::Value) -> bool {
    IpcResponse::Json {
        value: value.clone(),
    }
    .is_failure()
}
