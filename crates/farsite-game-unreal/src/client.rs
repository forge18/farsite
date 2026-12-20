//! Zero-`reqwest` localhost HTTP/1.1 JSON client for Unreal Engine 5 `RemoteControl`
//! (`-RCWebControlEnable`, default port 30010) and UDP `SessionFrontend`/`MessageBus` receiver.

use farsite_game_adapter::LogRingBuffer;
use farsite_game_proto::{LogLevel, PerfMetrics};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HTTP_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Minimal localhost HTTP/1.1 JSON client for Unreal's built-in `RemoteControl` API.
#[derive(Debug, Clone)]
pub struct RemoteControlClient {
    host_port: String,
}

impl RemoteControlClient {
    pub fn new(endpoint: &str) -> Self {
        let trimmed = endpoint
            .trim()
            .trim_start_matches("http://")
            .trim_start_matches("https://")
            .trim_start_matches("unreal://")
            .trim_end_matches('/');
        let host_port = trimmed.split('/').next().unwrap_or("127.0.0.1:30010");
        Self {
            host_port: host_port.to_string(),
        }
    }

    pub fn host_port(&self) -> &str {
        &self.host_port
    }

    pub async fn request_json(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Value), String> {
        let payload = body
            .map(|v| serde_json::to_vec(v).map_err(|e| format!("serialize UE JSON: {e}")))
            .transpose()?
            .unwrap_or_default();

        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\nAccept: application/json\r\nConnection: close\r\n",
            self.host_port
        );
        if !payload.is_empty() {
            req.push_str("Content-Type: application/json\r\n");
            req.push_str(&format!("Content-Length: {}\r\n", payload.len()));
        }
        req.push_str("\r\n");

        let mut stream = tokio::time::timeout(HTTP_TIMEOUT, TcpStream::connect(&self.host_port))
            .await
            .map_err(|_| format!("timeout connecting to UE RemoteControl at {}", self.host_port))?
            .map_err(|e| format!("connect UE RemoteControl {}: {e}", self.host_port))?;

        let mut req_bytes = req.into_bytes();
        req_bytes.extend_from_slice(&payload);
        stream
            .write_all(&req_bytes)
            .await
            .map_err(|e| format!("write UE HTTP request: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush UE HTTP request: {e}"))?;

        let mut raw = Vec::new();
        tokio::time::timeout(HTTP_TIMEOUT, stream.read_to_end(&mut raw))
            .await
            .map_err(|_| format!("timeout reading UE RemoteControl reply for {path}"))?
            .map_err(|e| format!("read UE HTTP response: {e}"))?;
        if raw.len() > MAX_HTTP_BODY_BYTES {
            return Err("UE RemoteControl response exceeded 32MB safety cap".into());
        }

        parse_http_json_response(&raw)
    }

    pub async fn info(&self, path: &str) -> Result<Value, String> {
        let (status, val) = self.request_json("GET", path, None).await?;
        check_status(status, path, val)
    }

    pub async fn get_property(
        &self,
        path: &str,
        object_path: &str,
        property_name: Option<&str>,
    ) -> Result<Value, String> {
        let mut body = json!({
            "objectPath": object_path,
            "access": "READ_ACCESS",
        });
        if let Some(prop) = property_name {
            body["propertyName"] = Value::String(prop.to_string());
        }
        let (status, val) = self.request_json("PUT", path, Some(&body)).await?;
        check_status(status, path, val)
    }

    pub async fn set_property(
        &self,
        path: &str,
        object_path: &str,
        property_name: &str,
        value: Value,
    ) -> Result<Value, String> {
        let body = json!({
            "objectPath": object_path,
            "propertyName": property_name,
            "propertyValue": { property_name: value },
            "access": "WRITE_ACCESS",
        });
        let (status, val) = self.request_json("PUT", path, Some(&body)).await?;
        check_status(status, path, val)
    }

    pub async fn call_function(
        &self,
        path: &str,
        object_path: &str,
        function_name: &str,
        parameters: Value,
    ) -> Result<Value, String> {
        let body = json!({
            "objectPath": object_path,
            "functionName": function_name,
            "parameters": parameters,
            "generateTransaction": false,
        });
        let (status, val) = self.request_json("PUT", path, Some(&body)).await?;
        check_status(status, path, val)
    }

    pub async fn batch(&self, path: &str, requests: Vec<Value>) -> Result<Value, String> {
        let body = json!({ "Requests": requests });
        let (status, val) = self.request_json("PUT", path, Some(&body)).await?;
        check_status(status, path, val)
    }

    pub async fn exec_console(&self, call_path: &str, command: &str) -> Result<Value, String> {
        self.call_function(
            call_path,
            "/Script/Engine.Default__KismetSystemLibrary",
            "ExecuteConsoleCommand",
            json!({ "Command": command }),
        )
        .await
    }
}

fn check_status(status: u16, path: &str, val: Value) -> Result<Value, String> {
    if (200..300).contains(&status) {
        Ok(val)
    } else {
        let msg = val
            .get("errorMessage")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| val.to_string());
        Err(format!("UE RemoteControl {path} HTTP {status}: {msg}"))
    }
}

