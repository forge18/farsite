//! Mono/IL2CPP Soft Debugger (`SDB`) TCP client (JDWP-style binary framing with serialized
//! `VM_SUSPEND` / `VM_RESUME` locking) and Unity `PlayerConnection` TCP client
//! (Console logs, Profiler metrics, and `FrameDebugger` render targets).

use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_adapter::{BufferCapture, FrameCapture, LogRingBuffer};
use farsite_game_proto::{BufferKind, LogLevel, PerfMetrics};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Mutex;

pub const SDB_HANDSHAKE: &[u8; 13] = b"DWP-Handshake";
pub const SDB_HEADER_LEN: usize = 11;
pub const SDB_FLAG_REPLY: u8 = 0x80;

// Mono Soft Debugger command sets & command IDs (`mono/mini/debugger-agent.c`).
pub const CMD_SET_VM: u8 = 1;
pub const CMD_VM_VERSION: u8 = 1;
pub const CMD_VM_SUSPEND: u8 = 3;
pub const CMD_VM_RESUME: u8 = 4;
pub const CMD_VM_INVOKE_METHOD: u8 = 7;

pub const CMD_SET_OBJECT_REF: u8 = 9;
pub const CMD_OBJ_GET_VALUES: u8 = 2;
pub const CMD_OBJ_SET_VALUES: u8 = 3;

// Unity PlayerConnection message channel tags (16-byte GUIDs).
pub const PC_GUID_LOG: [u8; 16] = *b"UNITY_LOG_CHAN01";
pub const PC_GUID_PROFILER: [u8; 16] = *b"UNITY_PROF_CHAN1";
pub const PC_GUID_FRAME_DBG: [u8; 16] = *b"UNITY_FDBG_CHAN1";

const IO_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PACKET_BYTES: usize = 64 * 1024 * 1024;

/// Decoded Mono/IL2CPP SDB command packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdbCommandPacket {
    pub id: u32,
    pub cmd_set: u8,
    pub cmd: u8,
    pub payload: Vec<u8>,
}

/// Decoded Mono/IL2CPP SDB reply packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdbReplyPacket {
    pub id: u32,
    pub error_code: u16,
    pub payload: Vec<u8>,
}

/// Encode an 11-byte big-endian SDB command packet.
pub fn encode_sdb_command(id: u32, cmd_set: u8, cmd: u8, payload: &[u8]) -> Vec<u8> {
    let total_len = (SDB_HEADER_LEN + payload.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_be_bytes());
    out.extend_from_slice(&id.to_be_bytes());
    out.push(0x00); // command flags
    out.push(cmd_set);
    out.push(cmd);
    out.extend_from_slice(payload);
    out
}

/// Encode an 11-byte big-endian SDB reply packet (used by servers and mock peers).
pub fn encode_sdb_reply(id: u32, error_code: u16, payload: &[u8]) -> Vec<u8> {
    let total_len = (SDB_HEADER_LEN + payload.len()) as u32;
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&total_len.to_be_bytes());
    out.extend_from_slice(&id.to_be_bytes());
    out.push(SDB_FLAG_REPLY);
    out.extend_from_slice(&error_code.to_be_bytes());
    out.extend_from_slice(payload);
    out
}

/// Read one SDB command packet from a TCP stream (for mock/peer implementations).
pub async fn read_sdb_command(stream: &mut TcpStream) -> Result<SdbCommandPacket, String> {
    let mut hdr = [0u8; SDB_HEADER_LEN];
    stream
        .read_exact(&mut hdr)
        .await
        .map_err(|e| format!("read SDB command header: {e}"))?;
    let total = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as usize;
    if !(SDB_HEADER_LEN..=MAX_PACKET_BYTES).contains(&total) {
        return Err(format!("invalid SDB packet length: {total}"));
    }
    let id = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
    let cmd_set = hdr[9];
    let cmd = hdr[10];
    let mut payload = vec![0u8; total - SDB_HEADER_LEN];
    if !payload.is_empty() {
        stream
            .read_exact(&mut payload)
            .await
            .map_err(|e| format!("read SDB command payload: {e}"))?;
    }
    Ok(SdbCommandPacket {
        id,
        cmd_set,
        cmd,
        payload,
    })
}

