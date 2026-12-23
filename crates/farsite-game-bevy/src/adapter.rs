//! [`BevyAdapter`] implementing [`EngineAdapter`] for `--framework bevy`.
//!
//! Connects to Bevy's official HTTP JSON-RPC **Bevy Remote Protocol (BRP)** (`bevy_remote`) when
//! enabled, and composes [`FrameworkAdapter`] for process lifecycle, Bevy `tracing` log capture,
//! `RUST_BACKTRACE=1`, AccessKit (`bevy_a11y`) UI fallback, and stock Bevy binary support.

use crate::brp::{BrpClient, parse_loopback_brp_url};
use farsite_game_adapter::{
    AdapterDispatch, AdapterFuture, AdapterResult, BufferCapture, EngineAdapter, RaycastHit,
};
use farsite_game_frameworks::{FrameworkAdapter, HostInspector};
use farsite_game_proto::{
    BufferKind, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState, DebugDrawMode,
    DiagnosticCode, FrameworkSpec, GameDiagnostic, GameEngineKind, LaunchConfig, LogEntry, Quat,
    Rect, TargetInfo, Transform3D, UiNode, UiState, Vec3, WorldEntity,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

const DEFAULT_BRP_URL: &str = "http://127.0.0.1:15702";

const COMP_NAME_016: &str = "bevy_ecs::name::Name";
const COMP_NAME_015: &str = "bevy_core::name::Name";
const COMP_TRANSFORM: &str = "bevy_transform::components::transform::Transform";
const COMP_GLOBAL_TRANSFORM: &str = "bevy_transform::components::global_transform::GlobalTransform";
const COMP_CAMERA_015: &str = "bevy_render::camera::camera::Camera";
const COMP_CAMERA_017: &str = "bevy_camera::camera::Camera";
const COMP_UI_NODE: &str = "bevy_ui::ui_node::Node";
const COMP_UI_BUTTON: &str = "bevy_ui::widget::button::Button";
const COMP_UI_TEXT: &str = "bevy_ui::widget::text::Text";
const COMP_UI_COMPUTED: &str = "bevy_ui::ui_node::ComputedNode";
const COMP_UI_INTERACTION: &str = "bevy_ui::Interaction";

/// Framework adapter for Bevy (`--framework bevy --ui bevy-ui|egui|imgui|custom --language rust`).
pub struct BevyAdapter {
    spec: FrameworkSpec,
    inner: FrameworkAdapter,
    brp: Option<BrpClient>,
    brp_probe_url: Option<String>,
    cached_entities: Vec<WorldEntity>,
    cached_ui: Vec<UiNode>,
    cached_camera: Option<CameraState>,
    brp_target: Option<TargetInfo>,
}

impl BevyAdapter {
    pub fn new(spec: FrameworkSpec) -> Self {
        Self {
            spec,
            inner: FrameworkAdapter::new(spec),
            brp: None,
            brp_probe_url: Some(
                std::env::var("FARSITE_BEVY_BRP_URL").unwrap_or_else(|_| DEFAULT_BRP_URL.into()),
            ),
            cached_entities: Vec::new(),
            cached_ui: Vec::new(),
            cached_camera: None,
            brp_target: None,
        }
    }

    pub fn with_host(spec: FrameworkSpec, host: Arc<dyn HostInspector>) -> Self {
        Self {
            spec,
            inner: FrameworkAdapter::with_host(spec, host),
            brp: None,
            brp_probe_url: None,
            cached_entities: Vec::new(),
            cached_ui: Vec::new(),
            cached_camera: None,
            brp_target: None,
        }
    }

    pub fn with_brp_probe_url(mut self, url: Option<String>) -> Self {
        self.brp_probe_url = url;
        self
    }

    async fn try_connect_brp(&mut self, raw_url: &str) -> Result<String, String> {
        let ep = parse_loopback_brp_url(raw_url)?;
        let url = ep.display_url();
        let client = BrpClient::new(ep);
        // Probe with a lightweight empty query (works on Bevy 0.15, 0.16, and 0.17+).
        let _ = client
            .call(
                "bevy/query",
                json!({ "data": { "option": [COMP_NAME_016, COMP_NAME_015] } }),
            )
            .await?;
        self.brp = Some(client);
        Ok(url)
    }

    async fn refresh_brp_world(&mut self) -> Result<(), String> {
        let Some(ref client) = self.brp else {
            return Ok(());
        };
        let rows = client
            .call(
                "bevy/query",
                json!({
                    "data": {
                        "option": [
                            COMP_NAME_016,
                            COMP_NAME_015,
                            COMP_TRANSFORM,
                            COMP_GLOBAL_TRANSFORM,
                            COMP_CAMERA_015,
                            COMP_CAMERA_017,
                            COMP_UI_NODE,
                            COMP_UI_BUTTON,
                            COMP_UI_TEXT,
                            COMP_UI_COMPUTED,
                            COMP_UI_INTERACTION,
                        ]
                    }
                }),
            )
            .await?;
        let (entities, camera, ui) = normalize_brp_query_rows(&rows, self.inner.observed_viewport());
        self.cached_entities = entities;
        self.cached_camera = camera;
        self.cached_ui = ui;
        Ok(())
    }

    fn brp_hint(&self, op: &str, fallback: &str) -> String {
        format!(
            "{op} requires Bevy Remote Protocol (`RemotePlugin::default()`) or the Rust Language SDK (`farsite-game sdk install --language rust`). Fallback: {fallback}"
        )
    }
}

impl EngineAdapter for BevyAdapter {
    fn engine_kind(&self) -> GameEngineKind {
        GameEngineKind::External
    }

    fn framework_spec(&self) -> Option<FrameworkSpec> {
        Some(self.spec)
    }

    fn active_pid(&self) -> Option<u32> {
        self.inner.active_pid()
    }

    fn observed_viewport(&self) -> Option<(u32, u32)> {
        self.cached_camera
            .as_ref()
            .map(|c| c.viewport)
            .or_else(|| self.inner.observed_viewport())
    }

    fn runtime_metadata(&self) -> Option<Value> {
        let mut base = self.inner.runtime_metadata().unwrap_or_else(|| json!({}));
        if let Some(ref client) = self.brp
            && let Some(obj) = base.as_object_mut()
        {
            obj.insert("brp_endpoint".into(), json!(client.endpoint().display_url()));
            obj.insert("brp_connected".into(), json!(true));
        }
        (!base.as_object().is_some_and(|o| o.is_empty())).then_some(base)
    }

    fn capabilities(&self) -> CapabilitySet {
        let mut caps = self.inner.capabilities();
        if self.brp.is_some() {
            caps.scene = CapabilitySource::EngineNative;
            caps.invoke = true;
            if !self.cached_ui.is_empty() {
                caps.ui = CapabilitySource::EngineNative;
            }
        }
        caps
    }

    fn targets(&mut self) -> AdapterFuture<'_, Result<Vec<TargetInfo>, GameDiagnostic>> {
        Box::pin(async move {
            let mut out = self.inner.targets().await?;
            if let Some(ref t) = self.brp_target
                && !out.iter().any(|existing| existing.id == t.id)
            {
                out.insert(0, t.clone());
            }
            Ok(out)
        })
    }

    fn launch(
        &mut self,
        config: LaunchConfig,
    ) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        Box::pin(async move {
            self.brp = None;
            self.brp_target = None;
            self.cached_entities.clear();
            self.cached_ui.clear();
            self.cached_camera = None;
            let info = self.inner.launch(config).await?;
            if let Some(url) = self.brp_probe_url.clone()
                && self.try_connect_brp(&url).await.is_ok()
            {
                let _ = self.refresh_brp_world().await;
            }
            Ok(info)
        })
    }

    fn attach(&mut self, target: &str) -> AdapterFuture<'_, Result<TargetInfo, GameDiagnostic>> {
        let raw = target.trim().to_string();
        Box::pin(async move {
            self.brp = None;
            self.brp_target = None;
            self.cached_entities.clear();
            self.cached_ui.clear();
            self.cached_camera = None;

            if raw.starts_with("http://") || raw.starts_with("brp://") {
                let url = self.try_connect_brp(&raw).await.map_err(|msg| {
                    diag(DiagnosticCode::EngineError, msg)
                })?;
                let _ = self.refresh_brp_world().await;
                let info = TargetInfo {
                    id: format!("bevy-brp:{url}"),
                    engine: GameEngineKind::External,
                    title: format!("Bevy BRP ({url})"),
                    pid: None,
                    endpoint: Some(url),
                };
                self.brp_target = Some(info.clone());
                return Ok(info);
            }

            let info = self.inner.attach(&raw).await?;
            if let Some(url) = self.brp_probe_url.clone()
                && self.try_connect_brp(&url).await.is_ok()
            {
                let _ = self.refresh_brp_world().await;
            }
            Ok(info)
        })
    }

    fn detach(&mut self) -> AdapterFuture<'_, Result<(), GameDiagnostic>> {
        Box::pin(async move {
            self.brp = None;
            self.brp_target = None;
            self.cached_entities.clear();
            self.cached_ui.clear();
            self.cached_camera = None;
            self.inner.detach().await
        })
    }

    fn sync_snapshot(&mut self) -> AdapterFuture<'_, AdapterResult<()>> {
        Box::pin(async move {
            let _ = self.inner.sync_snapshot().await?;
            if self.brp.is_some()
                && let Err(e) = self.refresh_brp_world().await
            {
                return Err(GameDiagnostic {
                    code: DiagnosticCode::EngineError,
                    message: e,
                    target: None,
                });
            }
            Ok(AdapterDispatch::Handled(()))
        })
    }

    fn scene_name(&mut self) -> AdapterFuture<'_, AdapterResult<(String, u64)>> {
        if self.brp.is_some() && self.brp_target.is_some() {
            return Box::pin(async { Ok(AdapterDispatch::Handled(("BevyWorld".into(), 1))) });
        }
        self.inner.scene_name()
    }

    fn scene_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<WorldEntity>>> {
        if self.brp.is_some() {
            let entities = self.cached_entities.clone();
            return Box::pin(async move { Ok(AdapterDispatch::Handled(entities)) });
        }
        let msg = self.brp_hint("scene_tree", "Use `farsite-game shot`, `filmstrip`, or `probe --pixel`.");
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn camera(&mut self) -> AdapterFuture<'_, AdapterResult<Option<CameraState>>> {
        if self.brp.is_some() {
            let cam = self.cached_camera.clone();
            return Box::pin(async move { Ok(AdapterDispatch::Handled(cam)) });
        }
        let msg = self.brp_hint("camera", "Use `farsite-game shot` or `probe --pixel`.");
        Box::pin(async move { Ok(AdapterDispatch::Unsupported(msg)) })
    }

    fn raycast(&mut self, x: f32, y: f32) -> AdapterFuture<'_, AdapterResult<Vec<RaycastHit>>> {
        self.inner.raycast(x, y)
    }

    fn get_props(
        &mut self,
        entity_id: u64,
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<String, Value>>> {
        Box::pin(async move {
            let Some(ref client) = self.brp else {
                return self.inner.get_props(entity_id).await;
            };
            let comps = client
                .call("bevy/list", json!({ "entity": entity_id }))
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            let Some(names) = comps.as_array() else {
                return Ok(AdapterDispatch::Handled(BTreeMap::new()));
            };
            if names.is_empty() {
                return Ok(AdapterDispatch::Handled(BTreeMap::new()));
            }
            let raw = client
                .call("bevy/get", json!({ "entity": entity_id, "components": names }))
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            let map = extract_brp_components(&raw);
            Ok(AdapterDispatch::Handled(map))
        })
    }

    fn set_prop(
        &mut self,
        entity_id: u64,
        key: &str,
        value: Value,
    ) -> AdapterFuture<'_, AdapterResult<()>> {
        let key_owned = key.to_string();
        Box::pin(async move {
            let Some(ref client) = self.brp else {
                return self.inner.set_prop(entity_id, &key_owned, value).await;
            };
            // Support `ComponentPath.field.sub` directly via Bevy 0.16+ `bevy/mutate_component`.
            if let Some((comp, field_path)) = key_owned.split_once('.') {
                let path = format!(".{field_path}");
                client
                    .call(
                        "bevy/mutate_component",
                        json!({
                            "entity": entity_id,
                            "component": comp,
                            "path": path,
                            "value": value,
                        }),
                    )
                    .await
                    .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
                return Ok(AdapterDispatch::Handled(()));
            }
            let mut comps = serde_json::Map::new();
            comps.insert(key_owned.clone(), value.clone());
            match client
                .call("bevy/insert", json!({ "entity": entity_id, "components": comps }))
                .await
            {
                Ok(_) => Ok(AdapterDispatch::Handled(())),
                Err(insert_err) => {
                    // Bevy 0.16 `bevy/insert` rejects components without `ReflectFromReflect`
                    // (e.g. `Transform`) with `DynamicStruct`; fall back to `bevy/mutate_component`.
                    let mut_res = client
                        .call(
                            "bevy/mutate_component",
                            json!({
                                "entity": entity_id,
                                "component": key_owned,
                                "path": "",
                                "value": value,
                            }),
                        )
                        .await;
                    match mut_res {
                        Ok(_) => Ok(AdapterDispatch::Handled(())),
                        Err(_) => Err(diag(DiagnosticCode::EngineError, insert_err)),
                    }
                }
            }
        })
    }

    fn watch_props(
        &mut self,
        entity_ids: &[u64],
    ) -> AdapterFuture<'_, AdapterResult<BTreeMap<u64, BTreeMap<String, Value>>>> {
        let ids = entity_ids.to_vec();
        Box::pin(async move {
            if self.brp.is_none() {
                return self.inner.watch_props(&ids).await;
            }
            let mut out = BTreeMap::new();
            for eid in ids {
                if let AdapterDispatch::Handled(props) = self.get_props(eid).await? {
                    out.insert(eid, props);
                }
            }
            Ok(AdapterDispatch::Handled(out))
        })
    }

    fn ui_tree(&mut self) -> AdapterFuture<'_, AdapterResult<Vec<UiNode>>> {
        if self.brp.is_some() && !self.cached_ui.is_empty() {
            let ui = self.cached_ui.clone();
            return Box::pin(async move { Ok(AdapterDispatch::Handled(ui)) });
        }
        self.inner.ui_tree()
    }

    fn invoke(
        &mut self,
        target: &str,
        method: &str,
        args: &[Value],
    ) -> AdapterFuture<'_, AdapterResult<Value>> {
        let target_owned = target.trim().to_string();
        let method_owned = method.trim().to_string();
        let args_owned = args.to_vec();
        Box::pin(async move {
            let Some(ref client) = self.brp else {
                return self.inner.invoke(&target_owned, &method_owned, &args_owned).await;
            };
            let brp_method = if method_owned.contains('/') || target_owned.is_empty() || target_owned == "world" {
                method_owned
            } else {
                format!("{target_owned}/{method_owned}")
            };
            let params = match args_owned.as_slice() {
                [] => json!({}),
                [single] if single.is_object() => single.clone(),
                many => json!(many),
            };
            let res = client
                .call(&brp_method, params)
                .await
                .map_err(|m| diag(DiagnosticCode::EngineError, m))?;
            Ok(AdapterDispatch::Handled(res))
        })
    }

    fn capture_buffers(
        &mut self,
        kinds: &[BufferKind],
    ) -> AdapterFuture<'_, AdapterResult<Vec<BufferCapture>>> {
        self.inner.capture_buffers(kinds)
    }

    fn set_debug_draw(&mut self, mode: DebugDrawMode) -> AdapterFuture<'_, AdapterResult<()>> {
        self.inner.set_debug_draw(mode)
    }

    fn clock_op(&mut self, op: &ClockOp) -> AdapterFuture<'_, AdapterResult<ClockState>> {
        self.inner.clock_op(op)
    }

    fn drain_logs(&mut self, since_seq: u64) -> AdapterFuture<'_, AdapterResult<Vec<LogEntry>>> {
        self.inner.drain_logs(since_seq)
    }

    fn audio_set_muted(&mut self, muted: bool) -> AdapterFuture<'_, AdapterResult<()>> {
        self.inner.audio_set_muted(muted)
    }

    fn scene_load(&mut self, path: &str) -> AdapterFuture<'_, AdapterResult<()>> {
        self.inner.scene_load(path)
    }

    fn console_command(&mut self, command: &str) -> AdapterFuture<'_, AdapterResult<Value>> {
        self.inner.console_command(command)
    }
}

