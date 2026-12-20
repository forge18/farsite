//! Zero-`reqwest` localhost HTTP/1.1 JSON client for Unreal Engine 5 `RemoteControl`
//! (`-RCWebControlEnable`, default port 30010) and UDP `SessionFrontend`/`MessageBus` receiver.

use farsite_game_adapter::LogRingBuffer;
use farsite_game_proto::{LogLevel, PerfMetrics};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_HTTP_HEADER_BYTES: usize = 64 * 1024;
const MAX_HTTP_BODY_BYTES: usize = 32 * 1024 * 1024;
/// Standard Unreal Engine `UdpMessaging` / `MessageBus` multicast endpoint.
pub const UE_MESSAGE_BUS_MULTICAST_ADDR: std::net::Ipv4Addr = std::net::Ipv4Addr::new(230, 0, 0, 1);
pub const UE_MESSAGE_BUS_MULTICAST_PORT: u16 = 6666;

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
        self.request_raw_json(method, path, &payload).await
    }

    pub async fn request_raw_json(
        &self,
        method: &str,
        path: &str,
        payload: &[u8],
    ) -> Result<(u16, Value), String> {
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
        req_bytes.extend_from_slice(payload);
        stream
            .write_all(&req_bytes)
            .await
            .map_err(|e| format!("write UE HTTP request: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush UE HTTP request: {e}"))?;

        let raw = tokio::time::timeout(HTTP_TIMEOUT, read_http_response_bounded(&mut stream))
            .await
            .map_err(|_| format!("timeout reading UE RemoteControl reply for {path}"))??;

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
        // UE's `GetBatchRequestStructDelimiters` streams JSON sequentially and maps each
        // `"Body"` to the most recently parsed `"RequestId"`, so `"RequestId"` MUST appear
        // before `"Body"` on the wire (`serde_json::Value` sorts keys alphabetically!).
        let mut buf = String::from(r#"{"Requests":["#);
        for (idx, req) in requests.iter().enumerate() {
            if idx > 0 {
                buf.push(',');
            }
            if let Some(obj) = req.as_object()
                && obj.contains_key("RequestId")
            {
                buf.push('{');
                let mut first = true;
                let mut push_field = |k: &str, v: &Value| -> Result<(), String> {
                    if !first {
                        buf.push(',');
                    }
                    first = false;
                    buf.push_str(&serde_json::to_string(k).map_err(|e| e.to_string())?);
                    buf.push(':');
                    buf.push_str(&serde_json::to_string(v).map_err(|e| e.to_string())?);
                    Ok(())
                };
                for priority_key in ["RequestId", "URL", "Verb"] {
                    if let Some(v) = obj.get(priority_key) {
                        push_field(priority_key, v)?;
                    }
                }
                for (k, v) in obj {
                    if !matches!(k.as_str(), "RequestId" | "URL" | "Verb" | "Body") {
                        push_field(k, v)?;
                    }
                }
                if let Some(v) = obj.get("Body") {
                    push_field("Body", v)?;
                }
                buf.push('}');
            } else {
                buf.push_str(&serde_json::to_string(req).map_err(|e| format!("serialize UE batch item: {e}"))?);
            }
        }
        buf.push_str("]}");
        let (status, val) = self.request_raw_json("PUT", path, buf.as_bytes()).await?;
        check_status(status, path, val)
    }

    pub async fn exec_console(&self, call_path: &str, command: &str) -> Result<Value, String> {
        self.exec_console_with_world(call_path, None, command).await
    }

    pub async fn exec_console_with_world(
        &self,
        call_path: &str,
        world_context: Option<&str>,
        command: &str,
    ) -> Result<Value, String> {
        let mut params = json!({ "Command": command });
        if let Some(ctx) = world_context {
            params["WorldContextObject"] = Value::String(ctx.to_string());
        }
        self.call_function(
            call_path,
            "/Script/Engine.Default__KismetSystemLibrary",
            "ExecuteConsoleCommand",
            params,
        )
        .await
    }
}