/// Read one SDB reply packet from a TCP stream.
pub async fn read_sdb_reply(stream: &mut TcpStream) -> Result<SdbReplyPacket, String> {
    let mut hdr = [0u8; SDB_HEADER_LEN];
    stream
        .read_exact(&mut hdr)
        .await
        .map_err(|e| format!("read SDB reply header: {e}"))?;
    let total = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as usize;
    if !(SDB_HEADER_LEN..=MAX_PACKET_BYTES).contains(&total) {
        return Err(format!("invalid SDB reply length: {total}"));
    }
    let id = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
    let error_code = u16::from_be_bytes(hdr[9..11].try_into().unwrap());
    let mut payload = vec![0u8; total - SDB_HEADER_LEN];
    if !payload.is_empty() {
        stream
            .read_exact(&mut payload)
            .await
            .map_err(|e| format!("read SDB reply payload: {e}"))?;
    }
    Ok(SdbReplyPacket {
        id,
        error_code,
        payload,
    })
}

/// Serialized Mono/IL2CPP Soft Debugger TCP client.
///
/// All commands—including `VM_SUSPEND` / `VM_RESUME` bookended invocations—are serialized
/// behind an internal async [`Mutex`] so the Unity VM is never left suspended or interleaved.
pub struct SdbClient {
    inner: Mutex<SdbInner>,
    endpoint: String,
    vm_version: String,
}

struct SdbInner {
    stream: TcpStream,
    next_id: u32,
}

impl SdbClient {
    pub async fn connect(addr: &str) -> Result<Self, String> {
        let host_port = addr
            .trim()
            .trim_start_matches("sdb://")
            .trim_start_matches("unity://");
        let mut stream = tokio::time::timeout(IO_TIMEOUT, TcpStream::connect(host_port))
            .await
            .map_err(|_| format!("timeout connecting to Unity SDB at {host_port}"))?
            .map_err(|e| format!("connect Unity SDB {host_port}: {e}"))?;

        stream
            .write_all(SDB_HANDSHAKE)
            .await
            .map_err(|e| format!("write SDB handshake: {e}"))?;
        stream
            .flush()
            .await
            .map_err(|e| format!("flush SDB handshake: {e}"))?;

        let mut ack = [0u8; 13];
        tokio::time::timeout(IO_TIMEOUT, stream.read_exact(&mut ack))
            .await
            .map_err(|_| "timeout awaiting Unity SDB handshake".to_string())?
            .map_err(|e| format!("read SDB handshake: {e}"))?;
        if &ack != SDB_HANDSHAKE {
            return Err("unexpected Unity SDB handshake bytes".into());
        }

        let client = Self {
            inner: Mutex::new(SdbInner { stream, next_id: 1 }),
            endpoint: format!("sdb://{host_port}"),
            vm_version: String::new(),
        };
        let ver_reply = client.send_raw(CMD_SET_VM, CMD_VM_VERSION, &[]).await?;
        let vm_version = String::from_utf8_lossy(&ver_reply.payload)
            .trim_matches('\0')
            .to_string();
        Ok(Self { vm_version, ..client })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn vm_version(&self) -> &str {
        &self.vm_version
    }

    async fn send_raw_locked(
        inner: &mut SdbInner,
        cmd_set: u8,
        cmd: u8,
        payload: &[u8],
    ) -> Result<SdbReplyPacket, String> {
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1).max(1);
        let pkt = encode_sdb_command(id, cmd_set, cmd, payload);
        inner
            .stream
            .write_all(&pkt)
            .await
            .map_err(|e| format!("write SDB cmd ({cmd_set},{cmd}): {e}"))?;
        inner
            .stream
            .flush()
            .await
            .map_err(|e| format!("flush SDB cmd: {e}"))?;

        let reply = tokio::time::timeout(IO_TIMEOUT, read_sdb_reply(&mut inner.stream))
            .await
            .map_err(|_| format!("timeout reading SDB reply for ({cmd_set},{cmd})"))??;
        if reply.error_code != 0 {
            return Err(format!(
                "Unity SDB error_code={} on ({cmd_set},{cmd})",
                reply.error_code
            ));
        }
        Ok(reply)
    }

    pub async fn send_raw(
        &self,
        cmd_set: u8,
        cmd: u8,
        payload: &[u8],
    ) -> Result<SdbReplyPacket, String> {
        let mut inner = self.inner.lock().await;
        Self::send_raw_locked(&mut inner, cmd_set, cmd, payload).await
    }

