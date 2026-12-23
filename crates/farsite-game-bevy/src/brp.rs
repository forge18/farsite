//! Minimal, loopback-only HTTP/1.1 JSON-RPC 2.0 client for Bevy Remote Protocol (BRP).
//!
//! Built directly over `tokio::net::TcpStream` with bounded reads, strict loopback host
//! enforcement, and zero `reqwest` dependency to keep `farsite-game-*` crates isolated.

use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const BRP_IO_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_BRP_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
const MAX_BRP_HEADER_BYTES: usize = 64 * 1024;

/// Validated loopback HTTP endpoint for a Bevy Remote Protocol server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrpEndpoint {
    pub host: String,
    pub port: u16,
    pub path: String,
}

impl BrpEndpoint {
    pub fn display_url(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("http://{host}:{}{}", self.port, self.path)
    }

    pub fn socket_addr(&self) -> String {
        let host = if self.host.contains(':') {
            format!("[{}]", self.host)
        } else {
            self.host.clone()
        };
        format!("{host}:{}", self.port)
    }
}

/// Parse and strictly validate a loopback BRP URL (`http://127.0.0.1:15702`, `brp://localhost:15702`).
pub fn parse_loopback_brp_url(raw: &str) -> Result<BrpEndpoint, String> {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("brp://"))
        .ok_or_else(|| format!("BRP endpoint must use http:// or brp:// scheme, got '{trimmed}'"))?;
    if rest.contains('@') || rest.contains('\r') || rest.contains('\n') {
        return Err("BRP endpoint must not contain credentials or control characters".into());
    }
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port_str) = if let Some(after_open) = authority.strip_prefix('[') {
        let (h, tail) = after_open
            .split_once(']')
            .ok_or_else(|| format!("unterminated IPv6 host in '{trimmed}'"))?;
        let p = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("missing port in '{trimmed}'"))?;
        (h, p)
    } else {
        authority
            .rsplit_once(':')
            .ok_or_else(|| format!("BRP endpoint requires explicit host:port, got '{trimmed}'"))?
    };

    let host_lc = host.to_ascii_lowercase();
    if !matches!(host_lc.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return Err(format!(
            "refusing non-loopback BRP host '{host}'; only 127.0.0.1, ::1, or localhost is permitted"
        ));
    }
    let port = port_str
        .parse::<u16>()
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| format!("invalid BRP port '{port_str}'"))?;
    let clean_path = if path.is_empty() { "/" } else { path };
    Ok(BrpEndpoint {
        host: host_lc,
        port,
        path: clean_path.to_string(),
    })
}

/// Async HTTP/1.1 JSON-RPC 2.0 client for `bevy_remote`.
#[derive(Debug)]
pub struct BrpClient {
    endpoint: BrpEndpoint,
    next_id: AtomicU64,
}

impl BrpClient {
    pub fn new(endpoint: BrpEndpoint) -> Self {
        Self {
            endpoint,
            next_id: AtomicU64::new(1),
        }
    }

    pub fn endpoint(&self) -> &BrpEndpoint {
        &self.endpoint
    }

    /// Invoke a BRP JSON-RPC method (e.g. `bevy/query`, `bevy/list`, `bevy/get`, `bevy/insert`).
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| format!("encode BRP request: {e}"))?;

        let raw_resp = tokio::time::timeout(BRP_IO_TIMEOUT, self.post_json(&body))
            .await
            .map_err(|_| format!("BRP request '{method}' timed out"))??;

        let parsed: Value = serde_json::from_slice(&raw_resp)
            .map_err(|e| format!("invalid JSON from BRP '{method}': {e}"))?;
        if let Some(err) = parsed.get("error") {
            let msg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("unknown BRP error");
            return Err(format!("BRP error ({method}): {msg}"));
        }
        Ok(parsed.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn post_json(&self, body: &[u8]) -> Result<Vec<u8>, String> {
        let mut stream = TcpStream::connect(self.endpoint.socket_addr())
            .await
            .map_err(|e| format!("connect BRP {}: {e}", self.endpoint.display_url()))?;
        let mut wire = format!(
            "POST {} HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.endpoint.path,
            self.endpoint.socket_addr(),
            body.len()
        )
        .into_bytes();
        wire.extend_from_slice(body);
        stream
            .write_all(&wire)
            .await
            .map_err(|e| format!("write BRP request: {e}"))?;

        let mut buf = Vec::new();
        let mut tmp = [0u8; 8192];
        let mut header_end: Option<usize> = None;
        let mut content_len: Option<usize> = None;
        loop {
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read BRP response: {e}"))?;
            if n == 0 {
                break;
            }
            if buf.len().saturating_add(n) > MAX_BRP_RESPONSE_BYTES {
                return Err("BRP response exceeded 8 MiB limit".into());
            }
            buf.extend_from_slice(&tmp[..n]);
            if header_end.is_none()
                && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
            {
                header_end = Some(pos);
                if let Ok(hdr) = std::str::from_utf8(&buf[..pos]) {
                    content_len = hdr.lines().skip(1).find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.trim()
                            .eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().ok())
                            .flatten()
                    });
                }
            }
            if let (Some(pos), Some(len)) = (header_end, content_len)
                && buf.len() >= pos + 4 + len
            {
                break;
            }
        }
        extract_http_body(&buf)
    }
}