async fn read_http_response_bounded(stream: &mut TcpStream) -> Result<Vec<u8>, String> {
    let mut raw = Vec::with_capacity(4096);
    let mut tmp = [0u8; 8192];

    // Phase 1: read headers up to `\r\n\r\n`.
    let header_end = loop {
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if raw.len() > MAX_HTTP_HEADER_BYTES {
            return Err("UE RemoteControl HTTP headers exceeded 64KB cap".into());
        }
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("read UE HTTP headers: {e}"))?;
        if n == 0 {
            return Err("UE RemoteControl closed connection before HTTP headers completed".into());
        }
        raw.extend_from_slice(&tmp[..n]);
    };

    let header_str = std::str::from_utf8(&raw[..header_end])
        .map_err(|e| format!("non-UTF8 HTTP headers: {e}"))?;
    let mut content_length: Option<usize> = None;
    let mut is_chunked = false;
    for line in header_str.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                let len = v
                    .trim()
                    .parse::<usize>()
                    .map_err(|_| format!("invalid Content-Length '{}'", v.trim()))?;
                if len > MAX_HTTP_BODY_BYTES {
                    return Err("UE RemoteControl Content-Length exceeded 32MB safety cap".into());
                }
                content_length = Some(len);
            } else if k.trim().eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let body_start = header_end + 4;

    // Phase 2: read exact body bytes according to Content-Length, chunked framing, or EOF.
    if let Some(cl) = content_length {
        let target_len = body_start + cl;
        while raw.len() < target_len {
            let need = (target_len - raw.len()).min(tmp.len());
            let n = stream
                .read(&mut tmp[..need])
                .await
                .map_err(|e| format!("read UE HTTP body: {e}"))?;
            if n == 0 {
                return Err(format!(
                    "truncated UE HTTP body: got {} of {cl} bytes",
                    raw.len().saturating_sub(body_start)
                ));
            }
            raw.extend_from_slice(&tmp[..n]);
        }
        raw.truncate(target_len);
    } else if is_chunked {
        while !chunked_body_complete(&raw[body_start..]) {
            if raw.len().saturating_sub(body_start) > MAX_HTTP_BODY_BYTES {
                return Err("UE RemoteControl chunked body exceeded 32MB safety cap".into());
            }
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read UE HTTP chunked body: {e}"))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&tmp[..n]);
        }
    } else {
        loop {
            if raw.len().saturating_sub(body_start) > MAX_HTTP_BODY_BYTES {
                return Err("UE RemoteControl response exceeded 32MB safety cap".into());
            }
            let n = stream
                .read(&mut tmp)
                .await
                .map_err(|e| format!("read UE HTTP response: {e}"))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&tmp[..n]);
        }
    }
    Ok(raw)
}

