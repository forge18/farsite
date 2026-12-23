//! Pure JSON-to-snapshot normalization for CDP web-engine snapshots.

use farsite_game_proto::{
    AudioSnapshot, AudioSourceState, CameraState, Quat, Rect, Transform3D, UiNode, UiState, Vec3,
    WorldEntity,
};
use serde_json::Value;
use std::collections::BTreeMap;

#[derive(Default)]
pub struct CachedWebSnapshot {
    pub scene: String,
    pub version: Option<String>,
    pub renderer: Option<String>,
    pub viewport: Option<(u32, u32)>,
    pub camera: Option<CameraState>,
    pub entities: Vec<WorldEntity>,
    pub ui: Vec<UiNode>,
    pub fps: Option<f32>,
    pub paused: bool,
    pub time_scale: f32,
    pub tick: u64,
    pub audio: Option<AudioSnapshot>,
    pub extras: BTreeMap<String, Value>,
}

pub fn parse_web_snapshot(
    default_name: &str,
    val: &Value,
    next_tick: u64,
    prev_scale: f32,
) -> CachedWebSnapshot {
    let scene = val
        .get("scene")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(default_name)
        .to_string();
    let version = val.get("version").and_then(Value::as_str).map(ToString::to_string);
    let renderer = val.get("renderer").and_then(Value::as_str).map(ToString::to_string);
    let fps = val.get("fps").and_then(Value::as_f64).map(|f| f as f32);
    let paused = val.get("paused").and_then(Value::as_bool).unwrap_or(false);
    let time_scale = val
        .get("time_scale")
        .and_then(Value::as_f64)
        .map(|s| s as f32)
        .unwrap_or(prev_scale);
    let viewport = val.get("viewport").and_then(Value::as_array).and_then(|a| {
        let w = a.first()?.as_u64()? as u32;
        let h = a.get(1)?.as_u64()? as u32;
        (w > 0 && h > 0).then_some((w, h))
    });
    let camera = val.get("camera").and_then(Value::as_object).map(|c| CameraState {
        name: c.get("name").and_then(Value::as_str).unwrap_or("main").into(),
        transform: Transform3D {
            position: Vec3 {
                x: c.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                y: c.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                z: 0.0,
            },
            rotation: Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
            scale: Vec3 { x: 1.0, y: 1.0, z: 1.0 },
        },
        fov_deg: 60.0,
        orthographic: true,
        viewport: (
            c.get("w").and_then(Value::as_u64).unwrap_or(1280) as u32,
            c.get("h").and_then(Value::as_u64).unwrap_or(720) as u32,
        ),
    });

    let entities = parse_entities(&scene, val);
    let ui = parse_ui(val);
    let audio = parse_audio(default_name, val);
    let extras = val
        .get("extras")
        .and_then(Value::as_object)
        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default();

    CachedWebSnapshot {
        scene,
        version,
        renderer,
        viewport,
        camera,
        entities,
        ui,
        fps,
        paused,
        time_scale,
        tick: next_tick,
        audio,
        extras,
    }
}

fn parse_rect(arr: Option<&Value>) -> Option<Rect> {
    let r = arr?.as_array()?;
    Some(Rect {
        x: r.first()?.as_f64()? as f32,
        y: r.get(1)?.as_f64()? as f32,
        width: r.get(2)?.as_f64()? as f32,
        height: r.get(3)?.as_f64()? as f32,
    })
}

fn parse_entities(scene: &str, val: &Value) -> Vec<WorldEntity> {
    val.get("entities")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|e| {
                    let id = e.get("id")?.as_u64()?;
                    let name = e.get("name").and_then(Value::as_str).unwrap_or("Object").to_string();
                    let kind = e.get("kind").and_then(Value::as_str).unwrap_or("Entity").to_string();
                    let props: BTreeMap<String, Value> = e
                        .get("props")
                        .and_then(Value::as_object)
                        .map(|o| o.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                        .unwrap_or_default();
                    Some(WorldEntity {
                        id,
                        parent_id: None,
                        name: name.clone(),
                        kind,
                        path: format!("/{scene}/{name}"),
                        tags: Vec::new(),
                        components: vec!["Transform".into()],
                        active: e.get("active").and_then(Value::as_bool).unwrap_or(true),
                        transform: Transform3D {
                            position: Vec3 {
                                x: e.get("x").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                                y: e.get("y").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                                z: 0.0,
                            },
                            rotation: Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 },
                            scale: Vec3 {
                                x: e.get("sx").and_then(Value::as_f64).unwrap_or(1.0) as f32,
                                y: e.get("sy").and_then(Value::as_f64).unwrap_or(1.0) as f32,
                                z: 1.0,
                            },
                        },
                        screen_rect: parse_rect(e.get("rect")),
                        in_frustum: e.get("visible").and_then(Value::as_bool).unwrap_or(true),
                        distance_to_camera: None,
                        properties: props,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_ui(val: &Value) -> Vec<UiNode> {
    val.get("dom_ui")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|u| {
                    let id = u.get("id")?.as_u64()?;
                    let disabled = u.get("disabled").and_then(Value::as_bool).unwrap_or(false);
                    let focused = u.get("focused").and_then(Value::as_bool).unwrap_or(false);
                    let mut states = vec![UiState::Visible];
                    if !disabled {
                        states.push(UiState::Enabled);
                    }
                    if focused {
                        states.push(UiState::Focused);
                    }
                    Some(UiNode {
                        id,
                        parent_id: None,
                        role: u.get("role").and_then(Value::as_str).unwrap_or("button").into(),
                        name: u.get("name").and_then(Value::as_str).filter(|s| !s.is_empty()).map(ToString::to_string),
                        value: u.get("value").and_then(Value::as_str).map(ToString::to_string),
                        rect: parse_rect(u.get("rect")),
                        states,
                        actions: vec!["click".into(), "focus".into()],
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_audio(default_name: &str, val: &Value) -> Option<AudioSnapshot> {
    let a = val.get("audio")?.as_object()?;
    let muted = a.get("muted").and_then(Value::as_bool).unwrap_or(false);
    let active_sources: Vec<AudioSourceState> = a
        .get("active_sources")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|s| {
                    let name = s
                        .as_str()
                        .or_else(|| s.get("name").and_then(Value::as_str))
                        .filter(|v| !v.is_empty())?
                        .to_string();
                    Some(AudioSourceState {
                        name: name.clone(),
                        entity_id: None,
                        clip: Some(name),
                        playing: !muted,
                        volume: s.get("volume").and_then(Value::as_f64).map(|v| v as f32),
                        bus: s.get("bus").and_then(Value::as_str).map(ToString::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(AudioSnapshot {
        silent: muted || active_sources.is_empty(),
        muted,
        active_sources,
        source: Some(format!("{}.audio", default_name.to_ascii_lowercase())),
        ..AudioSnapshot::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_web_snapshot_audio_and_focused_ui_states() {
        let snap = parse_web_snapshot(
            "RPGMaker",
            &json!({
                "scene": "Scene_Title",
                "audio": { "muted": false, "active_sources": ["Theme1"] },
                "dom_ui": [{ "id": 20001, "role": "menuitem", "name": "New Game", "rect": [10, 20, 120, 36], "disabled": false, "focused": true }]
            }),
            5,
            1.0,
        );
        let audio = snap.audio.expect("audio parsed");
        assert!(!audio.muted && !audio.silent && audio.active_sources.len() == 1);
        assert_eq!(audio.active_sources[0].name, "Theme1");
        assert!(snap.ui[0].states.contains(&UiState::Focused));
    }
}