    /// Execute a bookended `VM_SUSPEND` -> `INVOKE_METHOD` -> `VM_RESUME` call under the
    /// serialized VM lock, guaranteeing `VM_RESUME` always runs even if the call fails.
    pub async fn invoke_suspended(
        &self,
        target: &str,
        method: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let mut inner = self.inner.lock().await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_SUSPEND, &[]).await?;
        let req_bytes = serde_json::to_vec(&json!({
            "target": target,
            "method": method,
            "args": args,
        }))
        .map_err(|e| format!("encode SDB invoke payload: {e}"))?;
        let call_res =
            Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_INVOKE_METHOD, &req_bytes).await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_RESUME, &[]).await;
        let reply = call_res?;
        if reply.payload.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&reply.payload)
            .map_err(|e| format!("decode SDB invoke reply JSON: {e}"))
    }

    /// Read fields on a Unity `ObjectRef` inside a serialized `VM_SUSPEND`/`VM_RESUME` window.
    pub async fn get_object_values(&self, object_key: &str) -> Result<Value, String> {
        let mut inner = self.inner.lock().await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_SUSPEND, &[]).await?;
        let req = serde_json::to_vec(&json!({ "object": object_key }))
            .map_err(|e| format!("encode SDB get_values: {e}"))?;
        let res = Self::send_raw_locked(&mut inner, CMD_SET_OBJECT_REF, CMD_OBJ_GET_VALUES, &req).await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_RESUME, &[]).await;
        let reply = res?;
        serde_json::from_slice(&reply.payload).map_err(|e| format!("decode SDB values JSON: {e}"))
    }

    /// Write a field on a Unity `ObjectRef` inside a serialized `VM_SUSPEND`/`VM_RESUME` window.
    pub async fn set_object_value(
        &self,
        object_key: &str,
        field: &str,
        value: &Value,
    ) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_SUSPEND, &[]).await?;
        let req = serde_json::to_vec(&json!({
            "object": object_key,
            "field": field,
            "value": value,
        }))
        .map_err(|e| format!("encode SDB set_values: {e}"))?;
        let res = Self::send_raw_locked(&mut inner, CMD_SET_OBJECT_REF, CMD_OBJ_SET_VALUES, &req).await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_RESUME, &[]).await;
        res.map(|_| ())
    }
}

/// Framed Unity `PlayerConnection` TCP client (Console logs, Profiler metrics, `FrameDebugger`).
pub struct PlayerConnectionClient {
    stream: TcpStream,
}

/// Encode a `PlayerConnection` packet `[16-byte GUID][u32 LE len][payload]`.
pub fn encode_player_conn_packet(guid: &[u8; 16], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20 + payload.len());
    out.extend_from_slice(guid);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Read one `PlayerConnection` packet from a TCP stream.
pub async fn read_player_conn_packet(stream: &mut TcpStream) -> Result<([u8; 16], Vec<u8>), String> {
    let mut hdr = [0u8; 20];
    stream
        .read_exact(&mut hdr)
        .await
        .map_err(|e| format!("read PlayerConnection header: {e}"))?;
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&hdr[0..16]);
    let len = u32::from_le_bytes(hdr[16..20].try_into().unwrap()) as usize;
    if len > MAX_PACKET_BYTES {
        return Err(format!("invalid PlayerConnection payload length: {len}"));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        stream
            .read_exact(&mut payload)
            .await
            .map_err(|e| format!("read PlayerConnection payload: {e}"))?;
    }
    Ok((guid, payload))
}

impl PlayerConnectionClient {
    pub async fn connect(addr: &str) -> Result<Self, String> {
        let host_port = addr.trim().trim_start_matches("player://");
        let stream = tokio::time::timeout(IO_TIMEOUT, TcpStream::connect(host_port))
            .await
            .map_err(|_| format!("timeout connecting to Unity PlayerConnection at {host_port}"))?
            .map_err(|e| format!("connect Unity PlayerConnection {host_port}: {e}"))?;
        Ok(Self { stream })
    }

    /// Drain queued Console & Profiler packets without blocking long on idle streams.
    pub async fn poll_telemetry(&mut self, logs: &mut LogRingBuffer, perf: &mut PerfMetrics) {
        for _ in 0..32 {
            let Ok(Ok((guid, payload))) = tokio::time::timeout(
                Duration::from_millis(15),
                read_player_conn_packet(&mut self.stream),
            )
            .await
            else {
                break;
            };
            ingest_player_packet(&guid, &payload, logs, perf);
        }
    }