pub(crate) fn extract_http_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response from BRP".to_string())?;
    if header_end > MAX_BRP_HEADER_BYTES {
        return Err("HTTP response headers exceeded 64 KiB".into());
    }
    let header_text = std::str::from_utf8(&raw[..header_end])
        .map_err(|_| "non-UTF8 HTTP headers from BRP".to_string())?;
    let status_line = header_text.lines().next().unwrap_or("");
    let status_code: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| format!("invalid HTTP status line '{status_line}'"))?;
    if !(200..300).contains(&status_code) {
        return Err(format!("BRP HTTP error {status_code}"));
    }

    let is_chunked = header_text.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let body = &raw[header_end + 4..];
    if is_chunked {
        decode_chunked_body(body)
    } else {
        Ok(body.to_vec())
    }
}

fn decode_chunked_body(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let crlf = rest
            .windows(2)
            .position(|w| w == b"\r\n")
            .ok_or_else(|| "malformed chunked BRP response".to_string())?;
        let size_str = std::str::from_utf8(&rest[..crlf])
            .map_err(|_| "invalid chunk size encoding".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("invalid hex chunk size '{size_str}'"))?;
        rest = &rest[crlf + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size + 2 || out.len().saturating_add(size) > MAX_BRP_RESPONSE_BYTES {
            return Err("truncated or oversized chunked BRP body".into());
        }
        out.extend_from_slice(&rest[..size]);
        rest = &rest[size + 2..];
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_loopback_brp_urls_and_rejects_remote_or_credentials() {
        let ok = parse_loopback_brp_url("http://127.0.0.1:15702").unwrap();
        assert_eq!((ok.host.as_str(), ok.port, ok.path.as_str()), ("127.0.0.1", 15702, "/"));
        assert_eq!(parse_loopback_brp_url("brp://localhost:15702/rpc").unwrap().path, "/rpc");
        assert_eq!(parse_loopback_brp_url("http://[::1]:15702").unwrap().host, "::1");

        for bad in [
            "https://127.0.0.1:15702",
            "http://192.168.1.5:15702",
            "http://example.com:15702",
            "http://user:pass@127.0.0.1:15702",
            "http://127.0.0.1:0",
        ] {
            assert!(parse_loopback_brp_url(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn decodes_plain_and_chunked_http_bodies() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Length: 11\r\n\r\n{\"ok\":true}";
        assert_eq!(extract_http_body(plain).unwrap(), b"{\"ok\":true}");

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\n{\"ok\":\r\n5\r\ntrue}\r\n0\r\n\r\n";
        assert_eq!(extract_http_body(chunked).unwrap(), b"{\"ok\":true}");

        let err = b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\n\r\n";
        assert!(extract_http_body(err).is_err());
    }

    #[tokio::test]
    async fn brp_client_surfaces_json_rpc_errors() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf).await;
                let body = r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32601,"message":"unknown component"}}"#;
                let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                let _ = s.write_all(resp.as_bytes()).await;
            }
        });
        let client = BrpClient::new(parse_loopback_brp_url(&format!("http://127.0.0.1:{port}")).unwrap());
        let err = client.call("bevy/get", json!({})).await.unwrap_err();
        assert!(err.contains("unknown component"), "got: {err}");
    }
}
