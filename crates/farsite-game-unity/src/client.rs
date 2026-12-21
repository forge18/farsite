//! Mono/IL2CPP Soft Debugger (`SDB`) TCP client (JDWP-style binary framing with serialized
//! `VM_SUSPEND` / `VM_RESUME` locking) and Unity `PlayerConnection` TCP client
//! (Console logs, Profiler metrics, and `FrameDebugger` render targets).

use farsite_core::image_ops::decode_image_to_frame;
use farsite_game_adapter::{BufferCapture, FrameCapture, LogRingBuffer};
use farsite_game_proto::{BufferKind, GameEngineKind, LogLevel, PerfMetrics, TargetInfo};
use serde_json::{Value, json};
use std::net::Ipv4Addr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Mutex;

pub const SDB_HANDSHAKE: &[u8; 13] = b"DWP-Handshake";
pub const SDB_HEADER_LEN: usize = 11;
pub const SDB_FLAG_REPLY: u8 = 0x80;

// Mono Soft Debugger command sets & command IDs (verified against `mono/mini/debugger-agent.c`
// and `Mono.Debugger.Soft/Connection.cs`).
pub const CMD_SET_VM: u8 = 1;
pub const CMD_VM_VERSION: u8 = 1;
pub const CMD_VM_ALL_THREADS: u8 = 2;
pub const CMD_VM_SUSPEND: u8 = 3;
pub const CMD_VM_RESUME: u8 = 4;
pub const CMD_VM_INVOKE_METHOD: u8 = 7;
pub const CMD_VM_SET_PROTOCOL_VERSION: u8 = 8;
pub const CMD_VM_GET_TYPES: u8 = 12;

pub const CMD_SET_OBJECT_REF: u8 = 9;
pub const CMD_OBJ_GET_TYPE: u8 = 1;
pub const CMD_OBJ_GET_VALUES: u8 = 2;
pub const CMD_OBJ_IS_COLLECTED: u8 = 3;
pub const CMD_OBJ_SET_VALUES: u8 = 6;

pub const CMD_SET_STRING_REF: u8 = 10;
pub const CMD_STRING_REF_GET_VALUE: u8 = 1;

pub const CMD_SET_THREAD: u8 = 11;
pub const CMD_THREAD_GET_NAME: u8 = 2;
pub const CMD_THREAD_GET_INFO: u8 = 4;

pub const CMD_SET_ARRAY_REF: u8 = 13;
pub const CMD_ARRAY_REF_GET_LENGTH: u8 = 1;
pub const CMD_ARRAY_REF_GET_VALUES: u8 = 2;
pub const CMD_ARRAY_REF_SET_VALUES: u8 = 3;

pub const CMD_SET_EVENT_REQUEST: u8 = 15;
pub const CMD_EVENT_REQUEST_SET: u8 = 1;
pub const CMD_EVENT_REQUEST_CLEAR: u8 = 2;

pub const CMD_SET_APPDOMAIN: u8 = 20;
pub const CMD_APPDOMAIN_GET_ROOT_DOMAIN: u8 = 1;
pub const CMD_APPDOMAIN_GET_ASSEMBLIES: u8 = 3;
pub const CMD_APPDOMAIN_CREATE_STRING: u8 = 5;

pub const CMD_SET_ASSEMBLY: u8 = 21;
pub const CMD_ASSEMBLY_GET_TYPE: u8 = 5;
pub const CMD_ASSEMBLY_GET_NAME: u8 = 6;

pub const CMD_SET_METHOD: u8 = 22;
pub const CMD_METHOD_GET_NAME: u8 = 1;
pub const CMD_METHOD_GET_PARAM_INFO: u8 = 4;
pub const CMD_METHOD_MAKE_GENERIC_METHOD: u8 = 10;

pub const CMD_SET_TYPE: u8 = 23;
pub const CMD_TYPE_GET_INFO: u8 = 1;
pub const CMD_TYPE_GET_METHODS: u8 = 2;
pub const CMD_TYPE_GET_FIELDS: u8 = 3;
pub const CMD_TYPE_GET_OBJECT: u8 = 5;
pub const CMD_TYPE_GET_PROPERTIES: u8 = 9;

pub const CMD_SET_EVENT: u8 = 64;
pub const CMD_EVENT_COMPOSITE: u8 = 100;

pub const EVENT_KIND_METHOD_ENTRY: u8 = 6;
pub const SUSPEND_POLICY_ALL: u8 = 2;
pub const MOD_KIND_COUNT: u8 = 1;
pub const MOD_KIND_THREAD_ONLY: u8 = 3;

pub const INVOKE_FLAG_DISABLE_BREAKPOINTS: u32 = 1;
pub const INVOKE_FLAG_SINGLE_THREADED: u32 = 2;

pub const SDB_ERR_NOT_SUSPENDED: u16 = 101;

// Mono SDB `ElementType` / `ValueTypeId` wire value tags.
pub const SDB_TYPE_VOID: u8 = 0x01;
pub const SDB_TYPE_BOOLEAN: u8 = 0x02;
pub const SDB_TYPE_CHAR: u8 = 0x03;
pub const SDB_TYPE_I1: u8 = 0x04;
pub const SDB_TYPE_U1: u8 = 0x05;
pub const SDB_TYPE_I2: u8 = 0x06;
pub const SDB_TYPE_U2: u8 = 0x07;
pub const SDB_TYPE_I4: u8 = 0x08;
pub const SDB_TYPE_U4: u8 = 0x09;
pub const SDB_TYPE_I8: u8 = 0x0a;
pub const SDB_TYPE_U8: u8 = 0x0b;
pub const SDB_TYPE_R4: u8 = 0x0c;
pub const SDB_TYPE_R8: u8 = 0x0d;
pub const SDB_TYPE_STRING: u8 = 0x0e;
pub const SDB_TYPE_PTR: u8 = 0x0f;
pub const SDB_TYPE_VALUETYPE: u8 = 0x11;
pub const SDB_TYPE_CLASS: u8 = 0x12;
pub const SDB_TYPE_ARRAY: u8 = 0x14;
pub const SDB_TYPE_I: u8 = 0x18;
pub const SDB_TYPE_U: u8 = 0x19;
pub const SDB_TYPE_FNPTR: u8 = 0x1b;
pub const SDB_TYPE_OBJECT: u8 = 0x1c;
pub const SDB_TYPE_SZARRAY: u8 = 0x1d;
pub const SDB_TYPE_NULL: u8 = 0xf0;
pub const SDB_VALUE_TYPE_ID_TYPE: u8 = 0xf1;
pub const SDB_VALUE_TYPE_ID_PARENT_VTYPE: u8 = 0xf2;
pub const SDB_VALUE_TYPE_ID_FIXED_ARRAY: u8 = 0xf3;

/// Wire payload format auto-negotiated from the `VM_VERSION` reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SdbWireFormat {
    /// Standard Mono/IL2CPP binary SDB framing (`[u32 len][utf8][u32 major][u32 minor]`).
    NativeBinary { major: u32, minor: u32 },
    /// Lightweight JSON-over-SDB bridge framing used by custom proxies/test harnesses.
    JsonBridge,
}

/// Typed Mono SDB binary value (`Connection.cs` `ReadValue`/`WriteValue`).
#[derive(Debug, Clone, PartialEq)]
pub enum SdbWireValue {
    Void,
    Null,
    Bool(bool),
    U8(u8),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F32(f32),
    F64(f64),
    StringId(u32),
    ObjectId(u32),
    ValueType {
        is_enum: bool,
        klass: u32,
        fields: Vec<SdbWireValue>,
    },
}

/// Decoded Mono SDB property metadata (`CMD_TYPE_GET_PROPERTIES`).
#[derive(Debug, Clone)]
pub struct SdbPropertyInfo {
    pub id: u32,
    pub name: String,
    pub get_method: u32,
    pub set_method: u32,
    pub attrs: u32,
}

/// Decoded Mono SDB type metadata (`CMD_TYPE_GET_INFO`).
#[derive(Debug, Clone)]
pub struct SdbTypeInfo {
    pub namespace: String,
    pub name: String,
    pub full_name: String,
    pub base_type: u32,
}

/// Decoded Mono SDB field metadata (`CMD_TYPE_GET_FIELDS`).
#[derive(Debug, Clone)]
pub struct SdbFieldInfo {
    pub id: u32,
    pub name: String,
    pub type_id: u32,
    pub attrs: u32,
}

pub fn encode_sdb_string(out: &mut Vec<u8>, s: &str) {
    out.extend_from_slice(&(s.len() as u32).to_be_bytes());
    out.extend_from_slice(s.as_bytes());
}

pub fn decode_sdb_string(buf: &[u8], pos: &mut usize) -> Option<String> {
    if *pos + 4 > buf.len() {
        return None;
    }
    let len = u32::from_be_bytes(buf[*pos..*pos + 4].try_into().ok()?) as usize;
    *pos += 4;
    if *pos + len > buf.len() {
        return None;
    }
    let s = std::str::from_utf8(&buf[*pos..*pos + len]).ok()?.to_string();
    *pos += len;
    Some(s)
}

