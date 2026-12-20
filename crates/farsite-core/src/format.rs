//! Generic `--fields` JSON projection preserving status/error keys for minimal agent tokens.

use serde_json::Value;

/// Recursively project a JSON value to retain only `fields` plus core status/error envelopes.
/// `is_failed` lets callers customize how nested objects signal command failures.
pub fn project_json_fields_with<F>(value: &Value, fields: &[String], is_failed: F) -> Value
where
    F: Fn(&Value) -> bool,
{
    if fields.is_empty() {
        return value.clone();
    }
    project_fields(value, fields, is_failed(value), &is_failed)
}

fn project_fields<F>(value: &Value, fields: &[String], failed: bool, is_failed: &F) -> Value
where
    F: Fn(&Value) -> bool,
{
    match value {
        Value::Array(arr) => Value::Array(
            arr.iter()
                .filter_map(|item| {
                    let projected = project_fields(item, fields, failed || is_failed(item), is_failed);
                    match &projected {
                        Value::Object(map) if !map.is_empty() => Some(projected),
                        Value::Array(items) if !items.is_empty() => Some(projected),
                        _ => None,
                    }
                })
                .collect(),
        ),
        Value::Object(map) => {
            let mut out = serde_json::Map::new();
            for (k, v) in map {
                let keep_direct = fields.iter().any(|f| f == k)
                    || matches!(
                        k.as_str(),
                        "status" | "ok" | "error" | "passed" | "replayed" | "diagnostic"
                    )
                    || (failed
                        && matches!(
                            k.as_str(),
                            "status"
                                | "code"
                                | "error"
                                | "message"
                                | "diagnostic"
                                | "passed"
                                | "ok"
                                | "replayed"
                                | "detail"
                                | "expectations"
                        ));
                if keep_direct {
                    out.insert(k.clone(), v.clone());
                } else if matches!(v, Value::Array(_) | Value::Object(_)) {
                    let projected = project_fields(v, fields, failed || is_failed(v), is_failed);
                    let non_empty = match &projected {
                        Value::Object(m) => !m.is_empty(),
                        Value::Array(a) => !a.is_empty(),
                        _ => false,
                    };
                    if non_empty {
                        out.insert(k.clone(), projected);
                    }
                }
            }
            Value::Object(out)
        }
        _ => Value::Null,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn projects_selected_fields_while_preserving_status_and_failure_details() {
        let val = json!({
            "status": "ok",
            "hits": [{"ref": "@s1:t1:e2", "name": "Play", "extra": 99}],
            "noise": "dropped"
        });
        let fields = vec!["ref".into(), "name".into()];
        let out = project_json_fields_with(&val, &fields, |_| false);
        assert_eq!(out["status"], "ok");
        assert!(out.get("noise").is_none());
        assert_eq!(out["hits"][0]["ref"], "@s1:t1:e2");
        assert!(out["hits"][0].get("extra").is_none());
    }
}
