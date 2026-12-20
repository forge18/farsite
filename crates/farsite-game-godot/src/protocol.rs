//! Godot 4.0–current `EngineDebugger` / `SceneDebugger` message protocol over TCP.
//!
//! Uses an ordered, additive/mutating [`GodotDialect`] table resolved once per session so
//! additions, replacements, and removals across Godot 4.0 → 4.6+ live in one place.

use crate::variant::{GodotVariant, VariantError, decode_variant, encode_packet};
use farsite_game_proto::{
    CameraState, DebugDrawMode, LogEntry, LogLevel, PerfMetrics, Rect, Transform3D, UiNode,
    UiState, Vec3, WorldEntity,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const MAX_PACKET_BYTES: usize = 64 * 1024 * 1024;

/// Parsed Godot semantic version (e.g. `4.0.3`, `4.3.0`, `4.5.1`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GodotVersion {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl GodotVersion {
    pub const V4_0: Self = Self { major: 4, minor: 0, patch: 0 };
    pub const V4_1: Self = Self { major: 4, minor: 1, patch: 0 };
    pub const V4_2: Self = Self { major: 4, minor: 2, patch: 0 };
    pub const V4_5: Self = Self { major: 4, minor: 5, patch: 0 };

    /// Parse `godot --version` output such as `"4.3.stable.official.77dcf97d8"` or `"4.5.1.dev"`.
    pub fn parse(raw: &str) -> Option<Self> {
        let first = raw.split_whitespace().next()?;
        let mut parts = first.split('.');
        let major = parts.next()?.parse().ok()?;
        let minor = parts.next()?.parse().ok()?;
        let patch = parts.next().and_then(|p| p.parse().ok()).unwrap_or(0);
        Some(Self { major, minor, patch })
    }
}

/// Wire envelope layout for `RemoteDebuggerPeerTCP`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EnvelopeFormat {
    /// Godot 4.0–4.1: `[message: String, data: Array]`
    V40Legacy,
    /// Godot 4.2–current: `[message: String, thread_id: Int, data: Array]`
    V42Threaded,
}

/// Session-scoped protocol dialect built by applying ordered Godot version deltas.
///
/// To support future Godot releases, append one `if version >= ...` block in
/// [`GodotDialect::for_version`] for any addition, replacement, or removal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GodotDialect {
    pub version: GodotVersion,
    pub envelope: EnvelopeFormat,
    pub scene_tree_fields: usize,
    pub accesskit_cli_args: Option<(&'static str, &'static str)>,
    pub use_accesskit_ui: bool,
    pub scene_tree_cmd: &'static str,
    pub inspect_object_cmd: &'static str,
    pub set_prop_cmd: &'static str,
    pub pick_point_cmd: Option<&'static str>,
}

impl Default for GodotDialect {
    fn default() -> Self {
        Self::for_version(GodotVersion::V4_5)
    }
}

impl GodotDialect {
    /// Build the exact wire dialect for `version` via ordered chronological deltas (4.0 → current).
    pub fn for_version(version: GodotVersion) -> Self {
        // Baseline: Godot 4.0
        let mut d = Self {
            version,
            envelope: EnvelopeFormat::V40Legacy,
            scene_tree_fields: 5,
            accesskit_cli_args: None,
            use_accesskit_ui: false,
            scene_tree_cmd: "scene:request_scene_tree",
            inspect_object_cmd: "scene:inspect_object",
            set_prop_cmd: "scene:set_object_property",
            pick_point_cmd: None,
        };

        // Godot 4.1+: SceneDebuggerTree adds a 6th `view_flags` field per node (replacement).
        if version >= GodotVersion::V4_1 {
            d.scene_tree_fields = 6;
        }
        // Godot 4.2+: Multi-threaded EngineDebugger switches to 3-element envelope (replacement).
        if version >= GodotVersion::V4_2 {
            d.envelope = EnvelopeFormat::V42Threaded;
        }
        // Godot 4.5+: Native AccessKit UI exposed via `--accessibility always`, and batched
        // `scene:inspect_objects` replaces single `scene:inspect_object`.
        if version >= GodotVersion::V4_5 {
            d.accesskit_cli_args = Some(("--accessibility", "always"));
            d.use_accesskit_ui = true;
            d.inspect_object_cmd = "scene:inspect_objects";
        }

        d
    }