pub(crate) fn normalize_brp_query_rows(
    rows: &Value,
    viewport_hint: Option<(u32, u32)>,
) -> (Vec<WorldEntity>, Option<CameraState>, Vec<UiNode>) {
    let mut entities = Vec::new();
    let mut ui_nodes = Vec::new();
    let mut camera = None;
    let Some(arr) = rows.as_array() else {
        return (entities, camera, ui_nodes);
    };
    for row in arr {
        let Some(eid) = row.get("entity").and_then(Value::as_u64) else {
            continue;
        };
        let comps = row.get("components").and_then(Value::as_object);
        let name = comps
            .and_then(|c| c.get(COMP_NAME_016).or_else(|| c.get(COMP_NAME_015)))
            .and_then(|v| v.as_str().or_else(|| v.get("name").and_then(Value::as_str)))
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("entity-{eid}"));

        let transform = comps
            .and_then(|c| c.get(COMP_TRANSFORM))
            .map(parse_bevy_transform)
            .unwrap_or_default();

        let is_camera = comps.is_some_and(|c| {
            c.get(COMP_CAMERA_015).is_some_and(|v| !v.is_null())
                || c.get(COMP_CAMERA_017).is_some_and(|v| !v.is_null())
        });
        if is_camera && camera.is_none() {
            camera = Some(CameraState {
                name: name.clone(),
                transform,
                fov_deg: 60.0,
                orthographic: false,
                viewport: viewport_hint.unwrap_or((1280, 720)),
            });
        }

        let is_ui = comps.is_some_and(|c| {
            c.get(COMP_UI_NODE).is_some_and(|v| !v.is_null())
                || c.get(COMP_UI_BUTTON).is_some_and(|v| !v.is_null())
                || c.get(COMP_UI_TEXT).is_some_and(|v| !v.is_null())
        });
        if is_ui {
            let is_button = comps.is_some_and(|c| c.get(COMP_UI_BUTTON).is_some_and(|v| !v.is_null()));
            let text_val = comps
                .and_then(|c| c.get(COMP_UI_TEXT))
                .and_then(|v| v.as_str().or_else(|| v.get("0").and_then(Value::as_str)))
                .map(ToString::to_string);
            let rect = comps.and_then(|c| parse_bevy_ui_rect(c.get(COMP_UI_COMPUTED), c.get(COMP_GLOBAL_TRANSFORM).or_else(|| c.get(COMP_TRANSFORM))));
            let hovered_or_pressed = comps
                .and_then(|c| c.get(COMP_UI_INTERACTION))
                .and_then(Value::as_str)
                .is_some_and(|s| s == "Hovered" || s == "Pressed");
            let mut states = vec![UiState::Visible, UiState::Enabled];
            if hovered_or_pressed {
                states.push(UiState::Focused);
            }
            ui_nodes.push(UiNode {
                id: eid,
                parent_id: None,
                role: if is_button { "button" } else if text_val.is_some() { "label" } else { "panel" }.into(),
                name: text_val.clone().or_else(|| (!name.starts_with("entity-")).then(|| name.clone())),
                value: text_val,
                rect,
                states,
                actions: if is_button { vec!["click".into(), "focus".into()] } else { vec!["focus".into()] },
            });
        }

        let comp_names: Vec<String> = comps
            .map(|c| {
                c.iter()
                    .filter(|(_, v)| !v.is_null())
                    .map(|(k, _)| k.clone())
                    .collect()
            })
            .unwrap_or_default();
        let kind = if is_camera { "Camera" } else if is_ui { "UiNode" } else { "BevyEntity" };

        entities.push(WorldEntity {
            id: eid,
            parent_id: None,
            name: name.clone(),
            kind: kind.into(),
            path: format!("/{name}"),
            tags: Vec::new(),
            components: comp_names,
            active: true,
            transform,
            screen_rect: None,
            in_frustum: true,
            distance_to_camera: None,
            properties: BTreeMap::new(),
        });
    }
    (entities, camera, ui_nodes)
}

