//! Compact formatting, `--fields` JSON projection, and exit codes for `farsite-game`.

use farsite_game_proto::GameIpcResponse;
use farsite_game_semantic::{format_diff_compact, format_map_compact, format_zoom_compact};

pub fn response_failed(resp: &GameIpcResponse) -> bool {
    match resp {
        GameIpcResponse::Error { .. } => true,
        GameIpcResponse::Json { value } => response_value_failed(value),
        _ => false,
    }
}

pub fn exit_code_for_response(resp: &GameIpcResponse) -> i32 {
    match resp {
        GameIpcResponse::Error { .. } => 2,
        GameIpcResponse::Json { value } if response_value_failed(value) => 1,
        _ => 0,
    }
}

pub fn format_response(resp: &GameIpcResponse, as_json: bool, fields: &[String]) -> String {
    if as_json || !fields.is_empty() {
        let val = serde_json::to_value(resp).unwrap_or_default();
        let projected = if fields.is_empty() {
            val
        } else {
            farsite_core::project_json_fields_with(&val, fields, response_value_failed)
        };
        return serde_json::to_string_pretty(&projected)
            .unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}"))
            + "\n";
    }
    match resp {
        GameIpcResponse::Map(map) => format_map_compact(map),
        GameIpcResponse::Zoom(view) => format_zoom_compact(view),
        GameIpcResponse::Diff {
            diff,
            filmstrip,
            diagnostic,
        } => {
            let mut out = format_diff_compact(diff);
            if let Some(fs) = filmstrip {
                out.push_str(&format!(
                    "filmstrip: {} frames ({}ms, gpu={}) intervals={} keyframes={}\n",
                    fs.frames_analyzed,
                    fs.duration_ms,
                    fs.used_gpu_compute,
                    fs.intervals.len(),
                    fs.keyframes.len()
                ));
                for iv in &fs.intervals {
                    out.push_str(&format!(
                        "  [{:?}] {}..{}ms peak={:.1}%\n",
                        iv.kind, iv.start_ms, iv.end_ms, iv.peak_changed_pct
                    ));
                }
            }
            if let Some(d) = diagnostic {
                out.push_str(&format!("diagnostic [{:?}]: {}\n", d.code, d.message));
            }
            out
        }
        GameIpcResponse::Text { content } => format!("{content}\n"),
        GameIpcResponse::Json { value } => {
            serde_json::to_string_pretty(value).unwrap_or_default() + "\n"
        }
        GameIpcResponse::Error { diagnostic } => {
            format!("error [{:?}]: {}\n", diagnostic.code, diagnostic.message)
        }
    }
}

pub fn extract_first_ref(resp: &GameIpcResponse) -> Option<String> {
    match resp {
        GameIpcResponse::Json { value } => value
            .get("hits")
            .and_then(|h| h.as_array())
            .and_then(|a| a.first())
            .and_then(|item| item.get("ref"))
            .and_then(|r| r.as_str())
            .map(str::to_string)
            .or_else(|| value.get("ref").and_then(|r| r.as_str()).map(str::to_string)),
        _ => None,
    }
}

fn response_value_failed(value: &serde_json::Value) -> bool {
    value.get("passed").and_then(|v| v.as_bool()) == Some(false)
        || value.get("ok").and_then(|v| v.as_bool()) == Some(false)
        || value.get("healthy").and_then(|v| v.as_bool()) == Some(false)
}
