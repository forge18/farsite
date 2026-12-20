//! Rotating daemon + browser stderr log file and tail reader.

use serde_json::{Value, json};

pub fn tail_logs_json(lines: usize) -> Value {
    json!({ "path": null, "lines": Vec::<String>::new(), "requested": lines })
}