pub fn decode_sdb_utf16_string(buf: &[u8], pos: &mut usize) -> Option<String> {
    if *pos + 4 > buf.len() {
        return None;
    }
    let byte_len = u32::from_be_bytes(buf[*pos..*pos + 4].try_into().ok()?) as usize;
    *pos += 4;
    if *pos + byte_len > buf.len() {
        return None;
    }
    let raw = &buf[*pos..*pos + byte_len];
    *pos += byte_len;
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

pub fn encode_sdb_value(out: &mut Vec<u8>, val: &SdbWireValue) {
    match val {
        SdbWireValue::Void => out.push(SDB_TYPE_VOID),
        SdbWireValue::Null => out.push(SDB_TYPE_NULL),
        SdbWireValue::Bool(b) => {
            out.push(SDB_TYPE_BOOLEAN);
            out.extend_from_slice(&(i32::from(*b)).to_be_bytes());
        }
        SdbWireValue::U8(v) => {
            out.push(SDB_TYPE_U1);
            out.extend_from_slice(&i32::from(*v).to_be_bytes());
        }
        SdbWireValue::U16(v) => {
            out.push(SDB_TYPE_U2);
            out.extend_from_slice(&i32::from(*v).to_be_bytes());
        }
        SdbWireValue::I32(v) => {
            out.push(SDB_TYPE_I4);
            out.extend_from_slice(&v.to_be_bytes());
        }
        SdbWireValue::U32(v) => {
            out.push(SDB_TYPE_U4);
            out.extend_from_slice(&v.to_be_bytes());
        }
        SdbWireValue::I64(v) => {
            out.push(SDB_TYPE_I8);
            out.extend_from_slice(&v.to_be_bytes());
        }
        SdbWireValue::U64(v) => {
            out.push(SDB_TYPE_U8);
            out.extend_from_slice(&v.to_be_bytes());
        }
        SdbWireValue::F32(v) => {
            out.push(SDB_TYPE_R4);
            out.extend_from_slice(&v.to_be_bytes());
        }
        SdbWireValue::F64(v) => {
            out.push(SDB_TYPE_R8);
            out.extend_from_slice(&v.to_be_bytes());
        }
        SdbWireValue::StringId(id) => {
            out.push(SDB_TYPE_STRING);
            out.extend_from_slice(&id.to_be_bytes());
        }
        SdbWireValue::ObjectId(id) => {
            out.push(SDB_TYPE_OBJECT);
            out.extend_from_slice(&id.to_be_bytes());
        }
        SdbWireValue::ValueType {
            klass,
            fields,
            ..
        } => {
            out.push(SDB_TYPE_VALUETYPE);
            // Mono rejects `is_enum == 1` with ERR_NOT_IMPLEMENTED (`debugger-agent.c:5603`).
            out.push(0);
            out.extend_from_slice(&klass.to_be_bytes());
            out.extend_from_slice(&(fields.len() as u32).to_be_bytes());
            for f in fields {
                encode_sdb_value(out, f);
            }
        }
    }
}

pub fn decode_sdb_value(buf: &[u8], pos: &mut usize) -> Option<SdbWireValue> {
    decode_sdb_value_proto(buf, pos, 2, 61, 0)
}

pub fn decode_sdb_value_for_version(
    buf: &[u8],
    pos: &mut usize,
    major: u32,
    minor: u32,
) -> Option<SdbWireValue> {
    decode_sdb_value_proto(buf, pos, major, minor, 0)
}

fn decode_sdb_value_proto(
    buf: &[u8],
    pos: &mut usize,
    major: u32,
    minor: u32,
    depth: usize,
) -> Option<SdbWireValue> {
    if depth > 16 {
        return None;
    }
    let tag = *buf.get(*pos)?;
    *pos += 1;
    match tag {
        SDB_TYPE_VOID => Some(SdbWireValue::Void),
        SDB_TYPE_NULL => Some(SdbWireValue::Null),
        SDB_TYPE_BOOLEAN => {
            let v = i32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::Bool(v != 0))
        }
        SDB_TYPE_U1 => {
            let v = i32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::U8(v as u8))
        }
        SDB_TYPE_U2 => {
            let v = i32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::U16(v as u16))
        }
        SDB_TYPE_I1 | SDB_TYPE_I2 | SDB_TYPE_CHAR | SDB_TYPE_I4 => {
            let v = i32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::I32(v))
        }
        SDB_TYPE_U4 => {
            let v = u32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::U32(v))
        }
        SDB_TYPE_I8 | SDB_TYPE_I => {
            let v = i64::from_be_bytes(buf.get(*pos..*pos + 8)?.try_into().ok()?);
            *pos += 8;
            Some(SdbWireValue::I64(v))
        }
        SDB_TYPE_U8 | SDB_TYPE_U => {
            let v = u64::from_be_bytes(buf.get(*pos..*pos + 8)?.try_into().ok()?);
            *pos += 8;
            Some(SdbWireValue::U64(v))
        }
        SDB_TYPE_PTR | SDB_TYPE_FNPTR => {
            let v = u64::from_be_bytes(buf.get(*pos..*pos + 8)?.try_into().ok()?);
            *pos += 8;
            if major > 2 || (major == 2 && minor >= 46) {
                let _ptr_type = buf.get(*pos..*pos + 4)?;
                *pos += 4;
            }
            Some(SdbWireValue::U64(v))
        }
        SDB_TYPE_R4 => {
            let v = f32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::F32(v))
        }
        SDB_TYPE_R8 => {
            let v = f64::from_be_bytes(buf.get(*pos..*pos + 8)?.try_into().ok()?);
            *pos += 8;
            Some(SdbWireValue::F64(v))
        }
        SDB_TYPE_STRING => {
            let id = u32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::StringId(id))
        }
        SDB_TYPE_OBJECT | SDB_TYPE_CLASS | SDB_TYPE_ARRAY | SDB_TYPE_SZARRAY => {
            let id = u32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::ObjectId(id))
        }
        SDB_TYPE_VALUETYPE => {
            let is_enum = *buf.get(*pos)? != 0;
            *pos += 1;
            let klass = u32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            let nfields = u32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
            *pos += 4;
            if nfields > 256 {
                return None;
            }
            let mut fields = Vec::with_capacity(nfields);
            for _ in 0..nfields {
                fields.push(decode_sdb_value_proto(buf, pos, major, minor, depth + 1)?);
            }
            Some(SdbWireValue::ValueType {
                is_enum,
                klass,
                fields,
            })
        }
        SDB_VALUE_TYPE_ID_TYPE => {
            let tid = u32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::ObjectId(tid))
        }
        SDB_VALUE_TYPE_ID_PARENT_VTYPE => {
            let idx = i32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?);
            *pos += 4;
            Some(SdbWireValue::I32(idx))
        }
        SDB_VALUE_TYPE_ID_FIXED_ARRAY => {
            let etype = *buf.get(*pos)?;
            *pos += 1;
            let len = u32::from_be_bytes(buf.get(*pos..*pos + 4)?.try_into().ok()?) as usize;
            *pos += 4;
            if len > 4096 {
                return None;
            }
            let elem_bytes = match etype {
                SDB_TYPE_I8 | SDB_TYPE_U8 | SDB_TYPE_R8 => 8usize,
                _ => 4usize,
            };
            let skip = len.checked_mul(elem_bytes)?;
            let _ = buf.get(*pos..*pos + skip)?;
            *pos += skip;
            Some(SdbWireValue::Null)
        }
        _ => None,
    }
}

impl SdbWireValue {
    pub fn from_json(v: &Value) -> Self {
        match v {
            Value::Null => Self::Null,
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if let Ok(i32v) = i32::try_from(i) {
                        Self::I32(i32v)
                    } else {
                        Self::I64(i)
                    }
                } else {
                    Self::F32(n.as_f64().unwrap_or(0.0) as f32)
                }
            }
            _ => Self::Null,
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match *self {
            Self::F32(v) => Some(v),
            Self::F64(v) => Some(v as f32),
            Self::U8(v) => Some(f32::from(v)),
            Self::U16(v) => Some(f32::from(v)),
            Self::I32(v) => Some(v as f32),
            Self::U32(v) => Some(v as f32),
            Self::I64(v) => Some(v as f32),
            Self::U64(v) => Some(v as f32),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match *self {
            Self::U8(v) => Some(i32::from(v)),
            Self::U16(v) => Some(i32::from(v)),
            Self::I32(v) => Some(v),
            Self::U32(v) => i32::try_from(v).ok(),
            Self::I64(v) => i32::try_from(v).ok(),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Self::Bool(b) => Some(b),
            Self::U8(v) => Some(v != 0),
            Self::U16(v) => Some(v != 0),
            Self::I32(v) => Some(v != 0),
            _ => None,
        }
    }

    pub fn as_object_id(&self) -> Option<u32> {
        match *self {
            Self::ObjectId(id) | Self::StringId(id) if id != 0 => Some(id),
            _ => None,
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Self::Void | Self::Null => Value::Null,
            Self::Bool(b) => json!(b),
            Self::U8(v) => json!(v),
            Self::U16(v) => json!(v),
            Self::I32(v) => json!(v),
            Self::U32(v) => json!(v),
            Self::I64(v) => json!(v),
            Self::U64(v) => json!(v),
            Self::F32(v) => json!(v),
            Self::F64(v) => json!(v),
            Self::StringId(id) => json!({ "sdb_string_id": id }),
            Self::ObjectId(id) => json!({ "sdb_object_id": id }),
            Self::ValueType { fields, .. } => {
                Value::Array(fields.iter().map(Self::to_json).collect())
            }
        }
    }
}