/// Parse an HTTP/1.1 response (handling `Content-Length` and `Transfer-Encoding: chunked`).
pub fn parse_http_json_response(raw: &[u8]) -> Result<(u16, Value), String> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "malformed HTTP response (missing header separator)".to_string())?;
    let header_str = std::str::from_utf8(&raw[..split])
        .map_err(|e| format!("non-UTF8 HTTP headers: {e}"))?;
    let status = header_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .ok_or_else(|| "malformed HTTP status line".to_string())?;
    let is_chunked = header_str.lines().skip(1).any(|line| {
        line.split_once(':').is_some_and(|(k, v)| {
            k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        })
    });
    let raw_body = &raw[split + 4..];
    let body_bytes = if is_chunked {
        decode_chunked(raw_body)?
    } else {
        raw_body.to_vec()
    };
    if body_bytes.is_empty() {
        return Ok((status, Value::Null));
    }
    let val = serde_json::from_slice(&body_bytes)
        .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body_bytes).into_owned()));
    Ok((status, val))
}

fn decode_chunked(mut input: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") {
        let size_str = std::str::from_utf8(&input[..crlf])
            .map_err(|_| "invalid chunk size header".to_string())?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| format!("invalid hex chunk size '{size_str}'"))?;
        input = &input[crlf + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size {
            return Err("truncated HTTP chunk body".into());
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size..];
        if input.starts_with(b"\r\n") {
            input = &input[2..];
        }
    }
    Ok(out)
}

/// Lightweight non-blocking UDP listener for Unreal `SessionFrontend`/`MessageBus`
/// log and profiler datagrams.
pub struct MessageBusUdpReceiver {
    socket: UdpSocket,
    local_addr: String,
}

impl MessageBusUdpReceiver {
    pub async fn bind(addr: &str) -> Result<Self, String> {
        let socket = UdpSocket::bind(addr)
            .await
            .map_err(|e| format!("bind UE MessageBus UDP {addr}: {e}"))?;
        let local_addr = socket
            .local_addr()
            .map_err(|e| format!("UDP local_addr: {e}"))?
            .to_string();
        Ok(Self { socket, local_addr })
    }

    pub fn local_addr(&self) -> &str {
        &self.local_addr
    }

    /// Wait until at least one UDP datagram is readable (bounded by `timeout`), then drain all queued packets.
    pub async fn recv_and_drain_into(
        &self,
        logs: &mut LogRingBuffer,
        perf: &mut PerfMetrics,
        timeout: Duration,
    ) {
        let _ = tokio::time::timeout(timeout, self.socket.readable()).await;
        self.drain_into(logs, perf);
    }

    /// Drain all currently queued UDP telemetry packets without blocking.
    pub fn drain_into(&self, logs: &mut LogRingBuffer, perf: &mut PerfMetrics) {
        let mut buf = [0u8; 8192];
        while let Ok((n, _)) = self.socket.try_recv_from(&mut buf) {
            let text = String::from_utf8_lossy(&buf[..n]);
            if let Ok(val) = serde_json::from_str::<Value>(&text) {
                ingest_udp_json(&val, logs, perf);
            } else {
                let line = text.trim();
                if !line.is_empty() {
                    let level = if line.contains("Error:") {
                        LogLevel::Error
                    } else if line.contains("Warning:") {
                        LogLevel::Warn
                    } else {
                        LogLevel::Info
                    };
                    logs.push(level, "unreal.messagebus", line, None);
                }
            }
        }
    }
}

fn ingest_udp_json(val: &Value, logs: &mut LogRingBuffer, perf: &mut PerfMetrics) {
    if let Some(fps) = val.get("fps").and_then(Value::as_f64) {
        perf.fps = Some(fps as f32);
    }
    if let Some(ft) = val.get("frame_time_ms").and_then(Value::as_f64) {
        perf.frame_time_ms = Some(ft as f32);
    }
    if let Some(vram) = val.get("vram_mb").and_then(Value::as_f64) {
        perf.vram_mb = Some(vram as f32);
    }
    if let Some(draws) = val.get("draw_calls").and_then(Value::as_u64) {
        perf.draw_calls = Some(draws as u32);
    }
    if let Some(msg) = val.get("message").and_then(Value::as_str) {
        let lvl = match val.get("level").and_then(Value::as_str).unwrap_or("info") {
            "error" | "fatal" => LogLevel::Error,
            "warn" | "warning" => LogLevel::Warn,
            "debug" => LogLevel::Debug,
            _ => LogLevel::Info,
        };
        let stack = val.get("stack").and_then(Value::as_str).map(str::to_string);
        logs.push(lvl, "unreal.messagebus", msg, stack);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_parser_handles_content_length_and_chunked_json() {
        let plain = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\r\n{\"ok\":true}";
        let (code, val) = parse_http_json_response(plain).unwrap();
        assert_eq!(code, 200);
        assert_eq!(val["ok"], Value::Bool(true));

        let chunked = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1}\r\n0\r\n\r\n";
        let (code2, val2) = parse_http_json_response(chunked).unwrap();
        assert_eq!(code2, 200);
        assert_eq!(val2["a"], json!(1));
    }
}
