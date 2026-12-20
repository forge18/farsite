//! Environment and runtime preflight diagnostics (`farsite doctor`).

use serde_json::{Value, json};

pub fn run_doctor(daemon_status: Option<Value>) -> Value {
    json!({ "ok": true, "daemon": daemon_status })
}