fn parse_vm_version_reply(payload: &[u8]) -> (String, SdbWireFormat) {
    let mut pos = 0;
    if let Some(name) = decode_sdb_string(payload, &mut pos)
        && pos + 8 == payload.len()
    {
        let major = u32::from_be_bytes(payload[pos..pos + 4].try_into().unwrap());
        let minor = u32::from_be_bytes(payload[pos + 4..pos + 8].try_into().unwrap());
        return (name, SdbWireFormat::NativeBinary { major, minor });
    }
    let text = String::from_utf8_lossy(payload).trim_matches('\0').to_string();
    (text, SdbWireFormat::JsonBridge)
}

// Unity PlayerConnection message channel tags (16-byte GUIDs).
pub const PC_GUID_LOG: [u8; 16] = *b"UNITY_LOG_CHAN01";
pub const PC_GUID_PROFILER: [u8; 16] = *b"UNITY_PROF_CHAN1";
pub const PC_GUID_FRAME_DBG: [u8; 16] = *b"UNITY_FDBG_CHAN1";
// Real Unity PlayerConnection log channel GUIDs (`LogMessage` & `CleanLogMessage`),
// matched in both RFC-4122 big-endian and .NET mixed-endian byte orders.
pub const UNITY_NATIVE_LOG_GUID_BE: [u8; 16] = [
    0x3d, 0xed, 0x2d, 0xda, 0xcd, 0xf2, 0x46, 0xd8, 0xa3, 0xf6, 0x01, 0x74, 0x17, 0x41, 0xe7, 0xa9,
];
pub const UNITY_NATIVE_LOG_GUID_MS: [u8; 16] = [
    0xda, 0x2d, 0xed, 0x3d, 0xf2, 0xcd, 0xd8, 0x46, 0xa3, 0xf6, 0x01, 0x74, 0x17, 0x41, 0xe7, 0xa9,
];
pub const UNITY_NATIVE_CLEAN_LOG_GUID_BE: [u8; 16] = [
    0x39, 0x4a, 0xda, 0x03, 0x8b, 0xa0, 0x4f, 0x26, 0xb0, 0x01, 0x1a, 0x6c, 0xde, 0xb0, 0x5a, 0x62,
];
pub const UNITY_NATIVE_CLEAN_LOG_GUID_MS: [u8; 16] = [
    0x03, 0xda, 0x4a, 0x39, 0xa0, 0x8b, 0x26, 0x4f, 0xb0, 0x01, 0x1a, 0x6c, 0xde, 0xb0, 0x5a, 0x62,
];
/// Unity Editor/Player multicast discovery group (`225.0.0.222:54997`).
pub const UNITY_PLAYER_MULTICAST_ADDR: Ipv4Addr = Ipv4Addr::new(225, 0, 0, 222);
pub const UNITY_PLAYER_MULTICAST_PORT: u16 = 54997;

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

/// Read one SDB reply packet from a TCP stream without over-reading subsequent pipelined frames.
pub async fn read_sdb_reply(stream: &mut TcpStream) -> Result<SdbReplyPacket, String> {
    let mut hdr = [0u8; SDB_HEADER_LEN];
    stream
        .read_exact(&mut hdr)
        .await
        .map_err(|e| format!("read SDB reply header: {e}"))?;
    let total = u32::from_be_bytes(hdr[0..4].try_into().unwrap()) as usize;
    if !(SDB_HEADER_LEN..=MAX_PACKET_BYTES).contains(&total) {
        return Err(format!("invalid SDB packet length: {total}"));
    }
    let id = u32::from_be_bytes(hdr[4..8].try_into().unwrap());
    let error_code = u16::from_be_bytes([hdr[9], hdr[10]]);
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

struct RawSdbFrame {
    id: u32,
    flags: u8,
    b9: u8,
    b10: u8,
    payload: Vec<u8>,
}

/// Cancel-safe buffered SDB packet reader that preserves partial frames across timeouts.
async fn read_sdb_frame_buffered(
    stream: &mut TcpStream,
    rx_buf: &mut Vec<u8>,
) -> Result<RawSdbFrame, String> {
    loop {
        if rx_buf.len() >= SDB_HEADER_LEN {
            let total = u32::from_be_bytes(rx_buf[0..4].try_into().unwrap()) as usize;
            if !(SDB_HEADER_LEN..=MAX_PACKET_BYTES).contains(&total) {
                rx_buf.clear();
                return Err(format!("invalid SDB packet length: {total}"));
            }
            if rx_buf.len() >= total {
                let id = u32::from_be_bytes(rx_buf[4..8].try_into().unwrap());
                let flags = rx_buf[8];
                let b9 = rx_buf[9];
                let b10 = rx_buf[10];
                let payload = rx_buf[SDB_HEADER_LEN..total].to_vec();
                rx_buf.drain(..total);
                return Ok(RawSdbFrame {
                    id,
                    flags,
                    b9,
                    b10,
                    payload,
                });
            }
        }
        let mut chunk = [0u8; 8192];
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("read SDB stream: {e}"))?;
        if n == 0 {
            return Err("Unity SDB stream closed (EOF)".into());
        }
        rx_buf.extend_from_slice(&chunk[..n]);
    }
}

/// Serialized Mono/IL2CPP Soft Debugger TCP client.
///
/// All commands—including `VM_SUSPEND` / `VM_RESUME` bookended invocations—are serialized
/// behind an internal async [`Mutex`] so the Unity VM is never left suspended or interleaved.
pub struct SdbClient {
    inner: Mutex<SdbInner>,
    endpoint: String,
    vm_version: String,
    wire_format: SdbWireFormat,
}

struct SdbInner {
    stream: TcpStream,
    rx_buf: Vec<u8>,
    next_id: u32,
    /// Main thread ID reported by Mono's initial `EVENT_KIND_VM_START` composite event.
    vm_start_thread_id: Option<u32>,
    /// Queued `(suspend_policy, event_kind, req_id, thread_id)` from `CMD_EVENT_COMPOSITE`
    /// frames received while waiting for a command reply.
    pending_events: Vec<(u8, u8, u32, u32)>,
}