fn parse_bevy_ui_rect(computed: Option<&Value>, transform: Option<&Value>) -> Option<Rect> {
    let size = computed?.get("size")?.as_array()?;
    if size.len() < 2 {
        return None;
    }
    let w = size[0].as_f64()? as f32;
    let h = size[1].as_f64()? as f32;
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let pos = transform
        .and_then(|t| parse_vec3(t.get("translation")).or_else(|| t.as_array().and_then(|a| (a.len() >= 12).then(|| Vec3 { x: a[9].as_f64().unwrap_or(0.0) as f32, y: a[10].as_f64().unwrap_or(0.0) as f32, z: 0.0 }))))
        .unwrap_or(Vec3 { x: w * 0.5, y: h * 0.5, z: 0.0 });
    Some(Rect { x: pos.x - w * 0.5, y: pos.y - h * 0.5, width: w, height: h })
}

fn parse_bevy_transform(val: &Value) -> Transform3D {
    let pos = parse_vec3(val.get("translation")).unwrap_or(Vec3 { x: 0.0, y: 0.0, z: 0.0 });
    let scale = parse_vec3(val.get("scale")).unwrap_or(Vec3 { x: 1.0, y: 1.0, z: 1.0 });
    let rot = val
        .get("rotation")
        .and_then(Value::as_array)
        .filter(|a| a.len() >= 4)
        .map(|a| Quat {
            x: a[0].as_f64().unwrap_or(0.0) as f32,
            y: a[1].as_f64().unwrap_or(0.0) as f32,
            z: a[2].as_f64().unwrap_or(0.0) as f32,
            w: a[3].as_f64().unwrap_or(1.0) as f32,
        })
        .unwrap_or(Quat { x: 0.0, y: 0.0, z: 0.0, w: 1.0 });
    Transform3D {
        position: pos,
        rotation: rot,
        scale,
    }
}