    pub fn summary_json(&self) -> Value {
        json!({
            "godot_version": format!("{}.{}.{}", self.version.major, self.version.minor, self.version.patch),
            "envelope": format!("{:?}", self.envelope),
            "scene_tree_fields": self.scene_tree_fields,
            "use_accesskit_ui": self.use_accesskit_ui,
        })
    }
}

/// Decoded `EngineDebugger` message.
#[derive(Debug, Clone, PartialEq)]
pub struct DebuggerMessage {
    pub name: String,
    pub thread_id: i64,
    pub data: Vec<GodotVariant>,
    pub envelope: EnvelopeFormat,
}

impl DebuggerMessage {
    pub fn to_variant(&self) -> GodotVariant {
        match self.envelope {
            EnvelopeFormat::V40Legacy => GodotVariant::Array(vec![
                GodotVariant::String(self.name.clone()),
                GodotVariant::Array(self.data.clone()),
            ]),
            EnvelopeFormat::V42Threaded => GodotVariant::Array(vec![
                GodotVariant::String(self.name.clone()),
                GodotVariant::Int(self.thread_id),
                GodotVariant::Array(self.data.clone()),
            ]),
        }
    }

    pub fn from_variant(v: &GodotVariant) -> Option<Self> {
        let arr = v.as_array()?;
        match arr {
            [GodotVariant::String(name), GodotVariant::Array(data)] => Some(Self {
                name: name.clone(),
                thread_id: 1,
                data: data.clone(),
                envelope: EnvelopeFormat::V40Legacy,
            }),
            [GodotVariant::String(name), GodotVariant::Int(tid), GodotVariant::Array(data)] => {
                Some(Self {
                    name: name.clone(),
                    thread_id: *tid,
                    data: data.clone(),
                    envelope: EnvelopeFormat::V42Threaded,
                })
            }
            _ => None,
        }
    }
}

/// Read one length-prefixed `Variant` packet from a Godot TCP stream without over-reading
/// subsequent pipelined frames.
pub async fn read_debugger_message(stream: &mut TcpStream) -> Result<DebuggerMessage, String> {
    let mut len_buf = [0u8; 4];
    stream
        .read_exact(&mut len_buf)
        .await
        .map_err(|e| format!("read Godot packet length: {e}"))?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_PACKET_BYTES {
        return Err(format!("invalid Godot packet length: {len}"));
    }
    let mut payload = vec![0u8; len];
    stream
        .read_exact(&mut payload)
        .await
        .map_err(|e| format!("read Godot packet payload: {e}"))?;
    let variant = decode_variant(&payload).map_err(|e: VariantError| e.to_string())?;
    DebuggerMessage::from_variant(&variant).ok_or_else(|| {
        "unexpected Godot Variant envelope (expected [msg, data] or [msg, tid, data])".into()
    })
}

/// Cancel-safe buffered reader for Godot's length-prefixed `Variant` TCP stream.
///
/// Retains partial bytes in `rx_buf` across timeout cancellations so framing never desyncs.
pub async fn read_debugger_message_buffered(
    stream: &mut TcpStream,
    rx_buf: &mut Vec<u8>,
) -> Result<DebuggerMessage, String> {
    loop {
        if rx_buf.len() >= 4 {
            let len = u32::from_le_bytes([rx_buf[0], rx_buf[1], rx_buf[2], rx_buf[3]]) as usize;
            if len == 0 || len > MAX_PACKET_BYTES {
                rx_buf.clear();
                return Err(format!("invalid Godot packet length: {len}"));
            }
            if rx_buf.len() >= 4 + len {
                let payload = rx_buf[4..4 + len].to_vec();
                rx_buf.drain(..4 + len);
                let variant = decode_variant(&payload).map_err(|e: VariantError| e.to_string())?;
                return DebuggerMessage::from_variant(&variant).ok_or_else(|| {
                    "unexpected Godot Variant envelope (expected [msg, data] or [msg, tid, data])"
                        .into()
                });
            }
        }
        let mut chunk = [0u8; 8192];
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| format!("read Godot packet stream: {e}"))?;
        if n == 0 {
            return Err("Godot remote-debug stream closed (EOF)".into());
        }
        rx_buf.extend_from_slice(&chunk[..n]);
    }
}