impl SdbClient {
    pub async fn connect(addr: &str) -> Result<Self, String> {
        let host_port = addr
            .trim()
            .trim_start_matches("sdb://")
            .trim_start_matches("unity://")
            .split('?')
            .next()
            .unwrap_or("")
            .trim();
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
            inner: Mutex::new(SdbInner {
                stream,
                rx_buf: Vec::new(),
                next_id: 1,
                vm_start_thread_id: None,
                pending_events: Vec::new(),
            }),
            endpoint: format!("sdb://{host_port}"),
            vm_version: String::new(),
            wire_format: SdbWireFormat::JsonBridge,
        };
        let ver_reply = client.send_raw(CMD_SET_VM, CMD_VM_VERSION, &[]).await?;
        let (vm_version, wire_format) = parse_vm_version_reply(&ver_reply.payload);
        if let SdbWireFormat::NativeBinary { major, minor } = wire_format {
            let mut ver_payload = Vec::with_capacity(8);
            ver_payload.extend_from_slice(&major.min(2).to_be_bytes());
            ver_payload.extend_from_slice(&minor.min(61).to_be_bytes());
            let _ = client
                .send_raw(CMD_SET_VM, CMD_VM_SET_PROTOCOL_VERSION, &ver_payload)
                .await;
        }
        Ok(Self {
            vm_version,
            wire_format,
            ..client
        })
    }

    fn proto_version(&self) -> (u32, u32) {
        match self.wire_format {
            SdbWireFormat::NativeBinary { major, minor } => (major, minor),
            SdbWireFormat::JsonBridge => (2, 61),
        }
    }

    pub fn protocol_at_least(&self, major: u32, minor: u32) -> bool {
        match self.wire_format {
            SdbWireFormat::NativeBinary {
                major: maj,
                minor: min,
            } => maj > major || (maj == major && min >= minor),
            SdbWireFormat::JsonBridge => false,
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn vm_version(&self) -> &str {
        &self.vm_version
    }

    pub fn wire_format(&self) -> SdbWireFormat {
        self.wire_format
    }

    /// Invoke a resolved Mono method ID directly using standard binary SDB wire encoding.
    pub async fn invoke_method_binary(
        &self,
        thread_id: u32,
        method_id: u32,
        this_val: &SdbWireValue,
        args: &[SdbWireValue],
    ) -> Result<SdbWireValue, String> {
        let mut inner = self.inner.lock().await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_SUSPEND, &[]).await?;
        let mut payload = Vec::with_capacity(32);
        payload.extend_from_slice(&thread_id.to_be_bytes());
        payload.extend_from_slice(&0u32.to_be_bytes()); // invoke flags
        payload.extend_from_slice(&method_id.to_be_bytes());
        encode_sdb_value(&mut payload, this_val);
        payload.extend_from_slice(&(args.len() as u32).to_be_bytes());
        for arg in args {
            encode_sdb_value(&mut payload, arg);
        }
        let call_res =
            Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_INVOKE_METHOD, &payload).await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_RESUME, &[]).await;
        let reply = call_res?;
        if reply.payload.is_empty() {
            return Ok(SdbWireValue::Null);
        }
        let is_ok = reply.payload[0];
        let mut pos = 1;
        let (maj, min) = self.proto_version();
        let val = decode_sdb_value_for_version(&reply.payload, &mut pos, maj, min)
            .unwrap_or(SdbWireValue::Null);
        if is_ok == 0 {
            return Err(format!("managed exception during SDB invoke: {val:?}"));
        }
        Ok(val)
    }

    /// Read binary field values on a native Mono object ID via `CMD_OBJ_GET_VALUES`.
    pub async fn get_object_fields_binary(
        &self,
        object_id: u32,
        field_ids: &[u32],
    ) -> Result<Vec<SdbWireValue>, String> {
        let mut inner = self.inner.lock().await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_SUSPEND, &[]).await?;
        let mut payload = Vec::with_capacity(8 + field_ids.len() * 4);
        payload.extend_from_slice(&object_id.to_be_bytes());
        payload.extend_from_slice(&(field_ids.len() as u32).to_be_bytes());
        for fid in field_ids {
            payload.extend_from_slice(&fid.to_be_bytes());
        }
        let res = Self::send_raw_locked(&mut inner, CMD_SET_OBJECT_REF, CMD_OBJ_GET_VALUES, &payload).await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_RESUME, &[]).await;
        let reply = res?;
        let (maj, min) = self.proto_version();
        let mut pos = 0;
        let mut out = Vec::with_capacity(field_ids.len());
        while pos < reply.payload.len() {
            let Some(v) = decode_sdb_value_for_version(&reply.payload, &mut pos, maj, min) else {
                break;
            };
            out.push(v);
        }
        Ok(out)
    }

    /// Write binary field values on a native Mono object ID via `CMD_OBJ_SET_VALUES`.
    ///
    /// Wire layout (`Connection.cs` `Object_SetValues`): `[obj_id][count][field_id_0..N][val_0..N]`.
    pub async fn set_object_fields_binary(
        &self,
        object_id: u32,
        fields: &[(u32, SdbWireValue)],
    ) -> Result<(), String> {
        let mut inner = self.inner.lock().await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_SUSPEND, &[]).await?;
        let mut payload = Vec::with_capacity(8 + fields.len() * 12);
        payload.extend_from_slice(&object_id.to_be_bytes());
        payload.extend_from_slice(&(fields.len() as u32).to_be_bytes());
        for (fid, _) in fields {
            payload.extend_from_slice(&fid.to_be_bytes());
        }
        for (_, val) in fields {
            encode_sdb_value(&mut payload, val);
        }
        let res = Self::send_raw_locked(&mut inner, CMD_SET_OBJECT_REF, CMD_OBJ_SET_VALUES, &payload).await;
        let _ = Self::send_raw_locked(&mut inner, CMD_SET_VM, CMD_VM_RESUME, &[]).await;
        res.map(|_| ())
    }

    /// Lock the serialized SDB transport for a multi-step reflection/invocation session.
    pub async fn lock_session(&self) -> SdbSession<'_> {
        let inner = self.inner.lock().await;
        SdbSession {
            inner,
            wire_format: self.wire_format,
            suspended: false,
            safepoint_thread_id: None,
        }
    }

    async fn send_raw_locked(
        inner: &mut SdbInner,
        cmd_set: u8,
        cmd: u8,
        payload: &[u8],
    ) -> Result<SdbReplyPacket, String> {
        Self::send_raw_checked_locked(inner, cmd_set, cmd, payload)
            .await
            .map_err(|(_, msg)| msg)
    }

    async fn send_raw_checked_locked(
        inner: &mut SdbInner,
        cmd_set: u8,
        cmd: u8,
        payload: &[u8],
    ) -> Result<SdbReplyPacket, (u16, String)> {
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1).max(1);
        let pkt = encode_sdb_command(id, cmd_set, cmd, payload);
        inner
            .stream
            .write_all(&pkt)
            .await
            .map_err(|e| (0, format!("write SDB cmd ({cmd_set},{cmd}): {e}")))?;
        inner
            .stream
            .flush()
            .await
            .map_err(|e| (0, format!("flush SDB cmd: {e}")))?;

        let deadline = tokio::time::Instant::now() + IO_TIMEOUT;
        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err((0, format!("timeout reading SDB reply for ({cmd_set},{cmd})")));
            }
            let frame = tokio::time::timeout(
                rem,
                read_sdb_frame_buffered(&mut inner.stream, &mut inner.rx_buf),
            )
            .await
            .map_err(|_| (0, format!("timeout reading SDB reply for ({cmd_set},{cmd})")))?
            .map_err(|e| (0, e))?;
            // Queue asynchronous VM composite events (never drop SUSPEND_POLICY_ALL events).
            if (frame.flags & SDB_FLAG_REPLY) == 0 {
                if frame.b9 == CMD_SET_EVENT && frame.b10 == CMD_EVENT_COMPOSITE {
                    record_composite_events(
                        &frame.payload,
                        &mut inner.pending_events,
                        &mut inner.vm_start_thread_id,
                    );
                }
                continue;
            }
            if frame.id != id {
                continue;
            }
            let error_code = u16::from_be_bytes([frame.b9, frame.b10]);
            if error_code != 0 {
                return Err((
                    error_code,
                    format!("Unity SDB error_code={error_code} on ({cmd_set},{cmd})"),
                ));
            }
            return Ok(SdbReplyPacket {
                id: frame.id,
                error_code,
                payload: frame.payload,
            });
        }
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

    /// Execute a bookended `VM_SUSPEND` -> `INVOKE_METHOD` -> `VM_RESUME` call for `JsonBridge`
    /// peers. Native binary SDB peers must use [`SdbClient::lock_session`] + resolved `MethodID`s.
    pub async fn invoke_suspended(
        &self,
        target: &str,
        method: &str,
        args: &Value,
    ) -> Result<Value, String> {
        if matches!(self.wire_format, SdbWireFormat::NativeBinary { .. }) {
            return Err(format!(
                "invoke_suspended('{target}.{method}') is only valid for JsonBridge peers; use UnityNativeReflection on NativeBinary SDB"
            ));
        }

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

/// Serialized Mono/IL2CPP SDB reflection & safepoint invocation session.
///
/// Holds the underlying [`SdbClient`] mutex so multiple metadata queries and method
/// invocations execute cleanly inside a single VM pause, automatically promoting an
/// async `VM_SUSPEND` to a managed `EVENT_KIND_METHOD_ENTRY` safepoint whenever Unity's
/// main thread is currently inside native C++ code (`ERR_NOT_SUSPENDED`).
pub struct SdbSession<'a> {
    inner: tokio::sync::MutexGuard<'a, SdbInner>,
    wire_format: SdbWireFormat,
    suspended: bool,
    safepoint_thread_id: Option<u32>,
}