fn parse_vec3(val: Option<&Value>) -> Option<Vec3> {
    let arr = val?.as_array()?;
    if arr.len() < 3 {
        return None;
    }
    Some(Vec3 {
        x: arr[0].as_f64()? as f32,
        y: arr[1].as_f64()? as f32,
        z: arr[2].as_f64()? as f32,
    })
}

fn extract_brp_components(raw: &Value) -> BTreeMap<String, Value> {
    let source = raw.get("components").unwrap_or(raw);
    source
        .as_object()
        .map(|obj| obj.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
        .unwrap_or_default()
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_game_proto::{GameFrameworkKind, GameLanguageKind, GameUiKind};

    #[test]
    fn normalizes_bevy_015_and_016_entities_transforms_and_cameras() {
        let rows = json!([
            {
                "entity": 10,
                "components": {
                    "bevy_ecs::name::Name": "Player",
                    "bevy_transform::components::transform::Transform": {
                        "translation": [3.5, 1.0, -2.0],
                        "rotation": [0.0, 0.0, 0.0, 1.0],
                        "scale": [1.0, 1.0, 1.0]
                    }
                }
            },
            {
                "entity": 11,
                "components": {
                    "bevy_core::name::Name": { "name": "MainCamera" },
                    "bevy_render::camera::camera::Camera": { "is_active": true },
                    "bevy_transform::components::transform::Transform": {
                        "translation": [0.0, 5.0, 10.0],
                        "rotation": [0.0, 0.0, 0.0, 1.0],
                        "scale": [1.0, 1.0, 1.0]
                    }
                }
            }
        ]);
        let (entities, cam, ui) = normalize_brp_query_rows(&rows, Some((1920, 1080)));
        assert!(ui.is_empty());
        assert_eq!(entities.len(), 2);
        assert_eq!((entities[0].id, entities[0].name.as_str()), (10, "Player"));
        assert_eq!(entities[0].transform.position.x, 3.5);
        assert_eq!((entities[1].name.as_str(), entities[1].kind.as_str()), ("MainCamera", "Camera"));
        let cam = cam.expect("camera extracted");
        assert_eq!((cam.name.as_str(), cam.viewport), ("MainCamera", (1920, 1080)));
    }

    #[tokio::test]
    async fn stock_bevy_without_brp_returns_actionable_fallback_hints() {
        let spec = FrameworkSpec {
            framework: GameFrameworkKind::Bevy,
            ui: GameUiKind::BevyUi,
            language: GameLanguageKind::Rust,
        };
        let mut adapter = BevyAdapter::new(spec).with_brp_probe_url(None);
        assert_eq!(adapter.capabilities().scene, CapabilitySource::Unsupported);
        let AdapterDispatch::Unsupported(msg) = adapter.scene_tree().await.unwrap() else {
            panic!("expected Unsupported without BRP");
        };
        assert!(msg.contains("RemotePlugin") && msg.contains("farsite-game sdk install --language rust"));
    }

    #[test]
    fn normalizes_bevy_017_camera_component_path() {
        let rows = json!([{
            "entity": 25,
            "components": {
                "bevy_ecs::name::Name": "Cam017",
                "bevy_camera::camera::Camera": { "is_active": true },
                "bevy_transform::components::transform::Transform": {
                    "translation": [1.0, 2.0, 3.0],
                    "rotation": [0.0, 0.0, 0.0, 1.0],
                    "scale": [1.0, 1.0, 1.0]
                }
            }
        }]);
        let (entities, cam, _) = normalize_brp_query_rows(&rows, None);
        assert_eq!((entities.len(), entities[0].kind.as_str()), (1, "Camera"));
        let cam = cam.expect("Bevy 0.17 camera extracted");
        assert_eq!((cam.name.as_str(), cam.viewport), ("Cam017", (1280, 720)));
        assert_eq!(cam.transform.position.z, 3.0);
    }

    #[test]
    fn normalizes_bevy_ui_nodes_from_brp_rows() {
        let rows = json!([{
            "entity": 42,
            "components": {
                "bevy_ecs::name::Name": "PlayButton",
                "bevy_ui::ui_node::Node": {},
                "bevy_ui::widget::button::Button": {},
                "bevy_ui::widget::text::Text": "Play",
                "bevy_ui::ui_node::ComputedNode": { "size": [120.0, 40.0] },
                "bevy_ui::Interaction": "Hovered",
                "bevy_transform::components::transform::Transform": { "translation": [200.0, 100.0, 0.0] }
            }
        }]);
        let (entities, _, ui) = normalize_brp_query_rows(&rows, None);
        assert_eq!((entities.len(), ui.len()), (1, 1));
        assert_eq!((ui[0].id, ui[0].role.as_str(), ui[0].name.as_deref()), (42, "button", Some("Play")));
        assert!(ui[0].states.contains(&UiState::Focused));
        let r = ui[0].rect.expect("rect");
        assert_eq!((r.x, r.y, r.width, r.height), (140.0, 80.0, 120.0, 40.0));
    }
}