/// Write one length-prefixed `Variant` command packet to a Godot TCP stream.
pub async fn write_debugger_message(
    stream: &mut TcpStream,
    envelope: EnvelopeFormat,
    name: &str,
    data: Vec<GodotVariant>,
) -> Result<(), String> {
    let msg = DebuggerMessage {
        name: name.to_string(),
        thread_id: 1,
        data,
        envelope,
    };
    let bytes = encode_packet(&msg.to_variant());
    stream
        .write_all(&bytes)
        .await
        .map_err(|e| format!("write Godot packet '{name}': {e}"))?;
    stream
        .flush()
        .await
        .map_err(|e| format!("flush Godot packet '{name}': {e}"))
}

/// Parse a `scene:scene_tree` flattened `Variant` array (supporting both Godot 4.0 5-field
/// and Godot 4.1–current 6-field node layouts) into normalized `WorldEntity` items.
pub fn parse_scene_tree(data: &[GodotVariant]) -> (String, Vec<WorldEntity>) {
    let mut entities = Vec::new();
    let mut idx = 0usize;
    let mut root_scene = "Main".to_string();

    fn parse_node(
        data: &[GodotVariant],
        idx: &mut usize,
        parent_id: Option<u64>,
        parent_path: &str,
        out: &mut Vec<WorldEntity>,
        root_scene: &mut String,
    ) {
        if *idx + 4 >= data.len() {
            return;
        }
        let Some(child_count) = data[*idx].as_i64().filter(|&c| c >= 0) else {
            return;
        };
        let Some(name) = data[*idx + 1].as_str() else {
            return;
        };
        let Some(class_name) = data[*idx + 2].as_str() else {
            return;
        };
        let Some(object_id) = data[*idx + 3].as_u64() else {
            return;
        };
        let scene_file = data[*idx + 4].as_str().unwrap_or("");
        *idx += 5;

        // Godot 4.1+ appends a 6th `view_flags: Int` bitmask per node; Godot 4.0 omits it.
        // Bit 0 = VIEW_VISIBLE, Bit 1 = VIEW_VISIBLE_IN_TREE. Non-visual nodes carry 0.
        let mut active = true;
        let mut view_flags_opt: Option<i64> = None;
        if let Some(flags) = data.get(*idx).and_then(GodotVariant::as_i64) {
            let looks_like_next_node = data.get(*idx + 1).and_then(GodotVariant::as_str).is_some()
                && data.get(*idx + 2).and_then(GodotVariant::as_str).is_some()
                && data.get(*idx + 3).and_then(GodotVariant::as_u64).is_some();
            if !looks_like_next_node {
                view_flags_opt = Some(flags);
                let is_visual = class_name.contains("2D")
                    || class_name.contains("3D")
                    || class_name.contains("Control")
                    || class_name.contains("CanvasItem")
                    || class_name.contains("Sprite")
                    || class_name.contains("Mesh")
                    || class_name.contains("Button")
                    || class_name.contains("Label");
                active = if flags == 0 {
                    !is_visual
                } else {
                    (flags & 0x03) != 0
                };
                *idx += 1;
            }
        }

        let path = if parent_path.is_empty() {
            format!("/{name}")
        } else {
            format!("{parent_path}/{name}")
        };
        if !scene_file.is_empty() && *root_scene == "Main" {
            *root_scene = scene_file
                .rsplit('/')
                .next()
                .unwrap_or(scene_file)
                .trim_end_matches(".tscn")
                .trim_end_matches(".scn")
                .to_string();
        }
        let mut properties = BTreeMap::new();
        if !scene_file.is_empty() {
            properties.insert("scene_file_path".into(), Value::String(scene_file.into()));
        }
        if let Some(vf) = view_flags_opt {
            properties.insert("view_flags".into(), json!(vf));
        }

        out.push(WorldEntity {
            id: object_id,
            parent_id,
            name: name.to_string(),
            kind: class_name.to_string(),
            path: path.clone(),
            tags: Vec::new(),
            components: vec![class_name.to_string()],
            active,
            transform: Transform3D::default(),
            screen_rect: None,
            in_frustum: true,
            distance_to_camera: None,
            properties,
        });

        for _ in 0..child_count {
            parse_node(data, idx, Some(object_id), &path, out, root_scene);
        }
    }

    while idx + 4 < data.len() {
        let before = idx;
        parse_node(data, &mut idx, None, "", &mut entities, &mut root_scene);
        if idx == before {
            break;
        }
    }
    if root_scene == "Main"
        && let Some(first_non_root) = entities.iter().find(|e| e.name != "root")
    {
        root_scene = first_non_root.name.clone();
    }
    (root_scene, entities)
}