    /// Request `FrameDebugger` render targets for `kinds`.
    pub async fn capture_frame_debugger_buffers(
        &mut self,
        kinds: &[BufferKind],
        logs: &mut LogRingBuffer,
        perf: &mut PerfMetrics,
    ) -> Result<Vec<BufferCapture>, String> {
        let req = serde_json::to_vec(&json!({ "buffers": kinds }))
            .map_err(|e| format!("encode FrameDebugger request: {e}"))?;
        let pkt = encode_player_conn_packet(&PC_GUID_FRAME_DBG, &req);
        self.stream
            .write_all(&pkt)
            .await
            .map_err(|e| format!("write FrameDebugger request: {e}"))?;
        self.stream
            .flush()
            .await
            .map_err(|e| format!("flush FrameDebugger request: {e}"))?;

        let deadline = tokio::time::Instant::now() + IO_TIMEOUT;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err("timed out waiting for Unity FrameDebugger buffers".into());
            }
            let (guid, payload) = tokio::time::timeout(rem, read_player_conn_packet(&mut self.stream))
                .await
                .map_err(|_| "timed out reading Unity FrameDebugger packet".to_string())??;
            if guid == PC_GUID_FRAME_DBG {
                return decode_frame_debugger_reply(&payload);
            }
            ingest_player_packet(&guid, &payload, logs, perf);
        }
    }
}

fn ingest_player_packet(
    guid: &[u8; 16],
    payload: &[u8],
    logs: &mut LogRingBuffer,
    perf: &mut PerfMetrics,
) {
    let Ok(val) = serde_json::from_slice::<Value>(payload) else {
        return;
    };
    if guid == &PC_GUID_LOG {
        if let Some(msg) = val.get("message").and_then(Value::as_str) {
            let lvl = match val.get("level").and_then(Value::as_str).unwrap_or("info") {
                "error" | "exception" => LogLevel::Error,
                "warn" | "warning" => LogLevel::Warn,
                _ => LogLevel::Info,
            };
            let stack = val.get("stack").and_then(Value::as_str).map(str::to_string);
            logs.push(lvl, "unity.console", msg, stack);
        }
    } else if guid == &PC_GUID_PROFILER {
        if let Some(fps) = val.get("fps").and_then(Value::as_f64) {
            perf.fps = Some(fps as f32);
        }
        if let Some(ft) = val.get("frame_time_ms").and_then(Value::as_f64) {
            perf.frame_time_ms = Some(ft as f32);
        }
        if let Some(vram) = val.get("vram_mb").and_then(Value::as_f64) {
            perf.vram_mb = Some(vram as f32);
        }
        if let Some(mem) = val.get("memory_mb").and_then(Value::as_f64) {
            perf.memory_mb = Some(mem as f32);
        }
        if let Some(draws) = val.get("draw_calls").and_then(Value::as_u64) {
            perf.draw_calls = Some(draws as u32);
        }
    }
}

fn decode_frame_debugger_reply(payload: &[u8]) -> Result<Vec<BufferCapture>, String> {
    let val: Value = serde_json::from_slice(payload)
        .map_err(|e| format!("decode FrameDebugger JSON: {e}"))?;
    let mut out = Vec::new();
    let Some(items) = val.get("buffers").and_then(Value::as_array) else {
        return Ok(out);
    };
    for item in items {
        let kind: BufferKind = serde_json::from_value(
            item.get("kind").cloned().unwrap_or(json!("color")),
        )
        .unwrap_or(BufferKind::Color);
        if let Some(path) = item.get("path").and_then(Value::as_str) {
            let bytes = std::fs::read(path)
                .map_err(|e| format!("read FrameDebugger PNG {path}: {e}"))?;
            let frame = decode_image_to_frame(&bytes).map_err(|e| e.to_string())?;
            out.push(BufferCapture {
                kind,
                frame: FrameCapture::Rgba {
                    width: frame.width,
                    height: frame.height,
                    bytes: frame.rgba,
                },
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sdb_and_player_connection_packets_encode_expected_headers() {
        let cmd = encode_sdb_command(7, CMD_SET_VM, CMD_VM_SUSPEND, b"hi");
        assert_eq!(u32::from_be_bytes(cmd[0..4].try_into().unwrap()), 13);
        assert_eq!(u32::from_be_bytes(cmd[4..8].try_into().unwrap()), 7);
        assert_eq!(cmd[8], 0x00);
        assert_eq!((cmd[9], cmd[10]), (CMD_SET_VM, CMD_VM_SUSPEND));

        let rep = encode_sdb_reply(7, 0, b"ok");
        assert_eq!(rep[8], SDB_FLAG_REPLY);
        assert_eq!(u16::from_be_bytes(rep[9..11].try_into().unwrap()), 0);

        let pc = encode_player_conn_packet(&PC_GUID_LOG, b"{}");
        assert_eq!(&pc[0..16], &PC_GUID_LOG);
        assert_eq!(u32::from_le_bytes(pc[16..20].try_into().unwrap()), 2);
    }
}