impl SdbSession<'_> {
    fn proto_version(&self) -> (u32, u32) {
        match self.wire_format {
            SdbWireFormat::NativeBinary { major, minor } => (major, minor),
            SdbWireFormat::JsonBridge => (2, 61),
        }
    }

    fn protocol_at_least(&self, major: u32, minor: u32) -> bool {
        match self.wire_format {
            SdbWireFormat::NativeBinary {
                major: maj,
                minor: min,
            } => maj > major || (maj == major && min >= minor),
            SdbWireFormat::JsonBridge => false,
        }
    }

    pub async fn send_raw(&mut self, cmd_set: u8, cmd: u8, payload: &[u8]) -> Result<SdbReplyPacket, String> {
        SdbClient::send_raw_locked(&mut self.inner, cmd_set, cmd, payload).await
    }

    pub async fn suspend(&mut self) -> Result<(), String> {
        if !self.suspended {
            let _ = SdbClient::send_raw_locked(&mut self.inner, CMD_SET_VM, CMD_VM_SUSPEND, &[]).await?;
            self.suspended = true;
        }
        Ok(())
    }

    pub async fn resume(&mut self) {
        if self.suspended {
            let _ = SdbClient::send_raw_locked(&mut self.inner, CMD_SET_VM, CMD_VM_RESUME, &[]).await;
            self.suspended = false;
        }
    }

    /// Arm a one-shot `EVENT_KIND_METHOD_ENTRY` request (`SUSPEND_POLICY_ALL`, `COUNT = 1`),
    /// wait for the next managed frame safepoint (`CMD_EVENT_COMPOSITE`), and clear the request.
    ///
    /// Guarantees `tls->really_suspended == TRUE` in Mono's `debugger-agent.c` so subsequent
    /// `CMD_VM_INVOKE_METHOD` calls succeed even when Unity spends most of the frame in native C++.
    pub async fn pause_at_managed_safepoint(
        &mut self,
        preferred_thread_id: Option<u32>,
    ) -> Result<u32, String> {
        if self.suspended {
            self.resume().await;
        }
        let mut req_payload = Vec::with_capacity(16);
        req_payload.push(EVENT_KIND_METHOD_ENTRY);
        req_payload.push(SUSPEND_POLICY_ALL);
        if let Some(tid) = preferred_thread_id {
            req_payload.push(2); // 2 modifiers: COUNT + THREAD_ONLY
            req_payload.push(MOD_KIND_COUNT);
            req_payload.extend_from_slice(&1u32.to_be_bytes());
            req_payload.push(MOD_KIND_THREAD_ONLY);
            req_payload.extend_from_slice(&tid.to_be_bytes());
        } else {
            req_payload.push(1); // 1 modifier: COUNT
            req_payload.push(MOD_KIND_COUNT);
            req_payload.extend_from_slice(&1u32.to_be_bytes());
        }
        let set_reply = SdbClient::send_raw_locked(
            &mut self.inner,
            CMD_SET_EVENT_REQUEST,
            CMD_EVENT_REQUEST_SET,
            &req_payload,
        )
        .await?;
        if set_reply.payload.len() < 4 {
            return Err("malformed CMD_EVENT_REQUEST_SET reply".into());
        }
        let req_id = u32::from_be_bytes(set_reply.payload[0..4].try_into().unwrap());

        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let hit_thread: Result<u32, String> = loop {
            // Check queued events captured while awaiting the SET reply first (prevents deadlock!).
            if let Some(idx) = self
                .inner
                .pending_events
                .iter()
                .position(|&(_, kind, rid, _)| kind == EVENT_KIND_METHOD_ENTRY && rid == req_id)
            {
                let (spolicy, _, _, tid) = self.inner.pending_events.remove(idx);
                if spolicy != 0 {
                    self.suspended = true;
                }
                break Ok(tid);
            }
            // Resume any unrelated suspending events so the VM can reach our METHOD_ENTRY.
            if let Some(idx) = self
                .inner
                .pending_events
                .iter()
                .position(|&(spolicy, _, _, _)| spolicy != 0)
            {
                self.inner.pending_events.remove(idx);
                let _ = SdbClient::send_raw_locked(&mut self.inner, CMD_SET_VM, CMD_VM_RESUME, &[])
                    .await;
                continue;
            }

            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                break Err("timed out waiting for Unity managed safepoint (METHOD_ENTRY)".into());
            }
            let inner = &mut *self.inner;
            let frame = match tokio::time::timeout(
                rem,
                read_sdb_frame_buffered(&mut inner.stream, &mut inner.rx_buf),
            )
            .await
            {
                Ok(Ok(f)) => f,
                Ok(Err(e)) => break Err(e),
                Err(_) => break Err("timed out waiting for Unity managed safepoint".into()),
            };
            if (frame.flags & SDB_FLAG_REPLY) == 0
                && frame.b9 == CMD_SET_EVENT
                && frame.b10 == CMD_EVENT_COMPOSITE
            {
                let inner = &mut *self.inner;
                record_composite_events(
                    &frame.payload,
                    &mut inner.pending_events,
                    &mut inner.vm_start_thread_id,
                );
            }
        };

        // Always clear the one-shot event request so we never leave breakpoints/hooks behind.
        let mut clear_payload = Vec::with_capacity(5);
        clear_payload.push(EVENT_KIND_METHOD_ENTRY);
        clear_payload.extend_from_slice(&req_id.to_be_bytes());
        let _ = SdbClient::send_raw_locked(
            &mut self.inner,
            CMD_SET_EVENT_REQUEST,
            CMD_EVENT_REQUEST_CLEAR,
            &clear_payload,
        )
        .await;

        let tid = hit_thread?;
        self.safepoint_thread_id = Some(tid);
        Ok(tid)
    }

    /// Resolve Unity's main managed thread ID.
    ///
    /// Prefers the `EVENT_KIND_VM_START` thread ID reported by Mono on connect (`mono_thread_get_main`),
    /// then any non-thread-pool thread named `"main"`, then the lowest-ID non-thread-pool thread.
    pub async fn resolve_main_thread(&mut self) -> Result<u32, String> {
        if let Some(tid) = self.safepoint_thread_id {
            return Ok(tid);
        }
        if let Some(tid) = self.inner.vm_start_thread_id {
            self.safepoint_thread_id = Some(tid);
            return Ok(tid);
        }
        let reply = self.send_raw(CMD_SET_VM, CMD_VM_ALL_THREADS, &[]).await?;
        let mut pos = 0;
        let count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize;
        let mut threads = Vec::with_capacity(count.min(256));
        for _ in 0..count.min(256) {
            if let Some(tid) = read_be_u32(&reply.payload, &mut pos) {
                threads.push(tid);
            }
        }
        if threads.is_empty() {
            return Err("Unity VM reported zero managed threads".into());
        }
        // `CMD_VM_ALL_THREADS` returns threads in hash-table order; sort ascending so the
        // main thread (lowest sequential Mono object ID, typically 1) is inspected first.
        threads.sort_unstable();
        let mut fallback: Option<u32> = None;
        for &tid in &threads {
            let is_pool = self
                .send_raw(CMD_SET_THREAD, CMD_THREAD_GET_INFO, &tid.to_be_bytes())
                .await
                .ok()
                .and_then(|r| r.payload.first().copied())
                .is_some_and(|b| b != 0);
            if !is_pool {
                let name = self
                    .send_raw(CMD_SET_THREAD, CMD_THREAD_GET_NAME, &tid.to_be_bytes())
                    .await
                    .ok()
                    .map(|nr| {
                        let mut np = 0;
                        decode_sdb_string(&nr.payload, &mut np).unwrap_or_default()
                    })
                    .unwrap_or_default();
                let low = name.to_ascii_lowercase();
                if low.contains("main") {
                    self.safepoint_thread_id = Some(tid);
                    return Ok(tid);
                }
                let is_runtime_helper = low.contains("finalizer")
                    || low.contains("debugger")
                    || low.contains("timer");
                if fallback.is_none() && !is_runtime_helper {
                    fallback = Some(tid);
                }
            }
        }
        let chosen = fallback.unwrap_or(threads[0]);
        self.safepoint_thread_id = Some(chosen);
        Ok(chosen)
    }

    pub async fn domain_get_root(&mut self) -> Result<u32, String> {
        let reply = self
            .send_raw(CMD_SET_APPDOMAIN, CMD_APPDOMAIN_GET_ROOT_DOMAIN, &[])
            .await?;
        let mut pos = 0;
        read_be_u32(&reply.payload, &mut pos)
            .ok_or_else(|| "malformed APPDOMAIN_GET_ROOT_DOMAIN reply".into())
    }

    pub async fn domain_get_assemblies(&mut self, domain_id: u32) -> Result<Vec<u32>, String> {
        let reply = self
            .send_raw(
                CMD_SET_APPDOMAIN,
                CMD_APPDOMAIN_GET_ASSEMBLIES,
                &domain_id.to_be_bytes(),
            )
            .await?;
        let mut pos = 0;
        let count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize;
        let mut out = Vec::with_capacity(count.min(4096));
        for _ in 0..count.min(4096) {
            if let Some(id) = read_be_u32(&reply.payload, &mut pos) {
                out.push(id);
            }
        }
        Ok(out)
    }

    pub async fn domain_create_string(&mut self, domain_id: u32, text: &str) -> Result<u32, String> {
        let mut payload = Vec::with_capacity(8 + text.len());
        payload.extend_from_slice(&domain_id.to_be_bytes());
        encode_sdb_string(&mut payload, text);
        let reply = self
            .send_raw(CMD_SET_APPDOMAIN, CMD_APPDOMAIN_CREATE_STRING, &payload)
            .await?;
        let mut pos = 0;
        read_be_u32(&reply.payload, &mut pos)
            .ok_or_else(|| "malformed APPDOMAIN_CREATE_STRING reply".into())
    }

    /// Resolve a managed type ID by full name using `CMD_VM_GET_TYPES`, falling back to
    /// scanning `APPDOMAIN_GET_ASSEMBLIES` + `ASSEMBLY_GET_TYPE`.
    pub async fn find_type(&mut self, full_name: &str) -> Result<Option<u32>, String> {
        let mut payload = Vec::with_capacity(5 + full_name.len());
        encode_sdb_string(&mut payload, full_name);
        payload.push(0); // ignoreCase = false
        if let Ok(reply) = self.send_raw(CMD_SET_VM, CMD_VM_GET_TYPES, &payload).await {
            let mut pos = 0;
            let count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
            if count > 0
                && let Some(tid) = read_be_u32(&reply.payload, &mut pos)
                && tid != 0
            {
                return Ok(Some(tid));
            }
        }
        let root = self.domain_get_root().await?;
        let assemblies = self.domain_get_assemblies(root).await?;
        for asm in assemblies {
            let mut ap = Vec::with_capacity(9 + full_name.len());
            ap.extend_from_slice(&asm.to_be_bytes());
            encode_sdb_string(&mut ap, full_name);
            ap.push(0);
            if let Ok(r) = self.send_raw(CMD_SET_ASSEMBLY, CMD_ASSEMBLY_GET_TYPE, &ap).await {
                let mut pos = 0;
                if let Some(tid) = read_be_u32(&r.payload, &mut pos)
                    && tid != 0
                {
                    return Ok(Some(tid));
                }
            }
        }
        Ok(None)
    }

    pub async fn type_get_info(&mut self, type_id: u32) -> Result<SdbTypeInfo, String> {
        let reply = self
            .send_raw(CMD_SET_TYPE, CMD_TYPE_GET_INFO, &type_id.to_be_bytes())
            .await?;
        let mut pos = 0;
        let namespace = decode_sdb_string(&reply.payload, &mut pos).unwrap_or_default();
        let name = decode_sdb_string(&reply.payload, &mut pos).unwrap_or_default();
        let full_name = decode_sdb_string(&reply.payload, &mut pos).unwrap_or_default();
        let _assembly = read_be_u32(&reply.payload, &mut pos);
        let _module = read_be_u32(&reply.payload, &mut pos);
        let base_type = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
        Ok(SdbTypeInfo {
            namespace,
            name,
            full_name,
            base_type,
        })
    }

    pub async fn type_get_object(&mut self, type_id: u32) -> Result<u32, String> {
        let reply = self
            .send_raw(CMD_SET_TYPE, CMD_TYPE_GET_OBJECT, &type_id.to_be_bytes())
            .await?;
        let mut pos = 0;
        read_be_u32(&reply.payload, &mut pos)
            .ok_or_else(|| "malformed TYPE_GET_OBJECT reply".into())
    }

    pub async fn type_get_methods(&mut self, type_id: u32) -> Result<Vec<u32>, String> {
        let reply = self
            .send_raw(CMD_SET_TYPE, CMD_TYPE_GET_METHODS, &type_id.to_be_bytes())
            .await?;
        let mut pos = 0;
        let count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize;
        let mut out = Vec::with_capacity(count.min(4096));
        for _ in 0..count.min(4096) {
            if let Some(mid) = read_be_u32(&reply.payload, &mut pos) {
                out.push(mid);
            }
        }
        Ok(out)
    }

    pub async fn type_get_fields(&mut self, type_id: u32) -> Result<Vec<SdbFieldInfo>, String> {
        let reply = self
            .send_raw(CMD_SET_TYPE, CMD_TYPE_GET_FIELDS, &type_id.to_be_bytes())
            .await?;
        let mut pos = 0;
        let count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize;
        let mut out = Vec::with_capacity(count.min(4096));
        for _ in 0..count.min(4096) {
            let Some(id) = read_be_u32(&reply.payload, &mut pos) else {
                break;
            };
            let Some(name) = decode_sdb_string(&reply.payload, &mut pos) else {
                break;
            };
            let Some(ftype) = read_be_u32(&reply.payload, &mut pos) else {
                break;
            };
            let attrs = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
            out.push(SdbFieldInfo {
                id,
                name,
                type_id: ftype,
                attrs,
            });
        }
        Ok(out)
    }

    /// Walk `base_type` chain (up to 8 levels, stopping at Unity/System base object types)
    /// to collect inherited + declared fields.
    pub async fn type_get_all_fields(&mut self, type_id: u32) -> Result<Vec<SdbFieldInfo>, String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cur = type_id;
        for _ in 0..8 {
            if cur == 0 {
                break;
            }
            if let Ok(info) = self.type_get_info(cur).await {
                if matches!(
                    info.full_name.as_str(),
                    "System.Object"
                        | "UnityEngine.Object"
                        | "UnityEngine.Component"
                        | "UnityEngine.Behaviour"
                        | "UnityEngine.MonoBehaviour"
                ) {
                    break;
                }
                if let Ok(fields) = self.type_get_fields(cur).await {
                    for f in fields {
                        if seen.insert(f.name.clone()) {
                            out.push(f);
                        }
                    }
                }
                cur = info.base_type;
            } else {
                break;
            }
        }
        Ok(out)
    }

    pub async fn type_get_properties(
        &mut self,
        type_id: u32,
    ) -> Result<Vec<SdbPropertyInfo>, String> {
        let reply = self
            .send_raw(CMD_SET_TYPE, CMD_TYPE_GET_PROPERTIES, &type_id.to_be_bytes())
            .await?;
        let mut pos = 0;
        let count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize;
        let mut out = Vec::with_capacity(count.min(4096));
        for _ in 0..count.min(4096) {
            let Some(id) = read_be_u32(&reply.payload, &mut pos) else {
                break;
            };
            let Some(name) = decode_sdb_string(&reply.payload, &mut pos) else {
                break;
            };
            let get_method = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
            let set_method = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
            let attrs = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
            out.push(SdbPropertyInfo {
                id,
                name,
                get_method,
                set_method,
                attrs,
            });
        }
        Ok(out)
    }

    pub async fn type_get_all_properties(
        &mut self,
        type_id: u32,
    ) -> Result<Vec<SdbPropertyInfo>, String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut cur = type_id;
        for _ in 0..6 {
            if cur == 0 {
                break;
            }
            if let Ok(info) = self.type_get_info(cur).await {
                if matches!(
                    info.full_name.as_str(),
                    "System.Object"
                        | "UnityEngine.Object"
                        | "UnityEngine.Component"
                        | "UnityEngine.Behaviour"
                        | "UnityEngine.MonoBehaviour"
                ) {
                    break;
                }
                if let Ok(props) = self.type_get_properties(cur).await {
                    for p in props {
                        if seen.insert(p.name.clone()) {
                            out.push(p);
                        }
                    }
                }
                cur = info.base_type;
            } else {
                break;
            }
        }
        Ok(out)
    }

    pub async fn find_ctor(
        &mut self,
        type_id: u32,
        expected_params: usize,
    ) -> Result<Option<u32>, String> {
        let methods = self.type_get_methods(type_id).await?;
        for mid in methods {
            if let Ok(mname) = self.method_get_name(mid).await
                && mname == ".ctor"
                && let Ok((pcount, gcount)) = self.method_get_param_count(mid).await
                && pcount == expected_params
                && gcount == 0
            {
                return Ok(Some(mid));
            }
        }
        Ok(None)
    }

    pub async fn method_get_name(&mut self, method_id: u32) -> Result<String, String> {
        let reply = self
            .send_raw(CMD_SET_METHOD, CMD_METHOD_GET_NAME, &method_id.to_be_bytes())
            .await?;
        let mut pos = 0;
        decode_sdb_string(&reply.payload, &mut pos)
            .ok_or_else(|| "malformed METHOD_GET_NAME reply".into())
    }

    pub async fn method_get_param_count(&mut self, method_id: u32) -> Result<(usize, usize), String> {
        let (param_types, gcount) = self.method_get_param_types(method_id).await?;
        Ok((param_types.len(), gcount))
    }

    pub async fn method_get_param_types(&mut self, method_id: u32) -> Result<(Vec<u32>, usize), String> {
        let reply = self
            .send_raw(
                CMD_SET_METHOD,
                CMD_METHOD_GET_PARAM_INFO,
                &method_id.to_be_bytes(),
            )
            .await?;
        let mut pos = 0;
        let _call_conv = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
        let param_count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize;
        let generic_count = read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize;
        let _ret_type = read_be_u32(&reply.payload, &mut pos);
        let mut param_types = Vec::with_capacity(param_count.min(64));
        for _ in 0..param_count.min(64) {
            param_types.push(read_be_u32(&reply.payload, &mut pos).unwrap_or(0));
        }
        Ok((param_types, generic_count))
    }

    /// Inflate a generic method definition (`CMD_METHOD_MAKE_GENERIC_METHOD = 10`) with concrete `TypeID`s.
    pub async fn method_make_generic(
        &mut self,
        generic_method_id: u32,
        type_arg_ids: &[u32],
    ) -> Result<u32, String> {
        let mut payload = Vec::with_capacity(8 + type_arg_ids.len() * 4);
        payload.extend_from_slice(&generic_method_id.to_be_bytes());
        payload.extend_from_slice(&(type_arg_ids.len() as u32).to_be_bytes());
        for tid in type_arg_ids {
            payload.extend_from_slice(&tid.to_be_bytes());
        }
        let reply = self
            .send_raw(CMD_SET_METHOD, CMD_METHOD_MAKE_GENERIC_METHOD, &payload)
            .await?;
        let mut pos = 0;
        read_be_u32(&reply.payload, &mut pos)
            .ok_or_else(|| "malformed METHOD_MAKE_GENERIC_METHOD reply".into())
    }

    /// Find a generic method definition on `type_id` matching `name`, `expected_params`, and `expected_generics`.
    pub async fn find_generic_method(
        &mut self,
        type_id: u32,
        name: &str,
        expected_params: usize,
        expected_generics: usize,
    ) -> Result<Option<u32>, String> {
        let methods = self.type_get_methods(type_id).await?;
        for mid in methods {
            if let Ok(mname) = self.method_get_name(mid).await
                && mname == name
                && let Ok((pcount, gcount)) = self.method_get_param_count(mid).await
                && pcount == expected_params
                && gcount == expected_generics
            {
                return Ok(Some(mid));
            }
        }
        Ok(None)
    }

    /// Find a non-generic method on `type_id` (walking `base_type` chain) matching `name` and `param_count`.
    pub async fn find_method(
        &mut self,
        type_id: u32,
        name: &str,
        expected_params: usize,
    ) -> Result<Option<u32>, String> {
        let mut cur = type_id;
        for _ in 0..8 {
            if cur == 0 {
                break;
            }
            let methods = self.type_get_methods(cur).await?;
            for mid in methods {
                if let Ok(mname) = self.method_get_name(mid).await
                    && mname == name
                    && let Ok((pcount, gcount)) = self.method_get_param_count(mid).await
                    && pcount == expected_params
                    && gcount == 0
                {
                    return Ok(Some(mid));
                }
            }
            cur = self
                .type_get_info(cur)
                .await
                .map(|i| i.base_type)
                .unwrap_or(0);
        }
        Ok(None)
    }

    pub async fn object_get_type(&mut self, obj_id: u32) -> Result<u32, String> {
        let reply = self
            .send_raw(CMD_SET_OBJECT_REF, CMD_OBJ_GET_TYPE, &obj_id.to_be_bytes())
            .await?;
        let mut pos = 0;
        read_be_u32(&reply.payload, &mut pos)
            .ok_or_else(|| "malformed OBJECT_REF_GET_TYPE reply".into())
    }

    pub async fn object_get_values(
        &mut self,
        obj_id: u32,
        field_ids: &[u32],
    ) -> Result<Vec<SdbWireValue>, String> {
        if field_ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut payload = Vec::with_capacity(8 + field_ids.len() * 4);
        payload.extend_from_slice(&obj_id.to_be_bytes());
        payload.extend_from_slice(&(field_ids.len() as u32).to_be_bytes());
        for fid in field_ids {
            payload.extend_from_slice(&fid.to_be_bytes());
        }
        let reply = self
            .send_raw(CMD_SET_OBJECT_REF, CMD_OBJ_GET_VALUES, &payload)
            .await?;
        let (maj, min) = self.proto_version();
        let mut pos = 0;
        let mut out = Vec::with_capacity(field_ids.len());
        for _ in 0..field_ids.len() {
            let Some(v) = decode_sdb_value_for_version(&reply.payload, &mut pos, maj, min) else {
                break;
            };
            out.push(v);
        }
        Ok(out)
    }

    pub async fn object_set_values(
        &mut self,
        obj_id: u32,
        fields: &[(u32, SdbWireValue)],
    ) -> Result<(), String> {
        if fields.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::with_capacity(8 + fields.len() * 12);
        payload.extend_from_slice(&obj_id.to_be_bytes());
        payload.extend_from_slice(&(fields.len() as u32).to_be_bytes());
        for (fid, _) in fields {
            payload.extend_from_slice(&fid.to_be_bytes());
        }
        for (_, val) in fields {
            encode_sdb_value(&mut payload, val);
        }
        let _ = self
            .send_raw(CMD_SET_OBJECT_REF, CMD_OBJ_SET_VALUES, &payload)
            .await?;
        Ok(())
    }

    pub async fn string_get_value(&mut self, string_id: u32) -> Result<String, String> {
        if string_id == 0 {
            return Ok(String::new());
        }
        let reply = self
            .send_raw(
                CMD_SET_STRING_REF,
                CMD_STRING_REF_GET_VALUE,
                &string_id.to_be_bytes(),
            )
            .await?;
        let mut pos = 0;
        if self.protocol_at_least(2, 41) {
            let is_utf16 = reply.payload.first().copied().unwrap_or(0) == 1;
            pos = 1;
            if is_utf16 {
                return decode_sdb_utf16_string(&reply.payload, &mut pos)
                    .ok_or_else(|| "malformed UTF-16 STRING_REF_GET_VALUE reply".into());
            }
        }
        decode_sdb_string(&reply.payload, &mut pos)
            .ok_or_else(|| "malformed UTF-8 STRING_REF_GET_VALUE reply".into())
    }

    pub async fn array_get_length(&mut self, array_id: u32) -> Result<usize, String> {
        if array_id == 0 {
            return Ok(0);
        }
        let reply = self
            .send_raw(
                CMD_SET_ARRAY_REF,
                CMD_ARRAY_REF_GET_LENGTH,
                &array_id.to_be_bytes(),
            )
            .await?;
        let mut pos = 0;
        let rank = read_be_u32(&reply.payload, &mut pos).unwrap_or(0);
        if rank == 0 {
            return Ok(0);
        }
        Ok(read_be_u32(&reply.payload, &mut pos).unwrap_or(0) as usize)
    }

    pub async fn array_get_values(
        &mut self,
        array_id: u32,
        index: usize,
        len: usize,
    ) -> Result<Vec<SdbWireValue>, String> {
        if array_id == 0 || len == 0 {
            return Ok(Vec::new());
        }
        let mut payload = Vec::with_capacity(12);
        payload.extend_from_slice(&array_id.to_be_bytes());
        payload.extend_from_slice(&(index as u32).to_be_bytes());
        payload.extend_from_slice(&(len as u32).to_be_bytes());
        let reply = self
            .send_raw(CMD_SET_ARRAY_REF, CMD_ARRAY_REF_GET_VALUES, &payload)
            .await?;
        let (maj, min) = self.proto_version();
        let mut pos = 0;
        let mut out = Vec::with_capacity(len);
        for _ in 0..len {
            let Some(v) = decode_sdb_value_for_version(&reply.payload, &mut pos, maj, min) else {
                break;
            };
            out.push(v);
        }
        Ok(out)
    }

    pub async fn array_set_values(
        &mut self,
        array_id: u32,
        index: usize,
        values: &[SdbWireValue],
    ) -> Result<(), String> {
        if array_id == 0 || values.is_empty() {
            return Ok(());
        }
        let mut payload = Vec::with_capacity(12 + values.len() * 8);
        payload.extend_from_slice(&array_id.to_be_bytes());
        payload.extend_from_slice(&(index as u32).to_be_bytes());
        payload.extend_from_slice(&(values.len() as u32).to_be_bytes());
        for v in values {
            encode_sdb_value(&mut payload, v);
        }
        let _ = self
            .send_raw(CMD_SET_ARRAY_REF, CMD_ARRAY_REF_SET_VALUES, &payload)
            .await?;
        Ok(())
    }

    /// Invoke a resolved Mono `MethodID` on Unity's main thread.
    ///
    /// Automatically acquires a managed `EVENT_KIND_METHOD_ENTRY` safepoint if async
    /// `VM_SUSPEND` landed in native C++ code (`SDB_ERR_NOT_SUSPENDED`).
    pub async fn invoke_method(
        &mut self,
        method_id: u32,
        this_val: &SdbWireValue,
        args: &[SdbWireValue],
    ) -> Result<SdbWireValue, String> {
        let mut tid = self.resolve_main_thread().await?;
        self.suspend().await?;

        for attempt in 0..2 {
            let flags = INVOKE_FLAG_DISABLE_BREAKPOINTS | INVOKE_FLAG_SINGLE_THREADED;
            let mut payload = Vec::with_capacity(32);
            payload.extend_from_slice(&tid.to_be_bytes());
            payload.extend_from_slice(&flags.to_be_bytes());
            payload.extend_from_slice(&method_id.to_be_bytes());
            encode_sdb_value(&mut payload, this_val);
            payload.extend_from_slice(&(args.len() as u32).to_be_bytes());
            for arg in args {
                encode_sdb_value(&mut payload, arg);
            }

            match SdbClient::send_raw_checked_locked(
                &mut self.inner,
                CMD_SET_VM,
                CMD_VM_INVOKE_METHOD,
                &payload,
            )
            .await
            {
                Ok(reply) => {
                    if reply.payload.is_empty() {
                        return Ok(SdbWireValue::Null);
                    }
                    let ok_flag = reply.payload[0];
                    let mut pos = 1;
                    let (maj, min) = self.proto_version();
                    let val = decode_sdb_value_for_version(&reply.payload, &mut pos, maj, min)
                        .unwrap_or(SdbWireValue::Null);
                    if ok_flag == 0 {
                        return Err(format!("managed exception during SDB invoke: {val:?}"));
                    }
                    return Ok(val);
                }
                Err((SDB_ERR_NOT_SUSPENDED, _)) if attempt == 0 => {
                    // Main thread was in native C++ code (or guessed fallback thread is idle,
                    // e.g. Mono Finalizer). Pause on the next active managed frame entry without
                    // locking to an unconfirmed thread ID, and cache the hitting thread.
                    let filter_tid = self.inner.vm_start_thread_id;
                    tid = match self.pause_at_managed_safepoint(filter_tid).await {
                        Ok(hit) => hit,
                        Err(_) if filter_tid.is_some() => {
                            self.pause_at_managed_safepoint(None).await?
                        }
                        Err(e) => return Err(e),
                    };
                    self.safepoint_thread_id = Some(tid);
                }
                Err((_, msg)) => return Err(msg),
            }
        }
        Err("Unity SDB invoke failed after safepoint retry".into())
    }
}