/// Parse `scene:inspect_object` (`[object_id, class_name, props]`) or Godot 4.5+ batched
/// `scene:inspect_objects` (`[[object_id, class_name, props], ...]` or `[[[id, class, props], ...]]`).
pub fn parse_inspect_objects(data: &[GodotVariant]) -> Vec<(u64, String, BTreeMap<String, Value>)> {
    if let Some(single) = parse_single_inspect(data) {
        return vec![single];
    }
    let mut out = Vec::new();
    // Godot 4.5+/4.6 `scene:inspect_objects` sends `[ [id, class_name, props], ... ]`.
    for item in data {
        if let Some(arr) = item.as_array() {
            if let Some(parsed) = parse_single_inspect(arr) {
                out.push(parsed);
            } else {
                for nested in arr {
                    if let Some(nested_arr) = nested.as_array()
                        && let Some(parsed) = parse_single_inspect(nested_arr)
                    {
                        out.push(parsed);
                    }
                }
            }
        }
    }
    out
}

/// Parse `scene:inspect_object` payload `[object_id, class_name, properties_array]`.
pub fn parse_inspect_object(data: &[GodotVariant]) -> Option<(u64, String, BTreeMap<String, Value>)> {
    parse_inspect_objects(data).into_iter().next()
}

fn parse_single_inspect(data: &[GodotVariant]) -> Option<(u64, String, BTreeMap<String, Value>)> {
    let id = data.first()?.as_u64()?;
    let class_name = data.get(1).and_then(GodotVariant::as_str).unwrap_or("").to_string();
    let prop_arr = data.get(2)?.as_array()?;
    let mut props = BTreeMap::new();
    for entry in prop_arr {
        if let Some(fields) = entry.as_array()
            && let Some(name) = fields.first().and_then(GodotVariant::as_str)
            && let Some(val) = fields.last()
        {
            // Godot 4 inspector entries are 6-tuples `[name, type, hint, hint_string, usage, value]`.
            // Skip UI section headers (`PROPERTY_USAGE_GROUP = 64`, `CATEGORY = 128`, `SUBGROUP = 256`).
            if fields.len() >= 6
                && let Some(usage) = fields.get(4).and_then(GodotVariant::as_u64)
                && (usage & (64 | 128 | 256)) != 0
            {
                continue;
            }
            props.insert(name.to_string(), val.to_json());
        }
    }
    Some((id, class_name, props))
}

/// Apply inspected Godot object properties onto a cached `WorldEntity` (and optional `CameraState`).
pub fn apply_object_props(
    entity: &mut WorldEntity,
    props: &BTreeMap<String, Value>,
    camera: &mut Option<CameraState>,
) {
    for (k, v) in props {
        entity.properties.insert(k.clone(), v.clone());
    }
    if let Some(pos) = props.get("global_position").or_else(|| props.get("position"))
        && let Some(arr) = pos.as_array()
    {
        if arr.len() >= 3 {
            entity.transform.position = Vec3 {
                x: arr[0].as_f64().unwrap_or(0.0) as f32,
                y: arr[1].as_f64().unwrap_or(0.0) as f32,
                z: arr[2].as_f64().unwrap_or(0.0) as f32,
            };
        } else if arr.len() == 2 {
            entity.transform.position = Vec3 {
                x: arr[0].as_f64().unwrap_or(0.0) as f32,
                y: arr[1].as_f64().unwrap_or(0.0) as f32,
                z: 0.0,
            };
        }
    }
    if let Some(t) = props.get("global_transform").or_else(|| props.get("transform"))
        && let Ok(parsed) = serde_json::from_value::<Transform3D>(t.clone())
    {
        entity.transform = parsed;
    }
    if let Some(vis) = props.get("visible").and_then(Value::as_bool) {
        entity.active = vis;
    }
    if let (Some(pos), Some(sz)) = (
        props.get("global_position").or_else(|| props.get("position")).and_then(Value::as_array),
        props.get("size").and_then(Value::as_array),
    ) && pos.len() >= 2
        && sz.len() >= 2
    {
        entity.screen_rect = Some(Rect {
            x: pos[0].as_f64().unwrap_or(0.0) as f32,
            y: pos[1].as_f64().unwrap_or(0.0) as f32,
            width: sz[0].as_f64().unwrap_or(0.0) as f32,
            height: sz[1].as_f64().unwrap_or(0.0) as f32,
        });
    }
    if entity.kind.starts_with("Camera") {
        let fov = props.get("fov").and_then(Value::as_f64).unwrap_or(75.0) as f32;
        *camera = Some(CameraState {
            name: entity.name.clone(),
            transform: entity.transform,
            fov_deg: fov,
            orthographic: entity.kind == "Camera2D",
            viewport: (1280, 720),
        });
    }
}

