//! Compact response formatting and `--fields` JSON projection for agent-minimal token output.

use farsite_proto::IpcResponse;

pub fn project_json_fields(value: &serde_json::Value, fields: &[String]) -> serde_json::Value {
    if fields.is_empty() {
        return value.clone();
    }
    project_fields(value, fields, response_value_failed(value))
}

fn project_fields(
    value: &serde_json::Value,
    fields: &[String],
    failed: bool,
) -> serde_json::Value {
    match value {
        serde_json::Value::Array(arr) => serde_json::Value::Array(
            arr.iter()
                .filter_map(|item| {
                    let projected = project_fields(item, fields, failed || response_value_failed(item));
                    match &projected {
                        serde_json::Value::Object(map) if !map.is_empty() => Some(projected),
                        serde_json::Value::Array(items) if !items.is_empty() => Some(projected),
                        _ => None,
                    }
                })
                .collect(),
        ),
        serde_json::Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let keep_direct = fields.iter().any(|f| f == k)
                    || matches!(k.as_str(), "status" | "ok" | "error" | "passed" | "replayed" | "diagnostic")
                    || (failed && matches!(k.as_str(),
                        "status" | "code" | "error" | "message" | "diagnostic"
                        | "passed" | "ok" | "replayed" | "detail" | "expectations"));
                if keep_direct {
                    out.insert(k.clone(), v.clone());
                } else if matches!(v, serde_json::Value::Array(_) | serde_json::Value::Object(_)) {
                    let projected = project_fields(v, fields, failed || response_value_failed(v));
                    let non_empty = match &projected {
                        serde_json::Value::Object(m) => !m.is_empty(),
                        serde_json::Value::Array(a) => !a.is_empty(),
                        _ => false,
                    };
                    if non_empty {
                        out.insert(k.clone(), projected);
                    }
                }
            }
            serde_json::Value::Object(out)
        }
        _ => serde_json::Value::Null,
    }
}

pub fn format_response(resp: &IpcResponse, as_json: bool) -> String {
    format_response_with_fields(resp, as_json, &[])
}

pub fn format_response_with_fields(
    resp: &IpcResponse,
    as_json: bool,
    fields: &[String],
) -> String {
    let attached_capture = matches!(resp, IpcResponse::Json { value } if value.get("capture").is_some());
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
    value["status"] == "error"
        || value["ok"] == false
        || value["passed"] == false
        || value["replayed"] == false
        || value.get("error").is_some_and(|error| !error.is_null())
        || value.get("diagnostic").is_some_and(|d| !d.is_null())
        || value["expectations"].as_array().is_some_and(|items| {
            items.iter().any(|item| item["passed"] == false)
        })
        || value.get("result").is_some_and(response_value_failed)
        || value.get("value").is_some_and(response_value_failed)
        || value.get("diff").is_some_and(response_value_failed)
}
