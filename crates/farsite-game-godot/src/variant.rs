//! Godot 4.0–current binary `Variant` marshalling codec (`core/io/marshalls.cpp`).
//!
//! Covers all Godot 4.x built-in `Variant::Type` IDs (`0..=38`) so `scene:inspect_object`
//! packets containing `AABB`, `Basis`, `Transform2D`, `RID`, `Callable`, `Signal`, or
//! `Packed*Array` values never fail to decode.

use farsite_game_proto::{Quat, Rect, Transform3D, Vec3};
use serde_json::{Map, Value, json};
use thiserror::Error;

const HEADER_TYPE_MASK: u32 = 0xffff;
const HEADER_DATA_FLAG_64: u32 = 1 << 16;

// Godot 4.x `Variant::Type` discriminants (`core/variant/variant.h`, 0..=38).
const TYPE_NIL: u32 = 0;
const TYPE_BOOL: u32 = 1;
const TYPE_INT: u32 = 2;
const TYPE_FLOAT: u32 = 3;
const TYPE_STRING: u32 = 4;
const TYPE_VECTOR2: u32 = 5;
const TYPE_VECTOR2I: u32 = 6;
const TYPE_RECT2: u32 = 7;
const TYPE_RECT2I: u32 = 8;
const TYPE_VECTOR3: u32 = 9;
const TYPE_VECTOR3I: u32 = 10;
const TYPE_TRANSFORM2D: u32 = 11;
const TYPE_VECTOR4: u32 = 12;
const TYPE_VECTOR4I: u32 = 13;
const TYPE_PLANE: u32 = 14;
const TYPE_QUATERNION: u32 = 15;
const TYPE_AABB: u32 = 16;
const TYPE_BASIS: u32 = 17;
const TYPE_TRANSFORM3D: u32 = 18;
const TYPE_PROJECTION: u32 = 19;
const TYPE_COLOR: u32 = 20;
const TYPE_STRING_NAME: u32 = 21;
const TYPE_NODE_PATH: u32 = 22;
const TYPE_RID: u32 = 23;
const TYPE_OBJECT_ID: u32 = 24;
const TYPE_CALLABLE: u32 = 25;
const TYPE_SIGNAL: u32 = 26;
const TYPE_DICTIONARY: u32 = 27;
const TYPE_ARRAY: u32 = 28;
const TYPE_PACKED_BYTE_ARRAY: u32 = 29;
const TYPE_PACKED_INT32_ARRAY: u32 = 30;
const TYPE_PACKED_INT64_ARRAY: u32 = 31;
const TYPE_PACKED_FLOAT32_ARRAY: u32 = 32;
const TYPE_PACKED_FLOAT64_ARRAY: u32 = 33;
const TYPE_PACKED_STRING_ARRAY: u32 = 34;
const TYPE_PACKED_VECTOR2_ARRAY: u32 = 35;
const TYPE_PACKED_VECTOR3_ARRAY: u32 = 36;
const TYPE_PACKED_COLOR_ARRAY: u32 = 37;
const TYPE_PACKED_VECTOR4_ARRAY: u32 = 38;

const MAX_RECURSION_DEPTH: usize = 64;

#[derive(Debug, Error)]
pub enum VariantError {
    #[error("unexpected EOF while decoding Godot Variant")]
    UnexpectedEof,
    #[error("invalid UTF-8 string in Godot Variant: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),
    #[error("unsupported Godot Variant type id {0}")]
    UnsupportedType(u32),
    #[error("Godot Variant nesting exceeded depth limit")]
    DepthLimit,
}