/// Synthesize semantic `UiNode`s from Godot `Control`-derived nodes in `scene:scene_tree`
/// (provides zero-code UI inspection on Godot 4.0–4.4 prior to 4.5+ AccessKit).
pub fn synthesize_ui_from_scene_entities(entities: &[WorldEntity]) -> Vec<UiNode> {
    entities
        .iter()
        .filter_map(|e| {
            let role = godot_control_role(&e.kind)?;
            let name = e
                .properties
                .get("text")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| Some(e.name.clone()));
            let value = e
                .properties
                .get("value")
                .map(|v| v.to_string())
                .or_else(|| {
                    (role == "textbox")
                        .then(|| e.properties.get("text").and_then(Value::as_str).map(str::to_string))
                        .flatten()
                });
            let mut states = Vec::new();
            if e.active {
                states.push(UiState::Visible);
            }
            if !e.properties.get("disabled").and_then(Value::as_bool).unwrap_or(false) {
                states.push(UiState::Enabled);
            }
            let actions = match role {
                "button" | "checkbox" => vec!["click".into(), "focus".into()],
                "textbox" => vec!["focus".into(), "set_value".into()],
                _ => vec!["focus".into()],
            };
            Some(UiNode {
                id: e.id,
                parent_id: e.parent_id,
                role: role.into(),
                name,
                value,
                rect: e.screen_rect,
                states,
                actions,
            })
        })
        .collect()
}

fn godot_control_role(class_name: &str) -> Option<&'static str> {
    match class_name {
        "Button" | "TextureButton" | "MenuButton" | "LinkButton" => Some("button"),
        "CheckBox" | "CheckButton" => Some("checkbox"),
        "Label" | "RichTextLabel" => Some("label"),
        "LineEdit" | "TextEdit" | "CodeEdit" => Some("textbox"),
        "HSlider" | "VSlider" | "SpinBox" => Some("slider"),
        "OptionButton" => Some("combobox"),
        "ItemList" | "Tree" => Some("list"),
        "TabBar" | "TabContainer" => Some("tablist"),
        "ProgressBar" | "TextureProgressBar" => Some("progressbar"),
        "Panel" | "PanelContainer" | "Control" | "VBoxContainer" | "HBoxContainer" => Some("group"),
        _ => None,
    }
}

/// Parse a Godot `error` message into a `LogEntry`.
pub fn parse_error_log(seq: u64, data: &[GodotVariant]) -> Option<LogEntry> {
    let source_func = data.get(4).and_then(GodotVariant::as_str).unwrap_or("");
    let source_file = data.get(5).and_then(GodotVariant::as_str).unwrap_or("");
    let source_line = data.get(6).and_then(GodotVariant::as_i64).unwrap_or(0);
    let err_msg = data.get(7).and_then(GodotVariant::as_str).unwrap_or("");
    let err_descr = data.get(8).and_then(GodotVariant::as_str).unwrap_or("");
    let is_warn = data.get(9).and_then(GodotVariant::as_bool).unwrap_or(false);
    let message = if !err_descr.is_empty() {
        format!("{err_msg}: {err_descr}")
    } else {
        err_msg.to_string()
    };
    let stack = if !source_file.is_empty() {
        Some(format!("{source_file}:{source_line} in {source_func}"))
    } else {
        None
    };
    Some(LogEntry {
        seq,
        timestamp_ms: 0,
        level: if is_warn { LogLevel::Warn } else { LogLevel::Error },
        source: "godot".into(),
        message,
        stack,
    })
}