fn read_be_u32(buf: &[u8], pos: &mut usize) -> Option<u32> {
    let slice = buf.get(*pos..*pos + 4)?;
    *pos += 4;
    Some(u32::from_be_bytes(slice.try_into().ok()?))
}

/// Extract `(suspend_policy, event_kind, req_id, thread_id)` entries from a `CMD_EVENT_COMPOSITE` payload.
fn record_composite_events(
    payload: &[u8],
    out: &mut Vec<(u8, u8, u32, u32)>,
    vm_start_thread_id: &mut Option<u32>,
) {
    if payload.len() < 5 {
        return;
    }
    let suspend_policy = payload[0];
    let nevents = u32::from_be_bytes(payload[1..5].try_into().unwrap()) as usize;
    let mut pos = 5usize;
    for _ in 0..nevents.min(64) {
        let Some(&kind) = payload.get(pos) else {
            break;
        };
        pos += 1;
        let Some(req_id) = read_be_u32(payload, &mut pos) else {
            break;
        };
        let Some(thread_id) = read_be_u32(payload, &mut pos) else {
            break;
        };
        if kind == 0 && thread_id != 0 {
            *vm_start_thread_id = Some(thread_id);
        }
        out.push((suspend_policy, kind, req_id, thread_id));
        // Advance past per-event trailing fields (`debugger-agent.c:3927-4010`) so subsequent events parse.
        match kind {
            0 => {
                // VM_START: [u32 root_domain_id]
                pos = pos.saturating_add(4);
            }
            1 => {
                // VM_DEATH (proto >= 2.27): [u32 exit_code]
                pos = pos.saturating_add(4);
            }
            2 | 3 | 14 | 15 => {} // THREAD_START / THREAD_DEATH / KEEPALIVE / USER_BREAK
            4 | 5 | 8 | 9 | 12 | 13 => {
                // APPDOMAIN / ASSEMBLY / TYPE_LOAD / EXCEPTION: [u32 id]
                pos = pos.saturating_add(4);
            }
            6 | 7 => {
                // METHOD_ENTRY / METHOD_EXIT: [u32 method_id]
                pos = pos.saturating_add(4);
            }
            10 | 11 => {
                // BREAKPOINT / STEP: [u32 method_id][u64 il_offset]
                pos = pos.saturating_add(12);
            }
            16 => {
                // USER_LOG: [u32 level][sdb_string category][sdb_string message]
                pos = pos.saturating_add(4);
                let _ = decode_sdb_string(payload, &mut pos);
                let _ = decode_sdb_string(payload, &mut pos);
            }
            17 => {
                // CRASH: [u64 hash][sdb_string dump]
                pos = pos.saturating_add(8);
                let _ = decode_sdb_string(payload, &mut pos);
            }
            _ => break,
        }
    }
}

