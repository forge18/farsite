//! Engine-agnostic external-browser state models (`BrowserStorageState`, `BrowserCheckpoint`)
//! and HAR 1.2 serializer shared across Chrome (CDP), Firefox (BiDi), and WebKit (WebDriver).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexedDbEntry {
    pub key: Value,
    pub value: Value,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexedDbStore {
    pub name: String,
    pub key_path: Option<Value>,
    pub auto_increment: bool,
    pub entries: Vec<IndexedDbEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IndexedDbDatabase {
    pub name: String,
    pub version: u64,
    pub stores: Vec<IndexedDbStore>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OriginStorageState {
    pub origin: String,
    pub local_storage: BTreeMap<String, String>,
    pub session_storage: BTreeMap<String, String>,
    pub indexed_db: Vec<IndexedDbDatabase>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowserStorageState {
    pub origin: String,
    pub cookies: Vec<Value>,
    pub local_storage: BTreeMap<String, String>,
    pub session_storage: BTreeMap<String, String>,
    #[serde(default)]
    pub origins: Vec<OriginStorageState>,
}

impl BrowserStorageState {
    /// Reject origins that cannot safely scope authentication storage.
    pub fn validate_origins(&self) -> Result<(), String> {
        for origin in self.all_origins() {
            let parsed = url::Url::parse(&origin.origin)
                .map_err(|_| format!("invalid storage origin: {}", origin.origin))?;
            if parsed.host_str().is_none() || !matches!(parsed.scheme(), "http" | "https") {
                return Err(format!("opaque or unsupported storage origin: {}", origin.origin));
            }
        }
        Ok(())
    }

    /// Merge legacy single-origin storage; explicit per-origin values take precedence.
    pub fn all_origins(&self) -> Vec<OriginStorageState> {
        let mut origins = self.origins.clone();
        if !self.origin.is_empty() {
            if let Some(origin) = origins.iter_mut().find(|o| o.origin == self.origin) {
                for (key, value) in &self.local_storage {
                    origin
                        .local_storage
                        .entry(key.clone())
                        .or_insert_with(|| value.clone());
                }
                for (key, value) in &self.session_storage {
                    origin
                        .session_storage
                        .entry(key.clone())
                        .or_insert_with(|| value.clone());
                }
            } else {
                origins.push(OriginStorageState {
                    origin: self.origin.clone(),
                    local_storage: self.local_storage.clone(),
                    session_storage: self.session_storage.clone(),
                    ..Default::default()
                });
            }
        }
        origins
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserCheckpoint {
    pub name: String,
    pub url: String,
    pub viewport: (u32, u32),
    pub storage: BrowserStorageState,
}

/// Normalized network exchange used to render a HAR 1.2 log across any browser adapter.
#[derive(Debug, Clone, Default)]
pub struct HarTimings {
    pub blocked: Option<f64>,
    pub dns: Option<f64>,
    pub connect: Option<f64>,
    pub send: Option<f64>,
    pub wait: Option<f64>,
    pub receive: Option<f64>,
    pub ssl: Option<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct HarNetEntry {
    pub method: String,
    pub url: String,
    pub status: u16,
    pub http_version: String,
    pub mime_type: Option<String>,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
    pub body_text: Option<String>,
    pub body_base64: Option<String>,
    pub duration_ms: Option<u64>,
    pub started_date_time: Option<String>,
    pub request_post_data: Option<String>,
    pub timings: Option<HarTimings>,
}

/// Build a HAR 1.2 JSON object from normalized browser network entries.
pub fn build_har_json(creator_name: &str, entries: &[HarNetEntry]) -> Value {
    let har_entries: Vec<Value> = entries
        .iter()
        .map(|e| {
            let mut content = json!({
                "mimeType": e.mime_type.as_deref().unwrap_or(""),
            });
            if let Some(ref encoded) = e.body_base64 {
                let padding = encoded.bytes().rev().take_while(|&b| b == b'=').count();
                content["size"] = json!((encoded.len() * 3 / 4).saturating_sub(padding));
                content["text"] = Value::String(encoded.clone());
                content["encoding"] = json!("base64");
            } else if let Some(ref txt) = e.body_text {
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
            if let Some(started) = &e.started_date_time {
                item["startedDateTime"] = json!(started);
            }
            if let Some(post_data) = &e.request_post_data {
                item["request"]["postData"] = json!({ "mimeType": e.mime_type.as_deref().unwrap_or(""), "text": post_data });
            }
            if let Some(timings) = &e.timings {
                item["timings"] = json!({ "blocked": timings.blocked, "dns": timings.dns, "connect": timings.connect, "send": timings.send, "wait": timings.wait, "receive": timings.receive, "ssl": timings.ssl });
            }
            item
        })
        .collect();
    json!({
        "log": {
            "version": "1.2",
            "creator": { "name": creator_name, "version": env!("CARGO_PKG_VERSION") },
            "entries": har_entries,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_origin_indexed_db_state_roundtrips_and_merges_legacy_storage() {
        let state: BrowserStorageState = serde_json::from_value(json!({
            "origin": "https://a.test",
            "local_storage": { "legacy": "yes", "shared": "old" },
            "origins": [{
                "origin": "https://a.test",
                "local_storage": { "shared": "new" },
                "indexed_db": [{
                    "name": "app", "version": 2, "stores": [{
                        "name": "records", "key_path": ["group", "id"],
                        "auto_increment": false,
                        "entries": [{ "key": ["a", 1], "value": {"id": 1} }]
                    }]
                }]
            }, { "origin": "https://b.test", "session_storage": {"b": "2"} }]
        }))
        .unwrap();
        let restored: BrowserStorageState =
            serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        let origins = restored.all_origins();
        assert_eq!(origins, state.all_origins());
        assert_eq!(origins[0].local_storage["legacy"], "yes");
        assert_eq!(origins[0].local_storage["shared"], "new");
        assert_eq!(
            origins[0].indexed_db[0].stores[0].entries[0].key,
            json!(["a", 1])
        );
        assert_eq!(origins[1].session_storage["b"], "2");
    }
}

#[cfg(test)]
mod har_tests {
    use super::*;

    #[test]
    fn har_binary_body_has_base64_encoding_and_decoded_size() {
        let har = build_har_json(
            "test",
            &[HarNetEntry {
                method: "GET".into(),
                url: "https://x.test/image".into(),
                status: 200,
                http_version: "HTTP/2".into(),
                mime_type: Some("application/octet-stream".into()),
                request_headers: vec![],
                response_headers: vec![],
                body_text: None,
                body_base64: Some("AP8=".into()),
                duration_ms: None,
                ..HarNetEntry::default()
            }],
        );
        let content = &har["log"]["entries"][0]["response"]["content"];
        assert_eq!(content["encoding"], "base64");
        assert_eq!(content["text"], "AP8=");
        assert_eq!(content["size"], 2);
    }
}