fn chunked_body_complete(mut input: &[u8]) -> bool {
    loop {
        let Some(crlf) = input.windows(2).position(|w| w == b"\r\n") else {
            return false;
        };
        let Ok(size_str) = std::str::from_utf8(&input[..crlf]) else {
            return true; // let decode_chunked return the parse error
        };
        let hex = size_str.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(hex, 16) else {
            return true;
        };
        input = &input[crlf + 2..];
        if size == 0 {
            return input.starts_with(b"\r\n")
                || input.windows(4).any(|w| w == b"\r\n\r\n");
        }
        if input.len() < size + 2 {
            return false;
        }
        input = &input[size + 2..];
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
    let mut saw_zero = false;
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
            if !input.starts_with(b"\r\n") && !input.windows(4).any(|w| w == b"\r\n\r\n") {
                return Err("missing terminal CRLF after zero HTTP chunk".into());
            }
            saw_zero = true;
            break;
        }
        if input.len() < size + 2 {
            return Err("truncated HTTP chunk body".into());
        }
        if &input[size..size + 2] != b"\r\n" {
            return Err("missing trailing CRLF after HTTP chunk body".into());
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    if !saw_zero {
        return Err("incomplete HTTP chunked response (missing zero-length terminator)".into());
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

    /// Join Unreal Engine's standard UDP MessageBus multicast group (default `230.0.0.1:6666`)
    /// with `SO_REUSEADDR` (and `SO_REUSEPORT` on Unix) so it coexists with UnrealEditor `-Messaging`.
    pub async fn bind_multicast(
        group: std::net::Ipv4Addr,
        port: u16,
    ) -> Result<Self, String> {
        let sock = socket2::Socket::new(
            socket2::Domain::IPV4,
            socket2::Type::DGRAM,
            Some(socket2::Protocol::UDP),
        )
        .map_err(|e| format!("create UE MessageBus multicast socket: {e}"))?;
        let _ = sock.set_reuse_address(true);
        #[cfg(all(unix, not(target_os = "solaris")))]
        let _ = sock.set_reuse_port(true);
        sock.set_nonblocking(true)
            .map_err(|e| format!("set nonblocking UE multicast socket: {e}"))?;
        let bind_sa = std::net::SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, port);
        sock.bind(&socket2::SockAddr::from(bind_sa))
            .map_err(|e| format!("bind UE MessageBus multicast 0.0.0.0:{port}: {e}"))?;
        let std_sock: std::net::UdpSocket = sock.into();
        let socket = UdpSocket::from_std(std_sock)
            .map_err(|e| format!("convert UE multicast socket to tokio: {e}"))?;
        socket
            .join_multicast_v4(group, std::net::Ipv4Addr::UNSPECIFIED)
            .map_err(|e| format!("join multicast {group}:{port}: {e}"))?;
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

    /// Drain all currently queued UDP telemetry packets (JSON, UE CBOR, or plaintext) without blocking.
    pub fn drain_into(&self, logs: &mut LogRingBuffer, perf: &mut PerfMetrics) {
        let mut buf = [0u8; 8192];
        while let Ok((n, _)) = self.socket.try_recv_from(&mut buf) {
            let pkt = &buf[..n];
            if let Ok(val) = serde_json::from_slice::<Value>(pkt) {
                ingest_udp_json(&val, logs, perf);
            } else if let Some(val) = decode_cbor_message(pkt) {
                ingest_udp_json(&val, logs, perf);
            } else {
                let text = String::from_utf8_lossy(pkt);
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

/// Minimal CBOR decoder for Unreal Engine 5 `FCborStructDeserializerBackend` MessageBus payloads.
fn decode_cbor_message(pkt: &[u8]) -> Option<Value> {
    if pkt.is_empty() || pkt[0] == b'{' || pkt[0] == b'[' {
        return None;
    }
    let mut off = 0usize;
    let val = decode_cbor_item(pkt, &mut off, 0)?;
    if val.is_object() { Some(val) } else { None }
}

fn decode_cbor_item(buf: &[u8], off: &mut usize, depth: usize) -> Option<Value> {
    if depth > 16 || *off >= buf.len() {
        return None;
    }
    let ib = buf[*off];
    *off += 1;
    let major = ib >> 5;
    let ai = ib & 0x1f;

    let read_arg = |ai: u8, buf: &[u8], off: &mut usize| -> Option<u64> {
        match ai {
            0..=23 => Some(u64::from(ai)),
            24 => {
                let b = *buf.get(*off)?;
                *off += 1;
                Some(u64::from(b))
            }
            25 => {
                let s = buf.get(*off..*off + 2)?;
                *off += 2;
                Some(u64::from(u16::from_be_bytes([s[0], s[1]])))
            }
            26 => {
                let s = buf.get(*off..*off + 4)?;
                *off += 4;
                Some(u64::from(u32::from_be_bytes([s[0], s[1], s[2], s[3]])))
            }
            27 => {
                let s = buf.get(*off..*off + 8)?;
                *off += 8;
                Some(u64::from_be_bytes([
                    s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7],
                ]))
            }
            _ => None,
        }
    };

    match major {
        0 => Some(json!(read_arg(ai, buf, off)?)),
        1 => {
            let n = read_arg(ai, buf, off)?;
            Some(json!(-1i128 - i128::from(n)))
        }
        2 => {
            let len = usize::try_from(read_arg(ai, buf, off)?).ok()?;
            let s = buf.get(*off..*off + len)?;
            *off += len;
            Some(Value::String(String::from_utf8_lossy(s).into_owned()))
        }
        3 => {
            let len = usize::try_from(read_arg(ai, buf, off)?).ok()?;
            let s = buf.get(*off..*off + len)?;
            *off += len;
            Some(Value::String(std::str::from_utf8(s).ok()?.to_string()))
        }
        4 => {
            let mut arr = Vec::new();
            if ai == 31 {
                while *off < buf.len() && buf[*off] != 0xff {
                    arr.push(decode_cbor_item(buf, off, depth + 1)?);
                }
                if buf.get(*off) == Some(&0xff) {
                    *off += 1;
                }
            } else {
                let len = usize::try_from(read_arg(ai, buf, off)?).ok()?.min(4096);
                for _ in 0..len {
                    arr.push(decode_cbor_item(buf, off, depth + 1)?);
                }
            }
            Some(Value::Array(arr))
        }
        5 => {
            let mut map = serde_json::Map::new();
            if ai == 31 {
                while *off < buf.len() && buf[*off] != 0xff {
                    let k = decode_cbor_item(buf, off, depth + 1)?;
                    let v = decode_cbor_item(buf, off, depth + 1)?;
                    if let Some(ks) = k.as_str() {
                        map.insert(ks.to_string(), v);
                    }
                }
                if buf.get(*off) == Some(&0xff) {
                    *off += 1;
                }
            } else {
                let len = usize::try_from(read_arg(ai, buf, off)?).ok()?.min(4096);
                for _ in 0..len {
                    let k = decode_cbor_item(buf, off, depth + 1)?;
                    let v = decode_cbor_item(buf, off, depth + 1)?;
                    if let Some(ks) = k.as_str() {
                        map.insert(ks.to_string(), v);
                    }
                }
            }
            Some(Value::Object(map))
        }
        6 => {
            let _tag = read_arg(ai, buf, off)?;
            decode_cbor_item(buf, off, depth + 1)
        }
        7 => match ai {
            20 => Some(Value::Bool(false)),
            21 => Some(Value::Bool(true)),
            22 | 23 => Some(Value::Null),
            26 => {
                let s = buf.get(*off..*off + 4)?;
                *off += 4;
                let f = f32::from_be_bytes([s[0], s[1], s[2], s[3]]);
                Some(json!(f))
            }
            27 => {
                let s = buf.get(*off..*off + 8)?;
                *off += 8;
                let f = f64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
                Some(json!(f))
            }
            _ => None,
        },
        _ => None,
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

/// Optional WebSocket client for Unreal Engine 5 `RemoteControl` push events (`ws://host:30020`)
/// and PixelStreaming signaling/frame notifications.
pub struct RemoteControlWsClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    url: String,
    latest_frame: Option<Vec<u8>>,
}

impl RemoteControlWsClient {
    pub async fn connect(ws_url: &str) -> Result<Self, String> {
        let (ws, _) = tokio::time::timeout(HTTP_TIMEOUT, connect_async(ws_url))
            .await
            .map_err(|_| format!("timeout connecting to UE WebSocket at {ws_url}"))?
            .map_err(|e| format!("connect UE WebSocket {ws_url}: {e}"))?;
        Ok(Self {
            ws,
            url: ws_url.to_string(),
            latest_frame: None,
        })
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    /// Take the most recent binary image frame pushed over PixelStreaming / WS (if any).
    pub fn take_latest_frame(&mut self) -> Option<Vec<u8>> {
        self.latest_frame.take()
    }

    pub async fn subscribe_preset(&mut self, preset_name: &str) -> Result<(), String> {
        let payload = json!({
            "MessageName": "preset.register",
            "Parameters": { "PresetName": preset_name }
        });
        self.ws
            .send(Message::Text(payload.to_string().into()))
            .await
            .map_err(|e| format!("send UE WS subscribe: {e}"))
    }

    /// Non-blocking drain of queued RemoteControl / PixelStreaming WebSocket messages.
    pub async fn drain_events(&mut self, logs: &mut LogRingBuffer, perf: &mut PerfMetrics) {
        for _ in 0..32 {
            let Ok(Some(Ok(msg))) =
                tokio::time::timeout(Duration::from_millis(5), self.ws.next()).await
            else {
                break;
            };
            match msg {
                Message::Text(txt) => {
                    if let Ok(val) = serde_json::from_str::<Value>(&txt) {
                        ingest_udp_json(&val, logs, perf);
                        if let Some(ev_type) = val.get("Type").and_then(Value::as_str) {
                            logs.push(
                                LogLevel::Info,
                                "unreal.ws",
                                format!("event:{ev_type}"),
                                None,
                            );
                        }
                    }
                }
                Message::Binary(bin) if !bin.is_empty() => {
                    self.latest_frame = Some(bin.to_vec());
                }
                _ => {}
            }
        }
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
