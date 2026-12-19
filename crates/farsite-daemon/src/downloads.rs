//! Content-aware download recording, filename sanitization, CSV/JSON preview, and data-URI decoding.

use crate::crypto::sha256_hex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DownloadRecord {
    pub id: u64,
    pub url: String,
    pub filename: String,
    pub mime: String,
    pub size_bytes: usize,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<Value>,
}

/// Build a content-aware [`DownloadRecord`] with pure-Rust SHA-256 + bounded preview.
pub fn build_download_record(
    id: u64,
    url: String,
    filename: String,
    mime: String,
    bytes: &[u8],
    saved_path: Option<String>,
) -> DownloadRecord {
    let sha256 = sha256_hex(bytes);
    let preview = build_content_preview(&filename, &mime, bytes);
    DownloadRecord {
        id,
        url,
        filename,
        mime,
        size_bytes: bytes.len(),
        sha256,
        saved_path,
        preview,
    }
}

/// Infer a clean filename from `Content-Disposition`, `<a download>`, or URL path.
pub fn infer_download_filename(
    download_attr: Option<&str>,
    content_disposition: Option<&str>,
    url: &str,
) -> String {
    if let Some(attr) = download_attr
        && !attr.trim().is_empty()
    {
        return sanitize_filename(attr.trim());
    }
    if let Some(cd) = content_disposition
        && let Some(pos) = cd.to_ascii_lowercase().find("filename=")
    {
        let raw = cd[pos + "filename=".len()..]
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .trim_matches('"')
            .trim_matches('\'');
        if !raw.is_empty() {
            return sanitize_filename(raw);
        }
    }
    let path_part = url.split(['?', '#']).next().unwrap_or(url);
    let tail = path_part.rsplit('/').next().unwrap_or("download.bin");
    if tail.is_empty() || !tail.contains('.') {
        "download.bin".to_string()
    } else {
        sanitize_filename(tail)
    }
}

fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin");
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    if clean.is_empty() {
        "download.bin".to_string()
    } else {
        clean
    }
}

fn build_content_preview(filename: &str, mime: &str, bytes: &[u8]) -> Option<Value> {
    let low_mime = mime.to_ascii_lowercase();
    let low_name = filename.to_ascii_lowercase();

    if (low_mime.contains("json") || low_name.ends_with(".json"))
        && let Ok(text) = std::str::from_utf8(bytes)
        && let Ok(parsed) = serde_json::from_str::<Value>(text)
    {
        return match parsed {
            Value::Object(map) => {
                let keys: Vec<String> = map.keys().take(20).cloned().collect();
                Some(json!({
                    "kind": "json_object",
                    "key_count": map.len(),
                    "keys": keys,
                }))
            }
            Value::Array(arr) => Some(json!({
                "kind": "json_array",
                "length": arr.len(),
                "first_item": arr.first().cloned(),
            })),
            other => Some(json!({ "kind": "json_scalar", "value": other })),
        };
    }

    if (low_mime.contains("csv") || low_name.ends_with(".csv"))
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let header: Vec<String> = lines
            .next()
            .map(|l| l.split(',').map(|c| c.trim().to_string()).collect())
            .unwrap_or_default();
        let sample_rows: Vec<Vec<String>> = lines
            .by_ref()
            .take(5)
            .map(|l| l.split(',').map(|c| c.trim().to_string()).collect())
            .collect();
        let remaining = lines.count();
        return Some(json!({
            "kind": "csv",
            "headers": header,
            "row_count": sample_rows.len() + remaining,
            "sample_rows": sample_rows,
        }));
    }

    if low_mime.starts_with("text/")
        || low_mime.contains("xml")
        || low_name.ends_with(".txt")
        || low_name.ends_with(".md")
    {
        let text = String::from_utf8_lossy(bytes);
        return Some(json!({
            "kind": "text",
            "snippet": truncate_str(&text, 400),
            "line_count": text.lines().count(),
        }));
    }

    Some(json!({
        "kind": "binary",
        "head_hex": bytes
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(""),
    }))
}

fn truncate_str(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

/// Resolve a possibly-relative href against a base page URL.
pub fn resolve_href(base_url: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") || href.starts_with("data:") {
        return href.to_string();
    }
    if let Some(scheme_end) = base_url.find("://") {
        let after_scheme = &base_url[scheme_end + 3..];
        let origin_end = after_scheme
            .find('/')
            .map(|p| scheme_end + 3 + p)
            .unwrap_or(base_url.len());
        let origin = &base_url[..origin_end];
        if href.starts_with('/') {
            return format!("{origin}{href}");
        }
        let base_no_q = base_url.split(['?', '#']).next().unwrap_or(base_url);
        let dir = match base_no_q.rfind('/') {
            Some(pos) if pos >= origin_end => &base_no_q[..=pos],
            _ => origin,
        };
        if dir.ends_with('/') {
            return format!("{dir}{href}");
        }
        return format!("{dir}/{href}");
    }
    href.to_string()
}

/// Parse a `data:` URI into `(mime, bytes)` when downloading an inline client-generated file.
pub fn decode_data_uri(uri: &str) -> Option<(String, Vec<u8>)> {
    let rest = uri.strip_prefix("data:")?;
    let (meta, payload) = rest.split_once(',')?;
    let is_b64 = meta.ends_with(";base64");
    let mime = meta
        .strip_suffix(";base64")
        .unwrap_or(meta)
        .split(';')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("application/octet-stream")
        .to_string();
    let bytes = if is_b64 {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD
            .decode(payload)
            .ok()?
    } else {
        payload.as_bytes().to_vec()
    };
    Some((mime, bytes))
}



#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_preview_parses_csv_and_json() {
        let csv = b"id,name\n1,Alice\n2,Bob\n";
        let rec = build_download_record(
            1,
            "https://app.test/report.csv".to_string(),
            "report.csv".to_string(),
            "text/csv".to_string(),
            csv,
            None,
        );
        assert_eq!(rec.size_bytes, csv.len());
        let p = rec.preview.expect("csv preview");
        assert_eq!(p["kind"], "csv");
        assert_eq!(p["headers"], json!(["id", "name"]));
        assert_eq!(p["row_count"], 2);
    }
}