/// Update `PerfMetrics` from Godot `performance:profile_frame` or `servers:memory_usage`.
pub fn apply_perf_message(name: &str, data: &[GodotVariant], perf: &mut PerfMetrics) {
    match name {
        "performance:profile_frame" => {
            if let Some(fps) = data.first().and_then(GodotVariant::as_f64) {
                perf.fps = Some(fps as f32);
            }
            if let Some(ft) = data.get(1).and_then(GodotVariant::as_f64) {
                perf.frame_time_ms = Some((ft * 1000.0) as f32);
            }
            if let Some(draws) = data.get(2).and_then(GodotVariant::as_u64) {
                perf.draw_calls = Some(draws as u32);
            }
            if let Some(mem_bytes) = data.get(3).and_then(GodotVariant::as_u64) {
                perf.memory_mb = Some((mem_bytes as f64 / (1024.0 * 1024.0)) as f32);
            }
        }
        "servers:memory_usage" => {
            if let Some(bytes) = data.first().and_then(GodotVariant::as_u64) {
                perf.vram_mb = Some((bytes as f64 / (1024.0 * 1024.0)) as f32);
            }
        }
        _ => {}
    }
}

/// Map `DebugDrawMode` to Godot 4 `Viewport::DebugDraw` enum integer.
pub const fn debug_draw_to_godot_enum(mode: DebugDrawMode) -> i64 {
    match mode {
        DebugDrawMode::Normal => 0,
        DebugDrawMode::Unshaded => 1,
        DebugDrawMode::Lighting => 2,
        DebugDrawMode::Overdraw => 3,
        DebugDrawMode::Wireframe => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ordered_dialect_applies_godot_4_0_to_4_5_deltas() {
        let d40 = GodotDialect::for_version(GodotVersion::parse("4.0.3.stable").unwrap());
        let d41 = GodotDialect::for_version(GodotVersion::parse("4.1.4.stable").unwrap());
        let d43 = GodotDialect::for_version(GodotVersion::parse("4.3.stable").unwrap());
        let d45 = GodotDialect::for_version(GodotVersion::parse("4.5.1.stable").unwrap());

        assert_eq!(d40.envelope, EnvelopeFormat::V40Legacy);
        assert_eq!(d40.scene_tree_fields, 5);
        assert!(!d40.use_accesskit_ui);
        assert_eq!(d41.scene_tree_fields, 6);
        assert_eq!(d41.envelope, EnvelopeFormat::V40Legacy);
        assert_eq!(d43.envelope, EnvelopeFormat::V42Threaded);
        assert!(!d43.use_accesskit_ui);
        assert!(d45.use_accesskit_ui);
        assert_eq!(d45.accesskit_cli_args, Some(("--accessibility", "always")));
    }

    #[test]
    fn scene_tree_parser_handles_both_godot_4_0_five_field_and_4_2_six_field_layouts() {
        let tree_40 = vec![
            GodotVariant::Int(1),
            GodotVariant::String("Main".into()),
            GodotVariant::String("Node3D".into()),
            GodotVariant::Int(100),
            GodotVariant::String("res://scenes/Arena.tscn".into()),
            GodotVariant::Int(0),
            GodotVariant::String("PlayButton".into()),
            GodotVariant::String("Button".into()),
            GodotVariant::Int(101),
            GodotVariant::String(String::new()),
        ];
        let (scene, ents) = parse_scene_tree(&tree_40);
        assert_eq!(scene, "Arena");
        assert_eq!(ents.len(), 2);
        assert_eq!(ents[1].parent_id, Some(100));
        assert_eq!(synthesize_ui_from_scene_entities(&ents)[0].role, "button");

        let tree_42 = vec![
            GodotVariant::Int(0),
            GodotVariant::String("Hero".into()),
            GodotVariant::String("CharacterBody3D".into()),
            GodotVariant::Int(200),
            GodotVariant::String("res://Hero.tscn".into()),
            GodotVariant::Int(3),
        ];
        let (scene2, ents2) = parse_scene_tree(&tree_42);
        assert_eq!(scene2, "Hero");
        assert_eq!(ents2.len(), 1);
        assert_eq!(ents2[0].id, 200);
    }
}