/// Framed Unity `PlayerConnection` TCP client (Console logs, Profiler metrics, `FrameDebugger`).
pub struct PlayerConnectionClient {
    stream: TcpStream,
    rx_buf: Vec<u8>,
}

/// Encode a `PlayerConnection` packet `[16-byte GUID][u32 LE len][payload]`.
pub fn encode_player_conn_packet(guid: &[u8; 16], payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(20 + payload.len());
    out.extend_from_slice(guid);
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Read one `PlayerConnection` packet from a TCP stream without over-reading subsequent frames.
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

/// Cancel-safe buffered reader for Unity `PlayerConnection` packets.
async fn read_player_conn_packet_buffered(
    stream: &mut TcpStream,
    rx_buf: &mut Vec<u8>,
) -> Result<([u8; 16], Vec<u8>), String> {
    loop {
        if rx_buf.len() >= 20 {
            let len = u32::from_le_bytes(rx_buf[16..20].try_into().unwrap()) as usize;
            if len > MAX_PACKET_BYTES {
                rx_buf.clear();
                return Err(format!("invalid PlayerConnection payload length: {len}"));
            }
            if rx_buf.len() >= 20 + len {
                let mut guid = [0u8; 16];
                guid.copy_from_slice(&rx_buf[0..16]);
                let payload = rx_buf[20..20 + len].to_vec();
                rx_buf.drain(..20 + len);
                return Ok((guid, payload));
            }
        }
        let mut chunk = [0u8; 8192];
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("read PlayerConnection stream: {e}"))?;
        if n == 0 {
            return Err("Unity PlayerConnection stream closed (EOF)".into());
        }
        rx_buf.extend_from_slice(&chunk[..n]);
    }
}