/// Godot 4.x `Variant` representation covering all built-in debugger/inspector types.
#[derive(Debug, Clone, PartialEq)]
pub enum GodotVariant {
    Nil,
    Bool(bool),
    Int(i64),
    Float(f64),
    String(String),
    Vector2(f32, f32),
    Vector2i(i32, i32),
    Rect2(Rect),
    Rect2i(i32, i32, i32, i32),
    Vector3(Vec3),
    Vector3i(i32, i32, i32),
    Vector4(f32, f32, f32, f32),
    Vector4i(i32, i32, i32, i32),
    Quaternion(Quat),
    Transform3D(Transform3D),
    Color(f32, f32, f32, f32),
    Rid(u64),
    ObjectId(u64),
    Dictionary(Vec<(GodotVariant, GodotVariant)>),
    Array(Vec<GodotVariant>),
    PackedByteArray(Vec<u8>),
    /// Summary placeholder for large/opaque Godot types (AABB, Basis, Projection, Packed*Array, Callable, Signal).
    Opaque { type_name: &'static str, summary: Value },
}

impl GodotVariant {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Int(n) => Some(*n),
            Self::ObjectId(id) => Some(*id as i64),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self {
            Self::Int(n) if *n >= 0 => Some(*n as u64),
            Self::ObjectId(id) | Self::Rid(id) => Some(*id),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Float(f) => Some(*f),
            Self::Int(n) => Some(*n as f64),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[GodotVariant]> {
        match self {
            Self::Array(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    /// Convert a Godot `Variant` into JSON for `WorldEntity.properties` and CLI output.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Nil => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(n) => json!(n),
            Self::Float(f) => json!(f),
            Self::String(s) => Value::String(s.clone()),
            Self::Vector2(x, y) => json!([x, y]),
            Self::Vector2i(x, y) => json!([x, y]),
            Self::Rect2(r) => json!({ "x": r.x, "y": r.y, "width": r.width, "height": r.height }),
            Self::Rect2i(x, y, w, h) => json!({ "x": x, "y": y, "width": w, "height": h }),
            Self::Vector3(v) => json!([v.x, v.y, v.z]),
            Self::Vector3i(x, y, z) => json!([x, y, z]),
            Self::Vector4(x, y, z, w) => json!([x, y, z, w]),
            Self::Vector4i(x, y, z, w) => json!([x, y, z, w]),
            Self::Quaternion(q) => json!([q.x, q.y, q.z, q.w]),
            Self::Transform3D(t) => serde_json::to_value(t).unwrap_or(Value::Null),
            Self::Color(r, g, b, a) => json!([r, g, b, a]),
            Self::Rid(id) | Self::ObjectId(id) => json!(id),
            Self::Array(items) => Value::Array(items.iter().map(Self::to_json).collect()),
            Self::Dictionary(pairs) => {
                let mut map = Map::new();
                for (k, v) in pairs {
                    let key = k.as_str().map(str::to_string).unwrap_or_else(|| k.to_json().to_string());
                    map.insert(key, v.to_json());
                }
                Value::Object(map)
            }
            Self::PackedByteArray(bytes) => json!({ "bytes": bytes.len() }),
            Self::Opaque { type_name, summary } => json!({ "type": type_name, "value": summary }),
        }
    }

    /// Convert a JSON value into a Godot `Variant` for `live_set_node_property`.
    pub fn from_json(value: &Value) -> Self {
        match value {
            Value::Null => Self::Nil,
            Value::Bool(b) => Self::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    Self::Int(i)
                } else {
                    Self::Float(n.as_f64().unwrap_or(0.0))
                }
            }
            Value::String(s) => Self::String(s.clone()),
            Value::Array(items) => {
                if items.len() == 3 && items.iter().all(Value::is_number) {
                    return Self::Vector3(Vec3 {
                        x: items[0].as_f64().unwrap_or(0.0) as f32,
                        y: items[1].as_f64().unwrap_or(0.0) as f32,
                        z: items[2].as_f64().unwrap_or(0.0) as f32,
                    });
                }
                Self::Array(items.iter().map(Self::from_json).collect())
            }
            Value::Object(map) => Self::Dictionary(
                map.iter()
                    .map(|(k, v)| (Self::String(k.clone()), Self::from_json(v)))
                    .collect(),
            ),
        }
    }
}

/// Encode a `GodotVariant` into Godot 4's binary marshalling format.
pub fn encode_variant(v: &GodotVariant, out: &mut Vec<u8>) {
    match v {
        GodotVariant::Nil | GodotVariant::Opaque { .. } => {
            out.extend_from_slice(&TYPE_NIL.to_le_bytes());
        }
        GodotVariant::Bool(b) => {
            out.extend_from_slice(&TYPE_BOOL.to_le_bytes());
            out.extend_from_slice(&u32::from(*b).to_le_bytes());
        }
        GodotVariant::Int(n) => {
            if i32::try_from(*n).is_ok() {
                out.extend_from_slice(&TYPE_INT.to_le_bytes());
                out.extend_from_slice(&(*n as i32).to_le_bytes());
            } else {
                out.extend_from_slice(&(TYPE_INT | HEADER_DATA_FLAG_64).to_le_bytes());
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
        GodotVariant::Float(f) => {
            out.extend_from_slice(&(TYPE_FLOAT | HEADER_DATA_FLAG_64).to_le_bytes());
            out.extend_from_slice(&f.to_le_bytes());
        }
        GodotVariant::String(s) => {
            out.extend_from_slice(&TYPE_STRING.to_le_bytes());
            encode_padded_bytes(s.as_bytes(), out);
        }
        GodotVariant::Vector2(x, y) => {
            out.extend_from_slice(&TYPE_VECTOR2.to_le_bytes());
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        GodotVariant::Vector2i(x, y) => {
            out.extend_from_slice(&TYPE_VECTOR2I.to_le_bytes());
            out.extend_from_slice(&x.to_le_bytes());
            out.extend_from_slice(&y.to_le_bytes());
        }
        GodotVariant::Rect2(r) => {
            out.extend_from_slice(&TYPE_RECT2.to_le_bytes());
            for f in [r.x, r.y, r.width, r.height] {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        GodotVariant::Rect2i(x, y, w, h) => {
            out.extend_from_slice(&TYPE_RECT2I.to_le_bytes());
            for n in [x, y, w, h] {
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
        GodotVariant::Vector3(v3) => {
            out.extend_from_slice(&TYPE_VECTOR3.to_le_bytes());
            for f in [v3.x, v3.y, v3.z] {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        GodotVariant::Vector3i(x, y, z) => {
            out.extend_from_slice(&TYPE_VECTOR3I.to_le_bytes());
            for n in [x, y, z] {
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
        GodotVariant::Vector4(x, y, z, w) => {
            out.extend_from_slice(&TYPE_VECTOR4.to_le_bytes());
            for f in [x, y, z, w] {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        GodotVariant::Vector4i(x, y, z, w) => {
            out.extend_from_slice(&TYPE_VECTOR4I.to_le_bytes());
            for n in [x, y, z, w] {
                out.extend_from_slice(&n.to_le_bytes());
            }
        }
        GodotVariant::Quaternion(q) => {
            out.extend_from_slice(&TYPE_QUATERNION.to_le_bytes());
            for f in [q.x, q.y, q.z, q.w] {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        GodotVariant::Transform3D(t) => {
            out.extend_from_slice(&TYPE_TRANSFORM3D.to_le_bytes());
            let q = t.rotation;
            let (xx, yy, zz) = (q.x * q.x, q.y * q.y, q.z * q.z);
            let (xy, xz, yz) = (q.x * q.y, q.x * q.z, q.y * q.z);
            let (wx, wy, wz) = (q.w * q.x, q.w * q.y, q.w * q.z);
            let floats = [
                (1.0 - 2.0 * (yy + zz)) * t.scale.x,
                (2.0 * (xy - wz)) * t.scale.y,
                (2.0 * (xz + wy)) * t.scale.z,
                (2.0 * (xy + wz)) * t.scale.x,
                (1.0 - 2.0 * (xx + zz)) * t.scale.y,
                (2.0 * (yz - wx)) * t.scale.z,
                (2.0 * (xz - wy)) * t.scale.x,
                (2.0 * (yz + wx)) * t.scale.y,
                (1.0 - 2.0 * (xx + yy)) * t.scale.z,
                t.position.x,
                t.position.y,
                t.position.z,
            ];
            for f in floats {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        GodotVariant::Color(r, g, b, a) => {
            out.extend_from_slice(&TYPE_COLOR.to_le_bytes());
            for f in [r, g, b, a] {
                out.extend_from_slice(&f.to_le_bytes());
            }
        }
        GodotVariant::Rid(id) => {
            out.extend_from_slice(&TYPE_RID.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        GodotVariant::ObjectId(id) => {
            let header = TYPE_OBJECT_ID | HEADER_DATA_FLAG_64;
            out.extend_from_slice(&header.to_le_bytes());
            out.extend_from_slice(&id.to_le_bytes());
        }
        GodotVariant::Dictionary(pairs) => {
            out.extend_from_slice(&TYPE_DICTIONARY.to_le_bytes());
            out.extend_from_slice(&(pairs.len() as u32).to_le_bytes());
            for (k, val) in pairs {
                encode_variant(k, out);
                encode_variant(val, out);
            }
        }
        GodotVariant::Array(items) => {
            out.extend_from_slice(&TYPE_ARRAY.to_le_bytes());
            out.extend_from_slice(&(items.len() as u32).to_le_bytes());
            for item in items {
                encode_variant(item, out);
            }
        }
        GodotVariant::PackedByteArray(bytes) => {
            out.extend_from_slice(&TYPE_PACKED_BYTE_ARRAY.to_le_bytes());
            encode_padded_bytes(bytes, out);
        }
    }
}

/// Encode a single Godot `PacketPeerStream` TCP packet (`u32 LE len` + Variant bytes).
pub fn encode_packet(v: &GodotVariant) -> Vec<u8> {
    let mut payload = Vec::new();
    encode_variant(v, &mut payload);
    let mut packet = Vec::with_capacity(4 + payload.len());
    packet.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    packet.extend_from_slice(&payload);
    packet
}

/// Decode a single `GodotVariant` from a byte slice.
pub fn decode_variant(bytes: &[u8]) -> Result<GodotVariant, VariantError> {
    let mut cursor = Cursor::new(bytes);
    decode_inner(&mut cursor, 0)
}

fn encode_padded_bytes(bytes: &[u8], out: &mut Vec<u8>) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
    let pad = (4 - (bytes.len() % 4)) % 4;
    out.extend(std::iter::repeat_n(0u8, pad));
}

struct Cursor<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], VariantError> {
        let end = self.pos.checked_add(n).ok_or(VariantError::UnexpectedEof)?;
        if end > self.buf.len() {
            return Err(VariantError::UnexpectedEof);
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, VariantError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_i32(&mut self) -> Result<i32, VariantError> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_i64(&mut self) -> Result<i64, VariantError> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn read_u64(&mut self) -> Result<u64, VariantError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn read_f32(&mut self) -> Result<f32, VariantError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn read_f64(&mut self) -> Result<f64, VariantError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn read_real(&mut self, is_64: bool) -> Result<f32, VariantError> {
        if is_64 { Ok(self.read_f64()? as f32) } else { self.read_f32() }
    }

    fn read_reals(&mut self, count: usize, is_64: bool) -> Result<Vec<f32>, VariantError> {
        let mut vals = Vec::with_capacity(count);
        for _ in 0..count {
            vals.push(self.read_real(is_64)?);
        }
        Ok(vals)
    }

    fn read_padded_bytes(&mut self) -> Result<Vec<u8>, VariantError> {
        let len = self.read_u32()? as usize;
        let data = self.take(len)?.to_vec();
        let pad = (4 - (len % 4)) % 4;
        if pad > 0 {
            let _ = self.take(pad)?;
        }
        Ok(data)
    }
}

fn decode_inner(c: &mut Cursor<'_>, depth: usize) -> Result<GodotVariant, VariantError> {
    if depth > MAX_RECURSION_DEPTH {
        return Err(VariantError::DepthLimit);
    }
    let header = c.read_u32()?;
    let ty = header & HEADER_TYPE_MASK;
    let is_64 = (header & HEADER_DATA_FLAG_64) != 0;
    let real_bytes = if is_64 { 8usize } else { 4usize };

    match ty {
        TYPE_NIL => Ok(GodotVariant::Nil),
        TYPE_BOOL => Ok(GodotVariant::Bool(c.read_u32()? != 0)),
        TYPE_INT => Ok(GodotVariant::Int(if is_64 { c.read_i64()? } else { i64::from(c.read_i32()?) })),
        TYPE_FLOAT => Ok(GodotVariant::Float(if is_64 { c.read_f64()? } else { f64::from(c.read_f32()?) })),
        TYPE_STRING | TYPE_STRING_NAME => Ok(GodotVariant::String(String::from_utf8(c.read_padded_bytes()?)?)),
        TYPE_VECTOR2 => Ok(GodotVariant::Vector2(c.read_real(is_64)?, c.read_real(is_64)?)),
        TYPE_VECTOR2I => Ok(GodotVariant::Vector2i(c.read_i32()?, c.read_i32()?)),
        TYPE_RECT2 => Ok(GodotVariant::Rect2(Rect {
            x: c.read_real(is_64)?,
            y: c.read_real(is_64)?,
            width: c.read_real(is_64)?,
            height: c.read_real(is_64)?,
        })),
        TYPE_RECT2I => Ok(GodotVariant::Rect2i(c.read_i32()?, c.read_i32()?, c.read_i32()?, c.read_i32()?)),
        TYPE_VECTOR3 => Ok(GodotVariant::Vector3(Vec3 {
            x: c.read_real(is_64)?,
            y: c.read_real(is_64)?,
            z: c.read_real(is_64)?,
        })),
        TYPE_VECTOR3I => Ok(GodotVariant::Vector3i(c.read_i32()?, c.read_i32()?, c.read_i32()?)),
        TYPE_TRANSFORM2D => Ok(GodotVariant::Opaque { type_name: "Transform2D", summary: json!(c.read_reals(6, is_64)?) }),
        TYPE_VECTOR4 => Ok(GodotVariant::Vector4(c.read_real(is_64)?, c.read_real(is_64)?, c.read_real(is_64)?, c.read_real(is_64)?)),
        TYPE_VECTOR4I => Ok(GodotVariant::Vector4i(c.read_i32()?, c.read_i32()?, c.read_i32()?, c.read_i32()?)),
        TYPE_PLANE => Ok(GodotVariant::Opaque { type_name: "Plane", summary: json!(c.read_reals(4, is_64)?) }),
        TYPE_QUATERNION => Ok(GodotVariant::Quaternion(Quat {
            x: c.read_real(is_64)?,
            y: c.read_real(is_64)?,
            z: c.read_real(is_64)?,
            w: c.read_real(is_64)?,
        })),
        TYPE_AABB => Ok(GodotVariant::Opaque { type_name: "AABB", summary: json!(c.read_reals(6, is_64)?) }),
        TYPE_BASIS => Ok(GodotVariant::Opaque { type_name: "Basis", summary: json!(c.read_reals(9, is_64)?) }),
        TYPE_TRANSFORM3D => {
            let m = c.read_reals(12, is_64)?;
            let sx = (m[0] * m[0] + m[3] * m[3] + m[6] * m[6]).sqrt();
            let sy = (m[1] * m[1] + m[4] * m[4] + m[7] * m[7]).sqrt();
            let sz = (m[2] * m[2] + m[5] * m[5] + m[8] * m[8]).sqrt();
            let (isx, isy, isz) = (
                if sx > 1e-6 { 1.0 / sx } else { 0.0 },
                if sy > 1e-6 { 1.0 / sy } else { 0.0 },
                if sz > 1e-6 { 1.0 / sz } else { 0.0 },
            );
            let r00 = m[0] * isx;
            let r01 = m[1] * isy;
            let r02 = m[2] * isz;
            let r10 = m[3] * isx;
            let r11 = m[4] * isy;
            let r12 = m[5] * isz;
            let r20 = m[6] * isx;
            let r21 = m[7] * isy;
            let r22 = m[8] * isz;
            let rotation = basis_to_quat(r00, r01, r02, r10, r11, r12, r20, r21, r22);
            Ok(GodotVariant::Transform3D(Transform3D {
                position: Vec3 { x: m[9], y: m[10], z: m[11] },
                rotation,
                scale: Vec3 { x: sx, y: sy, z: sz },
            }))
        }
        TYPE_PROJECTION => Ok(GodotVariant::Opaque { type_name: "Projection", summary: json!(c.read_reals(16, is_64)?) }),
        TYPE_COLOR => Ok(GodotVariant::Color(c.read_f32()?, c.read_f32()?, c.read_f32()?, c.read_f32()?)),
        TYPE_NODE_PATH => decode_node_path(c),
        TYPE_RID => Ok(GodotVariant::Rid(c.read_u64()?)),
        TYPE_OBJECT_ID => {
            // In Godot 4 `core/io/marshalls.cpp`, tag 24 is `Variant::OBJECT`.
            // When `HEADER_DATA_FLAG_OBJECT_AS_ID` (bit 16) is set (or no serialized class follows),
            // it encodes an 8-byte `ObjectID`. Otherwise it encodes `[String class][u32 prop_count][(String, Variant)*]`.
            let as_id = (header & (1 << 16)) != 0;
            if as_id || c.remaining() == 8 {
                Ok(GodotVariant::ObjectId(c.read_u64()?))
            } else {
                let class_name = String::from_utf8(c.read_padded_bytes()?)?;
                let prop_count = (c.read_u32()? as usize).min(c.remaining() / 8);
                for _ in 0..prop_count {
                    let _ = c.read_padded_bytes()?;
                    let _ = decode_inner(c, depth + 1)?;
                }
                Ok(GodotVariant::Opaque {
                    type_name: "Object",
                    summary: json!({ "class": class_name, "properties": prop_count }),
                })
            }
        }
        TYPE_CALLABLE => Ok(GodotVariant::Opaque { type_name: "Callable", summary: Value::Null }),
        TYPE_SIGNAL => {
            // Godot 4 `marshalls.cpp`: `Variant::SIGNAL` encodes `[String name][u64 object_id]`.
            let name = String::from_utf8(c.read_padded_bytes()?)?;
            let object_id = c.read_u64()?;
            Ok(GodotVariant::Opaque {
                type_name: "Signal",
                summary: json!({ "name": name, "object_id": object_id }),
            })
        }
        TYPE_DICTIONARY => {
            // Godot 4.4+ typed Dictionary header encodes 2-bit key kind (bits 16..17)
            // and 2-bit value kind (bits 18..19) before the entry count.
            skip_container_type_meta(c, (header >> 16) & 0x3)?;
            skip_container_type_meta(c, (header >> 18) & 0x3)?;
            let count = (c.read_u32()? & 0x7fff_ffff) as usize;
            let cap = count.min(c.remaining() / 8);
            let mut pairs = Vec::with_capacity(cap);
            for _ in 0..count {
                pairs.push((decode_inner(c, depth + 1)?, decode_inner(c, depth + 1)?));
            }
            Ok(GodotVariant::Dictionary(pairs))
        }
        TYPE_ARRAY => {
            // Godot 4.4+ typed Array header encodes a 2-bit ContainerTypeKind in bits 16..17
            // before the element count (0=untyped, 1=builtin u32, 2=class_name str, 3=script str).
            skip_container_type_meta(c, (header >> 16) & 0x3)?;
            let count = (c.read_u32()? & 0x7fff_ffff) as usize;
            let cap = count.min(c.remaining() / 4);
            let mut items = Vec::with_capacity(cap);
            for _ in 0..count {
                items.push(decode_inner(c, depth + 1)?);
            }
            Ok(GodotVariant::Array(items))
        }
        TYPE_PACKED_BYTE_ARRAY => Ok(GodotVariant::PackedByteArray(c.read_padded_bytes()?)),
        TYPE_PACKED_INT32_ARRAY => skip_packed(c, 4, "PackedInt32Array"),
        TYPE_PACKED_INT64_ARRAY => skip_packed(c, 8, "PackedInt64Array"),
        TYPE_PACKED_FLOAT32_ARRAY => skip_packed(c, 4, "PackedFloat32Array"),
        TYPE_PACKED_FLOAT64_ARRAY => skip_packed(c, 8, "PackedFloat64Array"),
        TYPE_PACKED_STRING_ARRAY => {
            let count = c.read_u32()? as usize;
            let cap = count.min(c.remaining() / 4);
            let mut out = Vec::with_capacity(cap);
            for _ in 0..count {
                let s = String::from_utf8(c.read_padded_bytes()?)?;
                out.push(GodotVariant::String(s.trim_end_matches('\0').to_string()));
            }
            Ok(GodotVariant::Array(out))
        }
        TYPE_PACKED_VECTOR2_ARRAY => skip_packed(c, 2 * real_bytes, "PackedVector2Array"),
        TYPE_PACKED_VECTOR3_ARRAY => skip_packed(c, 3 * real_bytes, "PackedVector3Array"),
        TYPE_PACKED_COLOR_ARRAY => skip_packed(c, 16, "PackedColorArray"),
        TYPE_PACKED_VECTOR4_ARRAY => skip_packed(c, 4 * real_bytes, "PackedVector4Array"),
        other => Err(VariantError::UnsupportedType(other)),
    }
}

#[allow(clippy::too_many_arguments)]
fn basis_to_quat(
    r00: f32, r01: f32, r02: f32,
    r10: f32, r11: f32, r12: f32,
    r20: f32, r21: f32, r22: f32,
) -> Quat {
    let trace = r00 + r11 + r22;
    if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        Quat { x: (r21 - r12) / s, y: (r02 - r20) / s, z: (r10 - r01) / s, w: 0.25 * s }
    } else if r00 > r11 && r00 > r22 {
        let s = (1.0 + r00 - r11 - r22).max(1e-6).sqrt() * 2.0;
        Quat { x: 0.25 * s, y: (r01 + r10) / s, z: (r02 + r20) / s, w: (r21 - r12) / s }
    } else if r11 > r22 {
        let s = (1.0 + r11 - r00 - r22).max(1e-6).sqrt() * 2.0;
        Quat { x: (r01 + r10) / s, y: 0.25 * s, z: (r12 + r21) / s, w: (r02 - r20) / s }
    } else {
        let s = (1.0 + r22 - r00 - r11).max(1e-6).sqrt() * 2.0;
        Quat { x: (r02 + r20) / s, y: (r12 + r21) / s, z: 0.25 * s, w: (r10 - r01) / s }
    }
}

fn decode_node_path(c: &mut Cursor<'_>) -> Result<GodotVariant, VariantError> {
    let raw_name_count = c.read_u32()?;
    let new_fmt = (raw_name_count & 0x8000_0000) != 0;
    let name_count = (raw_name_count & 0x7fff_ffff) as usize;
    let subname_count = c.read_u32()? as usize;
    let flags = c.read_u32()?;
    let mut parts = Vec::with_capacity(name_count.min(c.remaining() / 4));
    for _ in 0..name_count {
        parts.push(String::from_utf8(c.read_padded_bytes()?)?);
    }
    let mut subs = Vec::with_capacity(subname_count.min(c.remaining() / 4));
    for _ in 0..subname_count {
        subs.push(String::from_utf8(c.read_padded_bytes()?)?);
    }
    let prefix = if new_fmt && (flags & 1) != 0 { "/" } else { "" };
    let mut joined = format!("{prefix}{}", parts.join("/"));
    if !subs.is_empty() {
        joined.push(':');
        joined.push_str(&subs.join(":"));
    }
    Ok(GodotVariant::String(joined))
}

fn skip_container_type_meta(c: &mut Cursor<'_>, kind: u32) -> Result<(), VariantError> {
    match kind {
        0 => Ok(()),
        1 => {
            let _ = c.read_u32()?;
            Ok(())
        }
        2 | 3 => {
            let _ = c.read_padded_bytes()?;
            Ok(())
        }
        _ => Ok(()),
    }
}

fn skip_packed(
    c: &mut Cursor<'_>,
    elem_bytes: usize,
    type_name: &'static str,
) -> Result<GodotVariant, VariantError> {
    let count = c.read_u32()? as usize;
    let total = count.checked_mul(elem_bytes).ok_or(VariantError::UnexpectedEof)?;
    let _ = c.take(total)?;
    Ok(GodotVariant::Opaque {
        type_name,
        summary: json!({ "len": count }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variant_roundtrips_debugger_message_envelope_and_nested_types() {
        let msg = GodotVariant::Array(vec![
            GodotVariant::String("scene:inspect_object".into()),
            GodotVariant::Int(1),
            GodotVariant::Array(vec![
                GodotVariant::Int(9_000_000_001),
                GodotVariant::Float(42.5),
                GodotVariant::Bool(true),
                GodotVariant::Vector3(Vec3 { x: 1.0, y: 2.5, z: -3.0 }),
                GodotVariant::Transform3D(Transform3D {
                    position: Vec3 { x: 4.0, y: 5.0, z: 6.0 },
                    ..Default::default()
                }),
                GodotVariant::Rid(77),
                GodotVariant::Nil,
            ]),
        ]);
        let pkt = encode_packet(&msg);
        let len = u32::from_le_bytes(pkt[..4].try_into().unwrap()) as usize;
        assert_eq!(len, pkt.len() - 4);
        assert_eq!(decode_variant(&pkt[4..]).unwrap(), msg);
    }

    #[test]
    fn variant_decodes_godot_4_extended_inspector_types_without_error() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&TYPE_AABB.to_le_bytes());
        for f in [0.0f32, 0.0, 0.0, 1.0, 2.0, 3.0] {
            raw.extend_from_slice(&f.to_le_bytes());
        }
        assert!(matches!(decode_variant(&raw).unwrap(), GodotVariant::Opaque { type_name: "AABB", .. }));

        let mut packed = Vec::new();
        packed.extend_from_slice(&TYPE_PACKED_VECTOR4_ARRAY.to_le_bytes());
        packed.extend_from_slice(&1u32.to_le_bytes());
        for f in [1.0f32, 2.0, 3.0, 4.0] {
            packed.extend_from_slice(&f.to_le_bytes());
        }
        assert!(matches!(
            decode_variant(&packed).unwrap(),
            GodotVariant::Opaque { type_name: "PackedVector4Array", .. }
        ));

        // Godot 4.4+ typed Array (CONTAINER_TYPE_KIND_BUILTIN = 1 -> NodePath = 22, count = 0)
        let mut typed_arr = Vec::new();
        typed_arr.extend_from_slice(&(TYPE_ARRAY | (1 << 16)).to_le_bytes());
        typed_arr.extend_from_slice(&TYPE_NODE_PATH.to_le_bytes());
        typed_arr.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_variant(&typed_arr).unwrap(), GodotVariant::Array(Vec::new()));

        // Godot 4.4+ typed Dictionary (key=String builtin 1, val=class_name 2 "Node", count = 0)
        let mut typed_dict = Vec::new();
        typed_dict.extend_from_slice(&(TYPE_DICTIONARY | (1 << 16) | (2 << 18)).to_le_bytes());
        typed_dict.extend_from_slice(&TYPE_STRING.to_le_bytes());
        encode_padded_bytes(b"Node", &mut typed_dict);
        typed_dict.extend_from_slice(&0u32.to_le_bytes());
        assert_eq!(decode_variant(&typed_dict).unwrap(), GodotVariant::Dictionary(Vec::new()));
    }
}
