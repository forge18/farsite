//! Godot 4.0–current `EngineDebugger` / `SceneDebugger` message protocol over TCP.
//!
//! Uses an ordered, additive/mutating [`GodotDialect`] table resolved once per session so
//! additions, replacements, and removals across Godot 4.0 → 4.6+ live in one place.

use crate::variant::{GodotVariant, VariantError, decode_variant, encode_packet};
use farsite_game_proto::{
    BufferKind, CameraState, DebugDrawMode, LogEntry, LogLevel, PerfMetrics, Rect, Transform3D,
    UiNode, UiState, Vec3, WorldEntity,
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
    pub const V4_4: Self = Self { major: 4, minor: 4, patch: 0 };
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
    /// Godot 4.4+ `DisplayServerEmbedded` (`--embedded --display-driver embedded` + `embed:event`).
    pub supports_embedded_input: bool,
    /// Godot 4.4+ `SceneDebugger` `scene:rq_screenshot` -> `game_view:get_screenshot`.
    pub supports_rq_screenshot: bool,
    /// Godot 4.4+ `SceneDebugger` `scene:speed_changed` (`Engine.time_scale`).
    pub supports_speed_changed: bool,
    /// Godot 4.4+ `SceneDebugger` `scene:suspend_changed` + `scene:next_frame` frame stepping.
    pub supports_suspend_step: bool,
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
            supports_embedded_input: false,
            supports_rq_screenshot: false,
            supports_speed_changed: false,
            supports_suspend_step: false,
        };

        // Godot 4.1+: SceneDebuggerTree adds a 6th `view_flags` field per node (replacement).
        if version >= GodotVersion::V4_1 {
            d.scene_tree_fields = 6;
        }
        // Godot 4.2+: Multi-threaded EngineDebugger switches to 3-element envelope (replacement).
        if version >= GodotVersion::V4_2 {
            d.envelope = EnvelopeFormat::V42Threaded;
        }
        // Godot 4.4+: Embedded game window debugger (`embed:event`), `scene:rq_screenshot`,
        // `scene:speed_changed` (`Engine.time_scale`), and `scene:suspend_changed`/`scene:next_frame`.
        if version >= GodotVersion::V4_4 {
            d.supports_embedded_input = true;
            d.supports_rq_screenshot = true;
            d.supports_speed_changed = true;
            d.supports_suspend_step = true;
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
    viewport: (u32, u32),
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
            viewport,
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
            let name = if role == "textbox" {
                Some(e.name.clone())
            } else {
                e.properties
                    .get("text")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
                    .or_else(|| Some(e.name.clone()))
            };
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
///
/// Real Godot 4 `Performance::Monitor` payloads carry 24+ floats in enum order:
/// - `0` = `TIME_FPS`
/// - `1` = `TIME_PROCESS` (seconds)
/// - `4` = `MEMORY_STATIC` (bytes)
/// - `13` = `RENDER_TOTAL_DRAW_CALLS_IN_FRAME`
/// - `14` = `RENDER_VIDEO_MEM_USED` (bytes)
/// - `23` = `AUDIO_OUTPUT_LATENCY` (seconds)
pub fn apply_perf_message(name: &str, data: &[GodotVariant], perf: &mut PerfMetrics) {
    match name {
        "performance:profile_frame" => {
            if let Some(fps) = data.first().and_then(GodotVariant::as_f64) {
                perf.fps = Some(fps as f32);
            }
            if let Some(ft) = data.get(1).and_then(GodotVariant::as_f64) {
                perf.frame_time_ms = Some((ft * 1000.0) as f32);
            }
            if data.len() >= 15 {
                if let Some(mem_bytes) = data.get(4).and_then(GodotVariant::as_f64) {
                    perf.memory_mb = Some((mem_bytes / (1024.0 * 1024.0)) as f32);
                }
                if let Some(draws) = data.get(13).and_then(GodotVariant::as_f64) {
                    perf.draw_calls = Some(draws.max(0.0).round() as u32);
                }
                if let Some(vram_bytes) = data.get(14).and_then(GodotVariant::as_f64) {
                    perf.vram_mb = Some((vram_bytes / (1024.0 * 1024.0)) as f32);
                }
            } else {
                if let Some(draws) = data.get(2).and_then(GodotVariant::as_u64) {
                    perf.draw_calls = Some(draws as u32);
                }
                if let Some(mem_bytes) = data.get(3).and_then(GodotVariant::as_u64) {
                    perf.memory_mb = Some((mem_bytes as f64 / (1024.0 * 1024.0)) as f32);
                }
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

/// Map `BufferKind` to a Godot 4 `Viewport::DebugDraw` mode for zero-injection buffer capture.
pub const fn debug_draw_for_buffer_kind(kind: BufferKind) -> Option<i64> {
    match kind {
        BufferKind::Color => Some(0),     // DEBUG_DRAW_DISABLED
        BufferKind::BaseColor => Some(1), // DEBUG_DRAW_UNSHADED
        BufferKind::Normals | BufferKind::GBuffer => Some(5), // DEBUG_DRAW_NORMAL_BUFFER
        BufferKind::Depth | BufferKind::Roughness | BufferKind::CustomDepth => None,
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

// Godot 4.4+ `core/input/input_event_codec.cpp` binary wire encoders for `embed:event`.
// Works in pure C++ inside `DisplayServerEmbedded` (GDScript, C#, GDExtension — zero OS TCC).
const INPUT_EVENT_TYPE_KEY: u8 = 0;
const INPUT_EVENT_TYPE_MOUSE_BUTTON: u8 = 1;
const INPUT_EVENT_TYPE_MOUSE_MOTION: u8 = 2;
const INPUT_EVENT_TYPE_JOY_MOTION: u8 = 3;
const INPUT_EVENT_TYPE_JOY_BUTTON: u8 = 4;

const BOOL_SHIFT_SHIFT: u8 = 1 << 0;
const BOOL_SHIFT_CTRL: u8 = 1 << 1;
const BOOL_SHIFT_ALT: u8 = 1 << 2;
const BOOL_SHIFT_META: u8 = 1 << 3;
const BOOL_SHIFT_PRESSED: u8 = 1 << 5;

/// Encode a Godot 4 `InputEventKey` (`encode_input_event_key`, 19 bytes).
pub fn encode_godot_key_event(
    keycode: u32,
    unicode: u32,
    pressed: bool,
    mods: (bool, bool, bool, bool),
) -> Vec<u8> {
    let mut bools = 0u8;
    if mods.0 {
        bools |= BOOL_SHIFT_SHIFT;
    }
    if mods.1 {
        bools |= BOOL_SHIFT_CTRL;
    }
    if mods.2 {
        bools |= BOOL_SHIFT_ALT;
    }
    if mods.3 {
        bools |= BOOL_SHIFT_META;
    }
    if pressed {
        bools |= BOOL_SHIFT_PRESSED;
    }
    let mut out = Vec::with_capacity(19);
    out.push(INPUT_EVENT_TYPE_KEY);
    out.push(bools);
    out.extend_from_slice(&keycode.to_le_bytes()); // keycode
    out.extend_from_slice(&keycode.to_le_bytes()); // physical_keycode
    out.extend_from_slice(&keycode.to_le_bytes()); // key_label
    out.extend_from_slice(&unicode.to_le_bytes()); // unicode
    out.push(0); // KeyLocation::UNSPECIFIED
    out
}

/// Encode a Godot 4 `InputEventMouseButton` (`encode_input_event_mouse_button`, 12 bytes).
pub fn encode_godot_mouse_button_event(
    button_index: u8,
    x: f32,
    y: f32,
    pressed: bool,
    button_mask: u8,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.push(INPUT_EVENT_TYPE_MOUSE_BUTTON);
    out.push(if pressed { BOOL_SHIFT_PRESSED } else { 0 });
    out.push(button_index);
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out.push(button_mask);
    out
}

/// Encode a Godot 4 `InputEventMouseMotion` (`encode_input_event_mouse_motion`, 31 bytes).
pub fn encode_godot_mouse_motion_event(
    x: f32,
    y: f32,
    rel_x: f32,
    rel_y: f32,
    button_mask: u8,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(31);
    out.push(INPUT_EVENT_TYPE_MOUSE_MOTION);
    out.push(0); // modifiers
    out.extend_from_slice(&x.to_le_bytes());
    out.extend_from_slice(&y.to_le_bytes());
    out.extend_from_slice(&0.0f32.to_le_bytes()); // pressure
    out.extend_from_slice(&0.0f32.to_le_bytes()); // tilt.x
    out.extend_from_slice(&0.0f32.to_le_bytes()); // tilt.y
    out.extend_from_slice(&rel_x.to_le_bytes());
    out.extend_from_slice(&rel_y.to_le_bytes());
    out.push(button_mask);
    out
}

/// Encode a Godot 4 `InputEventJoypadButton` (`encode_input_event_joypad_button`, 11 bytes).
pub fn encode_godot_joy_button_event(device: u64, button_index: u8, pressed: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(11);
    out.push(INPUT_EVENT_TYPE_JOY_BUTTON);
    out.push(if pressed { BOOL_SHIFT_PRESSED } else { 0 });
    out.extend_from_slice(&device.to_le_bytes());
    out.push(button_index);
    out
}

/// Encode a Godot 4 `InputEventJoypadMotion` (`encode_input_event_joypad_motion`, 14 bytes).
pub fn encode_godot_joy_motion_event(device: u64, axis: u8, value: f32) -> Vec<u8> {
    let mut out = Vec::with_capacity(14);
    out.push(INPUT_EVENT_TYPE_JOY_MOTION);
    out.extend_from_slice(&device.to_le_bytes());
    out.push(axis);
    out.extend_from_slice(&value.to_le_bytes());
    out
}

/// Map a normalized key name to Godot 4 `(Key enum u32, unicode char32_t)`.
pub fn godot_keycode(raw: &str) -> Option<(u32, u32)> {
    let trimmed = if raw == " " { " " } else { raw.trim() };
    if trimmed.chars().count() == 1 {
        let ch = trimmed.chars().next()?;
        if ch.is_ascii_alphabetic() {
            let upper = ch.to_ascii_uppercase() as u32;
            return Some((upper, ch as u32));
        }
        if ch.is_ascii_graphic() || ch == ' ' {
            return Some((ch as u32, ch as u32));
        }
    }
    const KEY_SPECIAL: u32 = 1 << 22; // Godot 4 `Key::SPECIAL = 0x400000`
    match trimmed.to_ascii_lowercase().as_str() {
        "space" => Some((32, 32)),
        "minus" | "hyphen" => Some((b'-' as u32, b'-' as u32)),
        "equal" | "equals" => Some((b'=' as u32, b'=' as u32)),
        "plus" => Some((b'+' as u32, b'+' as u32)),
        "comma" => Some((b',' as u32, b',' as u32)),
        "period" | "dot" => Some((b'.' as u32, b'.' as u32)),
        "slash" => Some((b'/' as u32, b'/' as u32)),
        "backslash" => Some((b'\\' as u32, b'\\' as u32)),
        "semicolon" => Some((b';' as u32, b';' as u32)),
        "apostrophe" | "quote" => Some((b'\'' as u32, b'\'' as u32)),
        "grave" | "backtick" | "tilde" => Some((b'`' as u32, b'`' as u32)),
        "bracketleft" | "lbracket" => Some((b'[' as u32, b'[' as u32)),
        "bracketright" | "rbracket" => Some((b']' as u32, b']' as u32)),
        "escape" | "esc" => Some((KEY_SPECIAL | 0x01, 0)),
        "tab" => Some((KEY_SPECIAL | 0x02, 0)),
        "backspace" | "bksp" => Some((KEY_SPECIAL | 0x04, 0)),
        "enter" | "return" => Some((KEY_SPECIAL | 0x05, 0)),
        "kp_enter" | "kpenter" | "numpad_enter" => Some((KEY_SPECIAL | 0x06, 0)),
        "insert" => Some((KEY_SPECIAL | 0x07, 0)),
        "delete" | "del" => Some((KEY_SPECIAL | 0x08, 0)),
        "home" => Some((KEY_SPECIAL | 0x0d, 0)),
        "end" => Some((KEY_SPECIAL | 0x0e, 0)),
        "left" | "arrowleft" => Some((KEY_SPECIAL | 0x0f, 0)),
        "up" | "arrowup" => Some((KEY_SPECIAL | 0x10, 0)),
        "right" | "arrowright" => Some((KEY_SPECIAL | 0x11, 0)),
        "down" | "arrowdown" => Some((KEY_SPECIAL | 0x12, 0)),
        "pageup" | "pgup" => Some((KEY_SPECIAL | 0x13, 0)),
        "pagedown" | "pgdn" => Some((KEY_SPECIAL | 0x14, 0)),
        "shift" | "lshift" | "rshift" => Some((KEY_SPECIAL | 0x15, 0)),
        "ctrl" | "control" | "lctrl" | "rctrl" => Some((KEY_SPECIAL | 0x16, 0)),
        "meta" | "cmd" | "command" | "super" => Some((KEY_SPECIAL | 0x17, 0)),
        "alt" | "option" | "lalt" | "ralt" => Some((KEY_SPECIAL | 0x18, 0)),
        "f1" => Some((KEY_SPECIAL | 0x20, 0)),
        "f2" => Some((KEY_SPECIAL | 0x21, 0)),
        "f3" => Some((KEY_SPECIAL | 0x22, 0)),
        "f4" => Some((KEY_SPECIAL | 0x23, 0)),
        "f5" => Some((KEY_SPECIAL | 0x24, 0)),
        "f6" => Some((KEY_SPECIAL | 0x25, 0)),
        "f7" => Some((KEY_SPECIAL | 0x26, 0)),
        "f8" => Some((KEY_SPECIAL | 0x27, 0)),
        "f9" => Some((KEY_SPECIAL | 0x28, 0)),
        "f10" => Some((KEY_SPECIAL | 0x29, 0)),
        "f11" => Some((KEY_SPECIAL | 0x2a, 0)),
        "f12" => Some((KEY_SPECIAL | 0x2b, 0)),
        "kp_multiply" => Some((KEY_SPECIAL | 0x81, b'*' as u32)),
        "kp_divide" => Some((KEY_SPECIAL | 0x82, b'/' as u32)),
        "kp_subtract" => Some((KEY_SPECIAL | 0x83, b'-' as u32)),
        "kp_period" => Some((KEY_SPECIAL | 0x84, b'.' as u32)),
        "kp_add" => Some((KEY_SPECIAL | 0x85, b'+' as u32)),
        "kp_0" | "kp0" | "numpad0" => Some((KEY_SPECIAL | 0x86, b'0' as u32)),
        "kp_1" | "numpad1" => Some((KEY_SPECIAL | 0x87, b'1' as u32)),
        "kp_2" | "numpad2" => Some((KEY_SPECIAL | 0x88, b'2' as u32)),
        "kp_3" | "numpad3" => Some((KEY_SPECIAL | 0x89, b'3' as u32)),
        "kp_4" | "numpad4" => Some((KEY_SPECIAL | 0x8a, b'4' as u32)),
        "kp_5" | "numpad5" => Some((KEY_SPECIAL | 0x8b, b'5' as u32)),
        "kp_6" | "numpad6" => Some((KEY_SPECIAL | 0x8c, b'6' as u32)),
        "kp_7" | "numpad7" => Some((KEY_SPECIAL | 0x8d, b'7' as u32)),
        "kp_8" | "numpad8" => Some((KEY_SPECIAL | 0x8e, b'8' as u32)),
        "kp_9" | "numpad9" => Some((KEY_SPECIAL | 0x8f, b'9' as u32)),
        _ => None,
    }
}

/// Map a gamepad button name to Godot 4 `JoyButton` enum ID.
pub fn godot_joy_button(raw: &str) -> Option<u8> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "a" | "south" | "cross" => Some(0),
        "b" | "east" | "circle" => Some(1),
        "x" | "west" | "square" => Some(2),
        "y" | "north" | "triangle" => Some(3),
        "back" | "select" | "view" | "share" => Some(4),
        "guide" | "home" => Some(5),
        "start" | "menu" | "options" => Some(6),
        "ls" | "l3" | "leftstick" | "left_stick" => Some(7),
        "rs" | "r3" | "rightstick" | "right_stick" => Some(8),
        "lb" | "l1" | "leftshoulder" | "left_bumper" => Some(9),
        "rb" | "r1" | "rightshoulder" | "right_bumper" => Some(10),
        "dpad_up" | "up" => Some(11),
        "dpad_down" | "down" => Some(12),
        "dpad_left" | "left" => Some(13),
        "dpad_right" | "right" => Some(14),
        _ => None,
    }
}

/// Map a gamepad axis name to Godot 4 `JoyAxis` enum ID.
pub fn godot_joy_axis(raw: &str) -> Option<u8> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "lx" | "left_x" | "leftx" | "left_stick_x" => Some(0),
        "ly" | "left_y" | "lefty" | "left_stick_y" => Some(1),
        "rx" | "right_x" | "rightx" | "right_stick_x" => Some(2),
        "ry" | "right_y" | "righty" | "right_stick_y" => Some(3),
        "lt" | "l2" | "left_trigger" | "lefttrigger" => Some(4),
        "rt" | "r2" | "right_trigger" | "righttrigger" => Some(5),
        _ => None,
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

    #[test]
    fn godot_perf_monitor_indices_keycode_and_suspend_step_dialect_are_accurate() {
        let d43 = GodotDialect::for_version(GodotVersion::parse("4.3.stable").unwrap());
        let d44 = GodotDialect::for_version(GodotVersion::parse("4.4.stable").unwrap());
        assert!(!d43.supports_suspend_step);
        assert!(d44.supports_suspend_step);

        let mut monitors = vec![GodotVariant::Float(0.0); 24];
        monitors[0] = GodotVariant::Float(60.0);
        monitors[1] = GodotVariant::Float(0.0165);
        monitors[4] = GodotVariant::Float(128.0 * 1024.0 * 1024.0);
        monitors[13] = GodotVariant::Int(19);
        monitors[14] = GodotVariant::Float(64.0 * 1024.0 * 1024.0);
        let mut perf = PerfMetrics::default();
        apply_perf_message("performance:profile_frame", &monitors, &mut perf);
        assert!((perf.fps.unwrap_or(0.0) - 60.0).abs() < 0.01);
        assert!((perf.frame_time_ms.unwrap_or(0.0) - 16.5).abs() < 0.01);
        assert!((perf.memory_mb.unwrap_or(0.0) - 128.0).abs() < 0.1);
        assert_eq!(perf.draw_calls, Some(19));
        assert!((perf.vram_mb.unwrap_or(0.0) - 64.0).abs() < 0.1);

        // Punctuation & numpad keycode coverage
        assert_eq!(godot_keycode("-").map(|k| k.0), Some(0x2d));
        assert_eq!(godot_keycode("=").map(|k| k.0), Some(0x3d));
        assert_eq!(godot_keycode("[").map(|k| k.0), Some(0x5b));
        assert_eq!(godot_keycode("kp0").map(|k| k.0), Some(0x0040_0086));
        assert_eq!(godot_keycode("kp_0").map(|k| k.0), Some(0x0040_0086));
        assert_eq!(godot_keycode("kpenter").map(|k| k.0), Some(0x0040_0006));
    }
}