impl PlayerConnectionClient {
    pub async fn connect(addr: &str) -> Result<Self, String> {
        let host_port = addr.trim().trim_start_matches("player://");
        let stream = tokio::time::timeout(IO_TIMEOUT, TcpStream::connect(host_port))
            .await
            .map_err(|_| format!("timeout connecting to Unity PlayerConnection at {host_port}"))?
            .map_err(|e| format!("connect Unity PlayerConnection {host_port}: {e}"))?;
        Ok(Self {
            stream,
            rx_buf: Vec::new(),
        })
    }

    /// Drain queued Console & Profiler packets without blocking long on idle streams.
    pub async fn poll_telemetry(&mut self, logs: &mut LogRingBuffer, perf: &mut PerfMetrics) {
        for _ in 0..32 {
            let Ok(Ok((guid, payload))) = tokio::time::timeout(
                Duration::from_millis(15),
                read_player_conn_packet_buffered(&mut self.stream, &mut self.rx_buf),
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
            let (guid, payload) = tokio::time::timeout(
                rem,
                read_player_conn_packet_buffered(&mut self.stream, &mut self.rx_buf),
            )
            .await
            .map_err(|_| "timed out reading Unity FrameDebugger packet".to_string())??;
            if guid == PC_GUID_FRAME_DBG {
                return decode_frame_debugger_reply(&payload);
            }
            ingest_player_packet(&guid, &payload, logs, perf);
        }
    }
}

/// Listen briefly on Unity's standard UDP multicast discovery group (`225.0.0.222:54997`)
/// with `SO_REUSEADDR` (+ `SO_REUSEPORT` on Unix) so it coexists with Unity Editor.
pub async fn discover_unity_players_udp(timeout: Duration) -> Vec<TargetInfo> {
    let mut found = Vec::new();
    let Ok(s2) = socket2::Socket::new(
        socket2::Domain::IPV4,
        socket2::Type::DGRAM,
        Some(socket2::Protocol::UDP),
    ) else {
        return found;
    };
    let _ = s2.set_reuse_address(true);
    #[cfg(all(unix, not(target_os = "solaris")))]
    let _ = s2.set_reuse_port(true);
    if s2.set_nonblocking(true).is_err() {
        return found;
    }
    let bind_sa = std::net::SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, UNITY_PLAYER_MULTICAST_PORT);
    if s2.bind(&socket2::SockAddr::from(bind_sa)).is_err() {
        return found;
    }
    let std_sock: std::net::UdpSocket = s2.into();
    let Ok(sock) = UdpSocket::from_std(std_sock) else {
        return found;
    };
    if sock
        .join_multicast_v4(UNITY_PLAYER_MULTICAST_ADDR, Ipv4Addr::UNSPECIFIED)
        .is_err()
    {
        return found;
    }
    let deadline = tokio::time::Instant::now() + timeout;
    let mut buf = [0u8; 2048];
    let mut seen = std::collections::HashSet::new();
    loop {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        if rem.is_zero() {
            break;
        }
        let Ok(Ok((n, src))) = tokio::time::timeout(rem, sock.recv_from(&mut buf)).await else {
            break;
        };
        let text = String::from_utf8_lossy(&buf[..n]);
        if let Some(info) = parse_unity_multicast_beacon(&text, src.ip().to_string())
            && seen.insert(info.id.clone())
        {
            found.push(info);
        }
    }
    found
}

fn parse_unity_multicast_beacon(text: &str, fallback_ip: String) -> Option<TargetInfo> {
    let field = |tag: &str| -> Option<String> {
        let idx = text.find(tag)?;
        let rest = &text[idx + tag.len()..];
        let val = rest.trim_start().split('[').next()?.trim();
        if val.is_empty() {
            None
        } else {
            Some(val.to_string())
        }
    };
    let ip = field("[IP]").unwrap_or(fallback_ip);
    let port = field("[Port]")?;
    let id_label = field("[Id]").unwrap_or_else(|| format!("UnityPlayer@{ip}"));
    let sdb_port = field("[DebuggerPort]")
        .or_else(|| {
            field("[Guid]").and_then(|g| {
                g.parse::<u32>()
                    .ok()
                    .map(|n| (56000 + (n % 1000)).to_string())
            })
        })
        .unwrap_or_else(|| "56000".to_string());
    let endpoint = format!("sdb://{ip}:{sdb_port}?player={ip}:{port}");
    Some(TargetInfo {
        id: endpoint.clone(),
        engine: GameEngineKind::Unity,
        title: format!("Unity Player ({id_label})"),
        pid: None,
        endpoint: Some(endpoint),
    })
}

fn is_log_guid(guid: &[u8; 16]) -> bool {
    guid == &PC_GUID_LOG
        || guid == &UNITY_NATIVE_LOG_GUID_BE
        || guid == &UNITY_NATIVE_LOG_GUID_MS
        || guid == &UNITY_NATIVE_CLEAN_LOG_GUID_BE
        || guid == &UNITY_NATIVE_CLEAN_LOG_GUID_MS
}

fn ingest_player_packet(
    guid: &[u8; 16],
    payload: &[u8],
    logs: &mut LogRingBuffer,
    perf: &mut PerfMetrics,
) {
    if is_log_guid(guid) {
        if let Ok(val) = serde_json::from_slice::<Value>(payload) {
            if let Some(msg) = val.get("message").and_then(Value::as_str) {
                let lvl = match val.get("level").and_then(Value::as_str).unwrap_or("info") {
                    "error" | "exception" => LogLevel::Error,
                    "warn" | "warning" => LogLevel::Warn,
                    _ => LogLevel::Info,
                };
                let stack = val.get("stack").and_then(Value::as_str).map(str::to_string);
                logs.push(lvl, "unity.console", msg, stack);
            }
        } else {
            let text = String::from_utf8_lossy(payload);
            let line = text.trim_matches('\0').trim();
            if !line.is_empty() {
                let lvl = if line.contains("Exception") || line.contains("Error") {
                    LogLevel::Error
                } else if line.contains("Warning") {
                    LogLevel::Warn
                } else {
                    LogLevel::Info
                };
                logs.push(lvl, "unity.console", line, None);
            }
        }
        return;
    }
    let Ok(val) = serde_json::from_slice::<Value>(payload) else {
        return;
    };
    if guid == &PC_GUID_PROFILER {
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

    #[test]
    fn sdb_wire_value_u8_and_u16_roundtrip() {
        let mut buf = Vec::new();
        encode_sdb_value(&mut buf, &SdbWireValue::U8(200));
        encode_sdb_value(&mut buf, &SdbWireValue::U16(0x0007));
        let mut pos = 0;
        let v1 = decode_sdb_value(&buf, &mut pos).unwrap();
        let v2 = decode_sdb_value(&buf, &mut pos).unwrap();
        assert!(matches!(v1, SdbWireValue::U8(200)));
        assert!(matches!(v2, SdbWireValue::U16(7)));
        assert_eq!(pos, buf.len());
    }
}
