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
    #[serde(skip)]
    pub(crate) source_path: Option<String>,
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
        source_path: None,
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
    if let Some(cd) = content_disposition {
        let params = cd
            .split(';')
            .skip(1)
            .filter_map(|part| part.trim().split_once('='));
        let mut plain = None;
        for (name, value) in params {
            let value = value.trim().trim_matches('"');
            if name.trim().eq_ignore_ascii_case("filename*")
                && let Some((charset, rest)) = value.split_once('\'')
                && charset.eq_ignore_ascii_case("utf-8")
                && let Some((_, encoded)) = rest.split_once('\'')
                && let Ok(decoded) = String::from_utf8(percent_decode(encoded))
                && !decoded.is_empty()
            {
                return sanitize_filename(&decoded);
            }
            if name.trim().eq_ignore_ascii_case("filename") && !value.is_empty() {
                plain = Some(value);
            }
        }
        if let Some(name) = plain {
            return sanitize_filename(name);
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

pub(crate) fn sanitize_filename(raw: &str) -> String {
    let base = Path::new(raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim_end_matches([' ', '.']))
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("download.bin");
    let clean: String = base
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let clean = clean.trim_end_matches([' ', '.']);
    let stem = clean.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9'));
    if clean.is_empty() {
        "download.bin".to_string()
    } else if reserved {
        format!("_{clean}")
    } else {
        clean.to_owned()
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
        let (header, sample_rows, row_count) = csv_preview(text);
        return Some(json!({
            "kind": "csv",
            "headers": header,
            "row_count": row_count,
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

fn csv_preview(text: &str) -> (Vec<String>, Vec<Vec<String>>, usize) {
    let mut rows = Vec::new();
    let mut count: usize = 0;
    let mut record = |row: Vec<String>| {
        if rows.len() < 6 {
            rows.push(row);
        }
        count += 1;
    };
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted || field.is_empty() => quoted = !quoted,
            ',' if !quoted => row.push(std::mem::take(&mut field)),
            '\r' if !quoted && chars.peek() == Some(&'\n') => {}
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                record(std::mem::take(&mut row));
            }
            _ => field.push(c),
        }
    }
    if !row.is_empty() || !field.is_empty() || text.ends_with('"') {
        row.push(field);
        record(row);
    }
    let mut rows = rows.into_iter();
    (
        rows.next().unwrap_or_default(),
        rows.collect(),
        count.saturating_sub(1),
    )
}

fn percent_decode(input: &str) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len());
    let mut bytes = input.as_bytes().iter().copied().peekable();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let mut lookahead = bytes.clone();
            if let (Some(a), Some(b)) = (lookahead.next(), lookahead.next())
                && let (Some(a), Some(b)) = ((a as char).to_digit(16), (b as char).to_digit(16))
            {
                output.push((a * 16 + b) as u8);
                bytes = lookahead;
                continue;
            }
        }
        output.push(byte);
    }
    output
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
    if href.starts_with("http://")
        || href.starts_with("https://")
        || href.starts_with("data:")
        || href.starts_with("blob:")
    {
        return href.to_string();
    }
    url::Url::parse(base_url)
        .and_then(|base| base.join(href))
        .map(|resolved| resolved.to_string())
        .unwrap_or_else(|_| href.to_string())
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
        percent_decode(payload)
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
    #[test]
    fn extended_filename_and_inline_data_are_percent_decoded() {
        let cd = "attachment; filename=fallback.csv; filename*=UTF-8''r%C3%A9sum%C3%A9%20data.csv";
        assert_eq!(
            infer_download_filename(None, Some(cd), "https://app.test/file"),
            "résumé_data.csv"
        );
        let (mime, bytes) = decode_data_uri("data:text/csv,a%2Cb%0A1%2C2+3").unwrap();
        assert_eq!(mime, "text/csv");
        assert_eq!(bytes, b"a,b\n1,2+3");
    }
    #[test]
    fn filename_is_safe_on_windows() {
        for raw in ["CON", "prn.txt", "Aux.csv.", "NUL", "COM1", "lpt9.json "] {
            assert!(sanitize_filename(raw).starts_with('_'));
        }
        assert_eq!(sanitize_filename("report.txt. "), "report.txt");
        assert_eq!(sanitize_filename(".."), "download.bin");
        assert_eq!(sanitize_filename("COM10"), "COM10");
    }

    #[test]
    fn csv_preview_preserves_quoted_commas_quotes_and_newlines() {
        let (header, rows, count) =
            csv_preview("name,note\r\n\"Smith, Jane\",\"line 1\nline \"\"2\"\"\"\r\n");
        assert_eq!(header, ["name", "note"]);
        assert_eq!(rows, vec![vec!["Smith, Jane", "line 1\nline \"2\""]]);
        assert_eq!(count, 1);
    }
}
