//! Engine-agnostic external-browser state models (`BrowserStorageState`, `BrowserCheckpoint`)
//! and HAR 1.2 serializer shared across Chrome (CDP), Firefox (BiDi), and WebKit (WebDriver).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserStorageState {
    pub origin: String,
    pub cookies: Vec<Value>,
    pub local_storage: BTreeMap<String, String>,
    pub session_storage: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserCheckpoint {
    pub name: String,
    pub url: String,
    pub viewport: (u32, u32),
    pub storage: BrowserStorageState,
}

/// Normalized network exchange used to render a HAR 1.2 log across any browser adapter.
#[derive(Debug, Clone)]
pub struct HarNetEntry {
    pub method: String,
    pub url: String,
    pub status: u16,
    pub http_version: String,
    pub mime_type: Option<String>,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub body_text: Option<String>,
    pub duration_ms: Option<u64>,
}

/// Build a HAR 1.2 JSON object from normalized browser network entries.
pub fn build_har_json(creator_name: &str, entries: &[HarNetEntry]) -> Value {
    let har_entries: Vec<Value> = entries
        .iter()
        .map(|e| {
            let mut content = json!({
                "mimeType": e.mime_type.as_deref().unwrap_or(""),
            });
            if let Some(ref txt) = e.body_text {
                content["size"] = json!(txt.len());
                content["text"] = Value::String(txt.clone());
            }
            let mut item = json!({
                "request": {
                    "method": e.method,
                    "url": e.url,
                    "httpVersion": e.http_version,
                    "headers": e.request_headers.iter().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>(),
                },
                "response": {
                    "status": e.status,
                    "httpVersion": e.http_version,
                    "headers": e.response_headers.iter().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>(),
                    "content": content,
                }
            });
            if let Some(ms) = e.duration_ms {
                item["time"] = json!(ms);
            }
            item
        })
        .collect();
    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": creator_name, "version": "0.1.0" },
            "entries": har_entries,
        }
    })
}
