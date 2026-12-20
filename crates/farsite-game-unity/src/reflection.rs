//! Zero-helper stock Unity reflection walker and `InputSystem` virtual gamepad bridge
//! over native binary Mono/IL2CPP Soft Debugger (`SDB`).
//!
//! Resolves Unity's built-in managed types (`SceneManager`, `Scene`, `GameObject`,
//! `Transform`, `Camera`, `Time`, `GL`, `EditorApplication`, `InputSystem`) once per
//! session via `CMD_VM_GET_TYPES` / `CMD_TYPE_GET_METHODS`, then executes scene walks,
//! `MonoBehaviour` field reads/writes, method invocations, and virtual gamepad input
//! inside a single managed safepoint window with zero helper scripts or injection.

use crate::client::{SdbClient, SdbSession, SdbWireValue};
use farsite_game_adapter::{AudioCapture, EntityIdTable};
use farsite_game_proto::{
    AudioSnapshot, AudioSourceState, CameraState, ClockOp, DebugDrawMode, InputEvent, Quat,
    Transform3D, UiActionOp, UiNode, UiState, Vec3, WorldEntity, encode_wav_pcm16,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap};

const MAX_WALK_ENTITIES: usize = 512;
const MAX_WALK_DEPTH: usize = 16;

/// Snapshot produced directly from a stock unmodified Unity Development Build via Mono SDB.
pub struct NativeUnitySnapshot {
    pub scene_name: String,
    pub time_scale: f32,
    pub entities: Vec<WorldEntity>,
    pub ui_nodes: Vec<UiNode>,
    pub camera: Option<CameraState>,
    /// Live Mono `ObjectId`s for each entity key (`"go:<instanceId>"`).
    pub object_ids: HashMap<String, u32>,
    /// Live Mono `ObjectId`s of attached components per entity key.
    pub component_ids: HashMap<String, Vec<u32>>,
}

#[derive(Default)]
struct ResolvedUnityApi {
    root_domain: u32,
    // SceneManager / Scene
    scene_mgr_get_active: Option<u32>,
    scene_get_name: Option<u32>,
    scene_get_roots: Option<u32>,
    // UnityEngine.Object / GameObject / Transform
    obj_get_instance_id: Option<u32>,
    go_get_name: Option<u32>,
    go_get_tag: Option<u32>,
    go_get_active: Option<u32>,
    go_get_transform: Option<u32>,
    go_get_components: Option<u32>,
    component_system_type_obj: Option<u32>,
    tf_get_position: Option<u32>,
    tf_get_rotation: Option<u32>,
    tf_get_local_scale: Option<u32>,
    tf_get_child_count: Option<u32>,
    tf_get_child: Option<u32>,
    tf_get_game_object: Option<u32>,
    // Camera
    cam_get_main: Option<u32>,
    cam_get_fov: Option<u32>,
    cam_get_ortho: Option<u32>,
    cam_get_pixel_w: Option<u32>,
    cam_get_pixel_h: Option<u32>,
    cam_get_transform: Option<u32>,
    // Time / GL / EditorApplication / ScreenCapture
    time_get_scale: Option<u32>,
    time_set_scale: Option<u32>,
    gl_set_wireframe: Option<u32>,
    editor_step: Option<u32>,
    screen_capture_shot: Option<u32>,
    shot_seq: u64,
    // UnityEngine.AudioListener / AudioSource / AudioSettings / System.Array
    audio_listener_get_pause: Option<u32>,
    audio_listener_set_pause: Option<u32>,
    audio_listener_get_output_array: Option<u32>,
    audio_listener_get_output_legacy: Option<u32>,
    audio_settings_get_sample_rate: Option<u32>,
    audio_source_is_playing: Option<u32>,
    audio_source_get_volume: Option<u32>,
    audio_source_get_mute: Option<u32>,
    audio_source_get_clip: Option<u32>,
    obj_get_name: Option<u32>,
    array_create_instance: Option<u32>,
    single_system_type_obj: Option<u32>,
    // UnityEngine.InputSystem (optional package, Unity 2022.3 LTS / Unity 6)
    input_add_device: Option<u32>,
    input_queue_gamepad_state: Option<u32>,
    input_queue_mouse_state: Option<u32>,
    input_queue_text_event: Option<u32>,
    gamepad_state_type_id: Option<u32>,
    mouse_state_type_id: Option<u32>,
    vector2_type_id: Option<u32>,
    virtual_gamepad_obj_id: Option<u32>,
    virtual_mouse_obj_id: Option<u32>,
    virtual_keyboard_obj_id: Option<u32>,
    mouse_pos: (f32, f32),
    mouse_buttons: u16,
    pad_buttons: u32,
    pad_lx: f32,
    pad_ly: f32,
    pad_rx: f32,
    pad_ry: f32,
    pad_lt: f32,
    pad_rt: f32,
    initialized: bool,
}

/// Session-scoped reflection cache and live `ObjectId` table for stock Unity SDB targets.
#[derive(Default)]
pub struct UnityNativeReflection {
    api: ResolvedUnityApi,
    /// `EntityIdTable` key (`"go:<instanceId>"`) -> live Mono `GameObject` `ObjectId`.
    object_ids: HashMap<String, u32>,
    /// `EntityIdTable` key -> live attached `Component` `ObjectId`s.
    component_ids: HashMap<String, Vec<u32>>,
    /// Cached `TypeID` -> short name (`"Transform"`, `"HealthController"`, etc.).
    type_names: HashMap<u32, String>,
}

impl UnityNativeReflection {
    pub fn clear(&mut self) {
        self.api = ResolvedUnityApi::default();
        self.object_ids.clear();
        self.component_ids.clear();
        self.type_names.clear();
    }

    async fn ensure_api(&mut self, sess: &mut SdbSession<'_>) -> Result<(), String> {
        if self.api.initialized {
            return Ok(());
        }
        self.api.root_domain = sess.domain_get_root().await.unwrap_or(0);

        if let Ok(Some(t)) = sess.find_type("UnityEngine.SceneManagement.SceneManager").await {
            self.api.scene_mgr_get_active = sess.find_method(t, "GetActiveScene", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.SceneManagement.Scene").await {
            self.api.scene_get_name = sess.find_method(t, "get_name", 0).await.ok().flatten();
            self.api.scene_get_roots = sess.find_method(t, "GetRootGameObjects", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.Object").await {
            self.api.obj_get_instance_id = sess.find_method(t, "GetInstanceID", 0).await.ok().flatten();
            self.api.obj_get_name = sess.find_method(t, "get_name", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.Component").await {
            self.api.component_system_type_obj = sess.type_get_object(t).await.ok();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.GameObject").await {
            self.api.go_get_name = sess.find_method(t, "get_name", 0).await.ok().flatten();
            self.api.go_get_tag = sess.find_method(t, "get_tag", 0).await.ok().flatten();
            self.api.go_get_active = sess.find_method(t, "get_activeInHierarchy", 0).await.ok().flatten();
            self.api.go_get_transform = sess.find_method(t, "get_transform", 0).await.ok().flatten();
            self.api.go_get_components = sess.find_method(t, "GetComponents", 1).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.Transform").await {
            self.api.tf_get_position = sess.find_method(t, "get_position", 0).await.ok().flatten();
            self.api.tf_get_rotation = sess.find_method(t, "get_rotation", 0).await.ok().flatten();
            self.api.tf_get_local_scale = sess.find_method(t, "get_localScale", 0).await.ok().flatten();
            self.api.tf_get_child_count = sess.find_method(t, "get_childCount", 0).await.ok().flatten();
            self.api.tf_get_child = sess.find_method(t, "GetChild", 1).await.ok().flatten();
            self.api.tf_get_game_object = sess.find_method(t, "get_gameObject", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.Camera").await {
            self.api.cam_get_main = sess.find_method(t, "get_main", 0).await.ok().flatten();
            self.api.cam_get_fov = sess.find_method(t, "get_fieldOfView", 0).await.ok().flatten();
            self.api.cam_get_ortho = sess.find_method(t, "get_orthographic", 0).await.ok().flatten();
            self.api.cam_get_pixel_w = sess.find_method(t, "get_pixelWidth", 0).await.ok().flatten();
            self.api.cam_get_pixel_h = sess.find_method(t, "get_pixelHeight", 0).await.ok().flatten();
            self.api.cam_get_transform = sess.find_method(t, "get_transform", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.Time").await {
            self.api.time_get_scale = sess.find_method(t, "get_timeScale", 0).await.ok().flatten();
            self.api.time_set_scale = sess.find_method(t, "set_timeScale", 1).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.GL").await {
            self.api.gl_set_wireframe = sess.find_method(t, "set_wireframe", 1).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEditor.EditorApplication").await {
            self.api.editor_step = sess.find_method(t, "Step", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.ScreenCapture").await {
            self.api.screen_capture_shot = sess.find_method(t, "CaptureScreenshot", 1).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("System.Single").await {
            self.api.single_system_type_obj = sess.type_get_object(t).await.ok();
        }
        if let Ok(Some(t)) = sess.find_type("System.Array").await
            && let Ok(methods) = sess.type_get_methods(t).await
        {
            for mid in methods {
                if sess.method_get_name(mid).await.ok().as_deref() == Some("CreateInstance")
                    && let Ok((pt, 0)) = sess.method_get_param_types(mid).await
                    && pt.len() == 2
                    && sess
                        .type_get_info(pt[1])
                        .await
                        .ok()
                        .is_some_and(|i| i.full_name == "System.Int32")
                {
                    self.api.array_create_instance = Some(mid);
                    break;
                }
            }
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.AudioSettings").await {
            self.api.audio_settings_get_sample_rate =
                sess.find_method(t, "get_outputSampleRate", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.AudioListener").await {
            self.api.audio_listener_get_pause = sess.find_method(t, "get_pause", 0).await.ok().flatten();
            self.api.audio_listener_set_pause = sess.find_method(t, "set_pause", 1).await.ok().flatten();
            if let Ok(methods) = sess.type_get_methods(t).await {
                for mid in methods {
                    if sess.method_get_name(mid).await.ok().as_deref() == Some("GetOutputData")
                        && let Ok((pt, 0)) = sess.method_get_param_types(mid).await
                        && pt.len() == 2
                        && let Ok(p0) = sess.type_get_info(pt[0]).await
                    {
                        if p0.full_name == "System.Int32" {
                            self.api.audio_listener_get_output_legacy = Some(mid);
                        } else if p0.full_name.contains("Single") {
                            self.api.audio_listener_get_output_array = Some(mid);
                        }
                    }
                }
            }
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.AudioSource").await {
            self.api.audio_source_is_playing = sess.find_method(t, "get_isPlaying", 0).await.ok().flatten();
            self.api.audio_source_get_volume = sess.find_method(t, "get_volume", 0).await.ok().flatten();
            self.api.audio_source_get_mute = sess.find_method(t, "get_mute", 0).await.ok().flatten();
            self.api.audio_source_get_clip = sess.find_method(t, "get_clip", 0).await.ok().flatten();
        }
        if let Ok(Some(t)) = sess.find_type("UnityEngine.InputSystem.InputSystem").await {
            // `InputSystem.AddDevice(string layout, string name = null, string variants = null)` has 3 IL params.
            self.api.input_add_device = sess.find_method(t, "AddDevice", 3).await.ok().flatten();
            self.api.input_queue_text_event = sess.find_method(t, "QueueTextEvent", 3).await.ok().flatten();
            if let Ok(Some(v2_ty)) = sess.find_type("UnityEngine.Vector2").await {
                self.api.vector2_type_id = Some(v2_ty);
                if let Ok(Some(gen_mid)) = sess.find_generic_method(t, "QueueStateEvent", 3, 1).await {
                    if let Ok(Some(gs_ty)) = sess
                        .find_type("UnityEngine.InputSystem.LowLevel.GamepadState")
                        .await
                        && let Ok(inst_mid) = sess.method_make_generic(gen_mid, &[gs_ty]).await
                    {
                        self.api.gamepad_state_type_id = Some(gs_ty);
                        self.api.input_queue_gamepad_state = Some(inst_mid);
                    }
                    if let Ok(Some(ms_ty)) = sess
                        .find_type("UnityEngine.InputSystem.LowLevel.MouseState")
                        .await
                        && let Ok(inst_mid) = sess.method_make_generic(gen_mid, &[ms_ty]).await
                    {
                        self.api.mouse_state_type_id = Some(ms_ty);
                        self.api.input_queue_mouse_state = Some(inst_mid);
                    }
                }
            }
        }

        self.api.initialized = true;
        Ok(())
    }

    /// Capture a complete scene snapshot from an unmodified stock Unity player inside one VM pause.
    pub async fn capture_snapshot(
        &mut self,
        sdb: &SdbClient,
        ids: &mut EntityIdTable,
    ) -> Result<NativeUnitySnapshot, String> {
        let mut sess = sdb.lock_session().await;
        let res = self.capture_snapshot_locked(&mut sess, ids).await;
        sess.resume().await;
        if let Ok(ref snap) = res {
            self.object_ids = snap.object_ids.clone();
            self.component_ids = snap.component_ids.clone();
        }
        res
    }

    async fn capture_snapshot_locked(
        &mut self,
        sess: &mut SdbSession<'_>,
        ids: &mut EntityIdTable,
    ) -> Result<NativeUnitySnapshot, String> {
        self.ensure_api(sess).await?;
        let get_active = self.api.scene_mgr_get_active.ok_or_else(|| {
            "UnityEngine.SceneManagement.SceneManager.GetActiveScene not found in VM".to_string()
        })?;
        let scene_val = sess.invoke_method(get_active, &SdbWireValue::Null, &[]).await?;

        let scene_name = if let Some(m) = self.api.scene_get_name {
            match sess.invoke_method(m, &scene_val, &[]).await {
                Ok(SdbWireValue::StringId(sid)) => sess
                    .string_get_value(sid)
                    .await
                    .unwrap_or_else(|_| "SampleScene".into()),
                _ => "SampleScene".into(),
            }
        } else {
            "SampleScene".into()
        };

        let time_scale = if let Some(m) = self.api.time_get_scale {
            sess.invoke_method(m, &SdbWireValue::Null, &[])
                .await
                .ok()
                .and_then(|v| v.as_f32())
                .unwrap_or(1.0)
        } else {
            1.0
        };

        let mut entities = Vec::new();
        let mut ui_nodes = Vec::new();
        let mut object_ids = HashMap::new();
        let mut component_ids = HashMap::new();

        if let Some(m_roots) = self.api.scene_get_roots
            && let Ok(roots_val) = sess.invoke_method(m_roots, &scene_val, &[]).await
            && let Some(arr_id) = roots_val.as_object_id()
        {
            let root_len = sess.array_get_length(arr_id).await.unwrap_or(0).min(MAX_WALK_ENTITIES);
            let roots = sess.array_get_values(arr_id, 0, root_len).await.unwrap_or_default();
            for root_v in roots {
                if entities.len() >= MAX_WALK_ENTITIES {
                    break;
                }
                if let Some(go_obj_id) = root_v.as_object_id() {
                    self.walk_game_object(
                        sess,
                        ids,
                        go_obj_id,
                        None,
                        "",
                        0,
                        &mut entities,
                        &mut ui_nodes,
                        &mut object_ids,
                        &mut component_ids,
                    )
                    .await;
                }
            }
        }

        let camera = self.read_main_camera(sess).await;

        Ok(NativeUnitySnapshot {
            scene_name,
            time_scale,
            entities,
            ui_nodes,
            camera,
            object_ids,
            component_ids,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn walk_game_object(
        &mut self,
        sess: &mut SdbSession<'_>,
        ids: &mut EntityIdTable,
        go_obj_id: u32,
        parent_id: Option<u64>,
        parent_path: &str,
        depth: usize,
        out_entities: &mut Vec<WorldEntity>,
        out_ui_nodes: &mut Vec<UiNode>,
        out_obj_ids: &mut HashMap<String, u32>,
        out_comp_ids: &mut HashMap<String, Vec<u32>>,
    ) {
        if depth > MAX_WALK_DEPTH || out_entities.len() >= MAX_WALK_ENTITIES {
            return;
        }
        let go_val = SdbWireValue::ObjectId(go_obj_id);

        let instance_id = if let Some(m) = self.api.obj_get_instance_id {
            sess.invoke_method(m, &go_val, &[])
                .await
                .ok()
                .and_then(|v| v.as_i32())
                .unwrap_or(go_obj_id as i32)
        } else {
            go_obj_id as i32
        };

        let name = if let Some(m) = self.api.go_get_name {
            match sess.invoke_method(m, &go_val, &[]).await {
                Ok(SdbWireValue::StringId(sid)) => sess
                    .string_get_value(sid)
                    .await
                    .unwrap_or_else(|_| format!("GameObject#{instance_id}")),
                _ => format!("GameObject#{instance_id}"),
            }
        } else {
            format!("GameObject#{instance_id}")
        };

        let tag = if let Some(m) = self.api.go_get_tag {
            match sess.invoke_method(m, &go_val, &[]).await {
                Ok(SdbWireValue::StringId(sid)) => sess.string_get_value(sid).await.ok(),
                _ => None,
            }
        } else {
            None
        };
        let tags = tag
            .filter(|t| !t.is_empty() && t != "Untagged")
            .map(|t| vec![t])
            .unwrap_or_default();

        let active = if let Some(m) = self.api.go_get_active {
            sess.invoke_method(m, &go_val, &[])
                .await
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(true)
        } else {
            true
        };

        let mut transform = Transform3D::default();
        let mut child_go_ids = Vec::new();
        if let Some(m_tf) = self.api.go_get_transform
            && let Ok(tf_val) = sess.invoke_method(m_tf, &go_val, &[]).await
            && tf_val.as_object_id().is_some()
        {
            if let Some(m_pos) = self.api.tf_get_position
                && let Ok(pos_v) = sess.invoke_method(m_pos, &tf_val, &[]).await
            {
                transform.position = extract_vec3(&pos_v).unwrap_or(Vec3::ZERO);
            }
            if let Some(m_rot) = self.api.tf_get_rotation
                && let Ok(rot_v) = sess.invoke_method(m_rot, &tf_val, &[]).await
            {
                transform.rotation = extract_quat(&rot_v).unwrap_or_default();
            }
            if let Some(m_sc) = self.api.tf_get_local_scale
                && let Ok(sc_v) = sess.invoke_method(m_sc, &tf_val, &[]).await
            {
                transform.scale = extract_vec3(&sc_v).unwrap_or(Vec3 {
                    x: 1.0,
                    y: 1.0,
                    z: 1.0,
                });
            }
            if depth < MAX_WALK_DEPTH
                && let (Some(m_cnt), Some(m_child), Some(m_child_go)) = (
                    self.api.tf_get_child_count,
                    self.api.tf_get_child,
                    self.api.tf_get_game_object,
                )
                && let Ok(cnt_v) = sess.invoke_method(m_cnt, &tf_val, &[]).await
            {
                let child_count = cnt_v.as_i32().unwrap_or(0).clamp(0, 64);
                for idx in 0..child_count {
                    if let Ok(child_tf) = sess
                        .invoke_method(m_child, &tf_val, &[SdbWireValue::I32(idx)])
                        .await
                        && child_tf.as_object_id().is_some()
                        && let Ok(cgo) = sess.invoke_method(m_child_go, &child_tf, &[]).await
                        && let Some(cid) = cgo.as_object_id()
                    {
                        child_go_ids.push(cid);
                    }
                }
            }
        }

        let mut comp_names = Vec::new();
        let mut comp_objs = Vec::new();
        if let (Some(m_comps), Some(comp_ty_obj)) =
            (self.api.go_get_components, self.api.component_system_type_obj)
            && let Ok(arr_val) = sess
                .invoke_method(m_comps, &go_val, &[SdbWireValue::ObjectId(comp_ty_obj)])
                .await
            && let Some(arr_id) = arr_val.as_object_id()
        {
            let clen = sess.array_get_length(arr_id).await.unwrap_or(0).min(32);
            let comps = sess.array_get_values(arr_id, 0, clen).await.unwrap_or_default();
            for cv in comps {
                if let Some(coid) = cv.as_object_id() {
                    comp_objs.push(coid);
                    if let Ok(tid) = sess.object_get_type(coid).await {
                        let cname = if let Some(cached) = self.type_names.get(&tid) {
                            cached.clone()
                        } else if let Ok(info) = sess.type_get_info(tid).await {
                            self.type_names.insert(tid, info.name.clone());
                            info.name
                        } else {
                            "Component".into()
                        };
                        comp_names.push(cname);
                    }
                }
            }
        }
        if comp_names.is_empty() {
            comp_names.push("Transform".into());
        }

        let kind = comp_names
            .iter()
            .find(|c| c.as_str() != "Transform" && c.as_str() != "RectTransform")
            .cloned()
            .unwrap_or_else(|| "GameObject".into());
        let key = format!("go:{instance_id}");
        let entity_id = ids.intern(&key);
        let path = if parent_path.is_empty() {
            format!("/{name}")
        } else {
            format!("{parent_path}/{name}")
        };

        out_obj_ids.insert(key.clone(), go_obj_id);
        out_comp_ids.insert(key, comp_objs);
        if let Some((role, actions)) = classify_unity_ui_component(&comp_names) {
            let mut states = Vec::new();
            if active {
                states.push(UiState::Visible);
                states.push(UiState::Enabled);
            }
            out_ui_nodes.push(UiNode {
                id: entity_id,
                parent_id,
                role: role.to_string(),
                name: Some(name.clone()),
                value: None,
                rect: None,
                states,
                actions,
            });
        }
        out_entities.push(WorldEntity {
            id: entity_id,
            parent_id,
            name,
            kind,
            path: path.clone(),
            tags,
            components: comp_names,
            active,
            transform,
            screen_rect: None,
            in_frustum: true,
            distance_to_camera: None,
            properties: BTreeMap::new(),
        });

        for cid in child_go_ids {
            Box::pin(self.walk_game_object(
                sess,
                ids,
                cid,
                Some(entity_id),
                &path,
                depth + 1,
                out_entities,
                out_ui_nodes,
                out_obj_ids,
                out_comp_ids,
            ))
            .await;
        }
    }

    async fn read_main_camera(&mut self, sess: &mut SdbSession<'_>) -> Option<CameraState> {
        let m_main = self.api.cam_get_main?;
        let cam_val = sess.invoke_method(m_main, &SdbWireValue::Null, &[]).await.ok()?;
        cam_val.as_object_id()?;
        let fov = match self.api.cam_get_fov {
            Some(m) => sess
                .invoke_method(m, &cam_val, &[])
                .await
                .ok()
                .and_then(|v| v.as_f32())
                .unwrap_or(60.0),
            None => 60.0,
        };
        let orthographic = match self.api.cam_get_ortho {
            Some(m) => sess
                .invoke_method(m, &cam_val, &[])
                .await
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            None => false,
        };
        let width = match self.api.cam_get_pixel_w {
            Some(m) => sess
                .invoke_method(m, &cam_val, &[])
                .await
                .ok()
                .and_then(|v| v.as_i32())
                .unwrap_or(1280)
                .max(1) as u32,
            None => 1280,
        };
        let height = match self.api.cam_get_pixel_h {
            Some(m) => sess
                .invoke_method(m, &cam_val, &[])
                .await
                .ok()
                .and_then(|v| v.as_i32())
                .unwrap_or(720)
                .max(1) as u32,
            None => 720,
        };
        let mut transform = Transform3D::default();
        if let Some(m_tf) = self.api.cam_get_transform
            && let Ok(tf_val) = sess.invoke_method(m_tf, &cam_val, &[]).await
            && tf_val.as_object_id().is_some()
        {
            if let Some(m_pos) = self.api.tf_get_position
                && let Ok(v) = sess.invoke_method(m_pos, &tf_val, &[]).await
            {
                transform.position = extract_vec3(&v).unwrap_or(Vec3::ZERO);
            }
            if let Some(m_rot) = self.api.tf_get_rotation
                && let Ok(v) = sess.invoke_method(m_rot, &tf_val, &[]).await
            {
                transform.rotation = extract_quat(&v).unwrap_or_default();
            }
        }
        Some(CameraState {
            name: "Main Camera".into(),
            transform,
            fov_deg: fov,
            orthographic,
            viewport: (width, height),
        })
    }

    /// Read all instance fields on the `GameObject` and its attached `MonoBehaviour`/components.
    pub async fn get_entity_props(
        &mut self,
        sdb: &SdbClient,
        entity_key: &str,
    ) -> Result<BTreeMap<String, Value>, String> {
        let mut target_objs = Vec::new();
        if let Some(comps) = self.component_ids.get(entity_key) {
            target_objs.extend(comps.iter().copied());
        }
        if let Some(&go_id) = self.object_ids.get(entity_key) {
            target_objs.push(go_id);
        }
        if target_objs.is_empty() {
            return Err(format!("no live Mono ObjectId cached for {entity_key}"));
        }

        let mut sess = sdb.lock_session().await;
        let res = async {
            sess.suspend().await?;
            let mut props = BTreeMap::new();
            for obj_id in target_objs {
                let Ok(type_id) = sess.object_get_type(obj_id).await else {
                    continue;
                };
                let Ok(fields) = sess.type_get_fields(type_id).await else {
                    continue;
                };
                // Filter out static fields (FieldAttributes::Static = 0x0010).
                let inst_fields: Vec<_> = fields
                    .into_iter()
                    .filter(|f| (f.attrs & 0x0010) == 0 && !f.name.starts_with("m_CachedPtr"))
                    .take(64)
                    .collect();
                let fids: Vec<u32> = inst_fields.iter().map(|f| f.id).collect();
                let Ok(vals) = sess.object_get_values(obj_id, &fids).await else {
                    continue;
                };
                for (f, val) in inst_fields.into_iter().zip(vals) {
                    let jv = decode_wire_to_json(&mut sess, &val).await;
                    props.entry(f.name).or_insert(jv);
                }
            }
            Ok(props)
        }
        .await;
        sess.resume().await;
        res
    }

    /// Mutate a named field on the `GameObject` or one of its attached components via `CMD_OBJ_SET_VALUES`.
    pub async fn set_entity_prop(
        &mut self,
        sdb: &SdbClient,
        entity_key: &str,
        field_name: &str,
        value: &Value,
    ) -> Result<(), String> {
        let mut target_objs = Vec::new();
        if let Some(comps) = self.component_ids.get(entity_key) {
            target_objs.extend(comps.iter().copied());
        }
        if let Some(&go_id) = self.object_ids.get(entity_key) {
            target_objs.push(go_id);
        }
        if target_objs.is_empty() {
            return Err(format!("no live Mono ObjectId cached for {entity_key}"));
        }

        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            sess.suspend().await?;
            for obj_id in target_objs {
                let Ok(type_id) = sess.object_get_type(obj_id).await else {
                    continue;
                };
                let Ok(fields) = sess.type_get_fields(type_id).await else {
                    continue;
                };
                if let Some(field) = fields.into_iter().find(|f| f.name == field_name) {
                    let wire_val = encode_json_for_type(
                        &mut sess,
                        self.api.root_domain,
                        Some(field.type_id),
                        value,
                    )
                    .await?;
                    sess.object_set_values(obj_id, &[(field.id, wire_val)]).await?;
                    return Ok(());
                }
            }
            Err(format!("field '{field_name}' not found on {entity_key} or its components"))
        }
        .await;
        sess.resume().await;
        res
    }

    /// Perform a UI action (`click`, `focus`, `set_value`) on a Unity UGUI component over stock Mono SDB.
    pub async fn invoke_ui_action(
        &mut self,
        sdb: &SdbClient,
        entity_key: &str,
        op: &UiActionOp,
    ) -> Result<bool, String> {
        let Some(comps) = self.component_ids.get(entity_key).cloned() else {
            return Ok(false);
        };
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            for obj_id in comps {
                let Ok(tid) = sess.object_get_type(obj_id).await else {
                    continue;
                };
                match op {
                    UiActionOp::Click => {
                        if let Ok(Some(mid)) = sess.find_method(tid, "get_onClick", 0).await
                            && let Ok(evt_val) =
                                sess.invoke_method(mid, &SdbWireValue::ObjectId(obj_id), &[]).await
                            && let Some(evt_oid) = evt_val.as_object_id()
                            && let Ok(evt_tid) = sess.object_get_type(evt_oid).await
                            && let Ok(Some(inv_mid)) = sess.find_method(evt_tid, "Invoke", 0).await
                        {
                            let _ = sess
                                .invoke_method(inv_mid, &SdbWireValue::ObjectId(evt_oid), &[])
                                .await?;
                            return Ok(true);
                        }
                    }
                    UiActionOp::Focus => {
                        if let Ok(Some(mid)) = sess.find_method(tid, "Select", 0).await {
                            let _ = sess
                                .invoke_method(mid, &SdbWireValue::ObjectId(obj_id), &[])
                                .await?;
                            return Ok(true);
                        }
                    }
                    UiActionOp::SetValue { value } => {
                        if let Ok(Some(mid)) = sess.find_method(tid, "set_text", 1).await {
                            let sid = sess
                                .domain_create_string(self.api.root_domain, value)
                                .await?;
                            let _ = sess
                                .invoke_method(
                                    mid,
                                    &SdbWireValue::ObjectId(obj_id),
                                    &[SdbWireValue::StringId(sid)],
                                )
                                .await?;
                            return Ok(true);
                        }
                    }
                }
            }
            Ok(false)
        }
        .await;
        sess.resume().await;
        res
    }

    /// Invoke a static or instance method by name on an entity key or fully-qualified type name.
    pub async fn invoke_member(
        &mut self,
        sdb: &SdbClient,
        target: &str,
        method_name: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        let obj_candidates: Vec<u32> = {
            let mut v = Vec::new();
            if let Some(comps) = self.component_ids.get(target) {
                v.extend(comps.iter().copied());
            }
            if let Some(&go_id) = self.object_ids.get(target) {
                v.push(go_id);
            }
            v
        };

        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;

            // Instance method search across components + GameObject.
            for obj_id in obj_candidates {
                if let Ok(tid) = sess.object_get_type(obj_id).await
                    && let Ok(Some(mid)) = sess.find_method(tid, method_name, args.len()).await
                {
                    let param_types = sess
                        .method_get_param_types(mid)
                        .await
                        .map(|(pt, _)| pt)
                        .unwrap_or_default();
                    let mut wire_args = Vec::with_capacity(args.len());
                    for (i, a) in args.iter().enumerate() {
                        wire_args.push(
                            encode_json_for_type(
                                &mut sess,
                                self.api.root_domain,
                                param_types.get(i).copied(),
                                a,
                            )
                            .await?,
                        );
                    }
                    let ret = sess
                        .invoke_method(mid, &SdbWireValue::ObjectId(obj_id), &wire_args)
                        .await?;
                    return Ok(decode_wire_to_json(&mut sess, &ret).await);
                }
            }

            // Static method search by fully-qualified type name.
            if let Ok(Some(tid)) = sess.find_type(target).await
                && let Ok(Some(mid)) = sess.find_method(tid, method_name, args.len()).await
            {
                let param_types = sess
                    .method_get_param_types(mid)
                    .await
                    .map(|(pt, _)| pt)
                    .unwrap_or_default();
                let mut wire_args = Vec::with_capacity(args.len());
                for (i, a) in args.iter().enumerate() {
                    wire_args.push(
                        encode_json_for_type(
                            &mut sess,
                            self.api.root_domain,
                            param_types.get(i).copied(),
                            a,
                        )
                        .await?,
                    );
                }
                let ret = sess.invoke_method(mid, &SdbWireValue::Null, &wire_args).await?;
                return Ok(decode_wire_to_json(&mut sess, &ret).await);
            }

            Err(format!("method '{target}.{method_name}' ({} args) not found", args.len()))
        }
        .await;
        sess.resume().await;
        res
    }

    pub async fn set_wireframe(&mut self, sdb: &SdbClient, mode: DebugDrawMode) -> Result<(), String> {
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            let mid = self
                .api
                .gl_set_wireframe
                .ok_or_else(|| "UnityEngine.GL.set_wireframe not found in VM".to_string())?;
            let enable = matches!(mode, DebugDrawMode::Wireframe);
            let _ = sess
                .invoke_method(mid, &SdbWireValue::Null, &[SdbWireValue::Bool(enable)])
                .await?;
            Ok(())
        }
        .await;
        sess.resume().await;
        res
    }

    pub async fn apply_clock_op(&mut self, sdb: &SdbClient, op: &ClockOp) -> Result<(), String> {
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            match *op {
                ClockOp::Pause => {
                    let mid = self
                        .api
                        .time_set_scale
                        .ok_or_else(|| "UnityEngine.Time.set_timeScale not found".to_string())?;
                    let _ = sess
                        .invoke_method(mid, &SdbWireValue::Null, &[SdbWireValue::F32(0.0)])
                        .await?;
                }
                ClockOp::Resume => {
                    let mid = self
                        .api
                        .time_set_scale
                        .ok_or_else(|| "UnityEngine.Time.set_timeScale not found".to_string())?;
                    let _ = sess
                        .invoke_method(mid, &SdbWireValue::Null, &[SdbWireValue::F32(1.0)])
                        .await?;
                }
                ClockOp::TimeScale { scale } => {
                    let mid = self
                        .api
                        .time_set_scale
                        .ok_or_else(|| "UnityEngine.Time.set_timeScale not found".to_string())?;
                    let _ = sess
                        .invoke_method(mid, &SdbWireValue::Null, &[SdbWireValue::F32(scale)])
                        .await?;
                }
                ClockOp::Step { frames } => {
                    let mid = self
                        .api
                        .editor_step
                        .ok_or_else(|| "UnityEditor.EditorApplication.Step not found (Editor Play Mode required)".to_string())?;
                    for _ in 0..frames {
                        let _ = sess.invoke_method(mid, &SdbWireValue::Null, &[]).await?;
                    }
                }
                ClockOp::Status => {}
            }
            Ok(())
        }
        .await;
        sess.resume().await;
        res
    }

    /// Capture a frame PNG directly via `UnityEngine.ScreenCapture.CaptureScreenshot(path)`
    /// over stock Mono SDB (zero OS Screen Recording permissions).
    pub async fn capture_screenshot_png(&mut self, sdb: &SdbClient) -> Result<Option<Vec<u8>>, String> {
        self.api.shot_seq = self.api.shot_seq.wrapping_add(1);
        let out_path = std::env::temp_dir().join(format!(
            "farsite_unity_shot_{}_{}.png",
            std::process::id(),
            self.api.shot_seq
        ));
        let _ = std::fs::remove_file(&out_path);
        let path_str = out_path.to_string_lossy().to_string();

        let invoked = {
            let mut sess = sdb.lock_session().await;
            let res: Result<bool, String> = async {
                self.ensure_api(&mut sess).await?;
                let Some(mid) = self.api.screen_capture_shot else {
                    return Ok(false);
                };
                let sid = sess
                    .domain_create_string(self.api.root_domain, &path_str)
                    .await?;
                let _ = sess
                    .invoke_method(mid, &SdbWireValue::Null, &[SdbWireValue::StringId(sid)])
                    .await?;
                Ok(true)
            }
            .await;
            sess.resume().await;
            res?
        };
        if !invoked {
            return Ok(None);
        }

        // `ScreenCapture.CaptureScreenshot` writes asynchronously at end of frame.
        for _ in 0..50 {
            if let Ok(bytes) = std::fs::read(&out_path)
                && bytes.len() > 24
                && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            {
                let _ = std::fs::remove_file(&out_path);
                return Ok(Some(bytes));
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        let _ = std::fs::remove_file(&out_path);
        Ok(None)
    }

    /// Read active `AudioSource` components, `AudioListener.pause`, and master-mix output samples
    /// (`AudioListener.GetOutputData`) over stock Mono SDB.
    pub async fn read_audio_snapshot(
        &mut self,
        sdb: &SdbClient,
        audio_targets: &[(u64, String, String)],
    ) -> Result<AudioSnapshot, String> {
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            let muted = if let Some(m) = self.api.audio_listener_get_pause {
                sess.invoke_method(m, &SdbWireValue::Null, &[])
                    .await
                    .ok()
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
            } else {
                false
            };

            let mut active_sources = Vec::new();
            for (entity_id, name, key) in audio_targets {
                let Some(comps) = self.component_ids.get(key) else {
                    continue;
                };
                for &comp_id in comps {
                    let is_audio_src = if let Ok(tid) = sess.object_get_type(comp_id).await {
                        if let Some(cached) = self.type_names.get(&tid) {
                            cached == "AudioSource"
                        } else if let Ok(info) = sess.type_get_info(tid).await {
                            let matched = info.name == "AudioSource";
                            self.type_names.insert(tid, info.name);
                            matched
                        } else {
                            false
                        }
                    } else {
                        false
                    };
                    if !is_audio_src {
                        continue;
                    }
                    let obj = SdbWireValue::ObjectId(comp_id);
                    let is_playing = match self.api.audio_source_is_playing {
                        Some(m) => sess
                            .invoke_method(m, &obj, &[])
                            .await
                            .ok()
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        None => false,
                    };
                    let src_muted = match self.api.audio_source_get_mute {
                        Some(m) => sess
                            .invoke_method(m, &obj, &[])
                            .await
                            .ok()
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false),
                        None => false,
                    };
                    let volume = match self.api.audio_source_get_volume {
                        Some(m) => sess
                            .invoke_method(m, &obj, &[])
                            .await
                            .ok()
                            .and_then(|v| v.as_f32()),
                        None => None,
                    };
                    let clip = if let Some(m_clip) = self.api.audio_source_get_clip
                        && let Ok(clip_val) = sess.invoke_method(m_clip, &obj, &[]).await
                        && clip_val.as_object_id().is_some()
                        && let Some(m_name) = self.api.obj_get_name
                        && let Ok(SdbWireValue::StringId(sid)) =
                            sess.invoke_method(m_name, &clip_val, &[]).await
                    {
                        sess.string_get_value(sid).await.ok()
                    } else {
                        None
                    };
                    active_sources.push(AudioSourceState {
                        name: name.clone(),
                        entity_id: Some(*entity_id),
                        clip,
                        playing: is_playing && !src_muted && !muted,
                        volume,
                        bus: None,
                    });
                }
            }

            let samples = self.sample_output_data_locked(&mut sess, 512).await.ok();
            let mut snap = if let Some(ref pcm) = samples {
                AudioSnapshot::from_pcm_f32(pcm, "unity_audio_listener")
            } else {
                let any_playing = active_sources.iter().any(|s| s.playing);
                AudioSnapshot {
                    silent: muted || !any_playing,
                    source: Some("unity_audio_source".into()),
                    ..AudioSnapshot::default()
                }
            };
            snap.active_sources = active_sources;
            snap.muted = muted;
            if muted {
                snap.silent = true;
            }
            Ok(snap)
        }
        .await;
        sess.resume().await;
        res
    }

    /// Sample `UnityEngine.AudioListener.GetOutputData` over `duration_ms` into a mono WAV clip.
    pub async fn capture_audio_clip(
        &mut self,
        sdb: &SdbClient,
        duration_ms: u64,
    ) -> Result<Option<AudioCapture>, String> {
        let clamped_ms = duration_ms.clamp(50, 5_000);
        let (sample_rate, first_chunk) = {
            let mut sess = sdb.lock_session().await;
            let res: Result<(u32, Option<Vec<f32>>), String> = async {
                self.ensure_api(&mut sess).await?;
                let sr = if let Some(m) = self.api.audio_settings_get_sample_rate {
                    sess.invoke_method(m, &SdbWireValue::Null, &[])
                        .await
                        .ok()
                        .and_then(|v| v.as_i32())
                        .filter(|&v| v >= 8_000)
                        .map(|v| v as u32)
                        .unwrap_or(48_000)
                } else {
                    48_000
                };
                let chunk = self.sample_output_data_locked(&mut sess, 1024).await.ok();
                Ok((sr, chunk))
            }
            .await;
            sess.resume().await;
            res?
        };
        let Some(mut samples) = first_chunk else {
            return Ok(None);
        };

        let hop_ms = ((1024u64 * 1000) / u64::from(sample_rate).max(8_000)).max(15);
        let target_samples = ((u64::from(sample_rate) * clamped_ms) / 1000).max(1024) as usize;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_millis(clamped_ms);
        while samples.len() < target_samples && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(hop_ms)).await;
            let mut sess = sdb.lock_session().await;
            let chunk = self.sample_output_data_locked(&mut sess, 1024).await.ok();
            sess.resume().await;
            if let Some(c) = chunk {
                samples.extend(c);
            } else {
                break;
            }
        }
        samples.truncate(target_samples);
        let wav = encode_wav_pcm16(&samples, sample_rate, 1);
        let snapshot = AudioSnapshot::from_pcm_f32(&samples, "unity_audio_listener");
        Ok(Some(AudioCapture {
            sample_rate,
            channels: 1,
            samples,
            wav_bytes: Some(wav),
            snapshot,
        }))
    }

    /// Pause/unpause Unity's global audio mix via `UnityEngine.AudioListener.set_pause(muted)`.
    pub async fn set_audio_muted(&mut self, sdb: &SdbClient, muted: bool) -> Result<(), String> {
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            let mid = self
                .api
                .audio_listener_set_pause
                .ok_or_else(|| "UnityEngine.AudioListener.set_pause not found in VM".to_string())?;
            let _ = sess
                .invoke_method(mid, &SdbWireValue::Null, &[SdbWireValue::Bool(muted)])
                .await?;
            Ok(())
        }
        .await;
        sess.resume().await;
        res
    }

    async fn sample_output_data_locked(
        &mut self,
        sess: &mut SdbSession<'_>,
        num_samples: i32,
    ) -> Result<Vec<f32>, String> {
        let arr_id = if let (Some(m_get), Some(m_create), Some(single_ty)) = (
            self.api.audio_listener_get_output_array,
            self.api.array_create_instance,
            self.api.single_system_type_obj,
        ) {
            let arr_val = sess
                .invoke_method(
                    m_create,
                    &SdbWireValue::Null,
                    &[
                        SdbWireValue::ObjectId(single_ty),
                        SdbWireValue::I32(num_samples),
                    ],
                )
                .await?;
            let id = arr_val
                .as_object_id()
                .ok_or_else(|| "System.Array.CreateInstance returned null".to_string())?;
            let _ = sess
                .invoke_method(
                    m_get,
                    &SdbWireValue::Null,
                    &[SdbWireValue::ObjectId(id), SdbWireValue::I32(0)],
                )
                .await?;
            id
        } else if let Some(m_legacy) = self.api.audio_listener_get_output_legacy {
            let arr_val = sess
                .invoke_method(
                    m_legacy,
                    &SdbWireValue::Null,
                    &[SdbWireValue::I32(num_samples), SdbWireValue::I32(0)],
                )
                .await?;
            arr_val
                .as_object_id()
                .ok_or_else(|| "AudioListener.GetOutputData returned null".to_string())?
        } else {
            return Err("UnityEngine.AudioListener.GetOutputData not found in VM".into());
        };

        let len = sess
            .array_get_length(arr_id)
            .await
            .unwrap_or(0)
            .min(num_samples.max(0) as usize);
        let vals = sess.array_get_values(arr_id, 0, len).await?;
        Ok(vals.into_iter().filter_map(|v| v.as_f32()).collect())
    }

    /// Inject keyboard, mouse, or gamepad input via `UnityEngine.InputSystem` over stock Mono SDB.
    pub async fn send_input_event(
        &mut self,
        sdb: &SdbClient,
        event: &InputEvent,
    ) -> Result<bool, String> {
        match event {
            InputEvent::GamepadButton { .. } | InputEvent::GamepadAxis { .. } => {
                self.send_gamepad_input(sdb, event).await
            }
            InputEvent::MouseClick { x, y, button } => {
                let mask = match button.trim().to_ascii_lowercase().as_str() {
                    "right" | "r" | "secondary" => 2u16,
                    "middle" | "m" | "wheel" => 4u16,
                    _ => 1u16,
                };
                let (lx, ly) = self.api.mouse_pos;
                self.api.mouse_pos = (*x, *y);
                self.api.mouse_buttons |= mask;
                let ok = self
                    .flush_mouse_state(sdb, (*x - lx, *y - ly), (0.0, 0.0), 1)
                    .await?;
                if !ok {
                    self.api.mouse_buttons &= !mask;
                    return Ok(false);
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
                self.api.mouse_buttons &= !mask;
                let _ = self.flush_mouse_state(sdb, (0.0, 0.0), (0.0, 0.0), 0).await;
                Ok(true)
            }
            InputEvent::MouseDelta { dx, dy } => {
                let (lx, ly) = self.api.mouse_pos;
                self.api.mouse_pos = (lx + dx, ly + dy);
                self.flush_mouse_state(sdb, (*dx, *dy), (0.0, 0.0), 0).await
            }
            InputEvent::KeyPress { key, .. } => {
                let trimmed = key.trim();
                let ch = if trimmed.len() == 1 {
                    trimmed.chars().next()
                } else if trimmed.eq_ignore_ascii_case("space") {
                    Some(' ')
                } else if trimmed.eq_ignore_ascii_case("enter")
                    || trimmed.eq_ignore_ascii_case("return")
                {
                    Some('\n')
                } else {
                    None
                };
                if let Some(c) = ch {
                    self.queue_keyboard_char(sdb, c).await
                } else {
                    Ok(false)
                }
            }
            _ => Ok(false),
        }
    }

    async fn flush_mouse_state(
        &mut self,
        sdb: &SdbClient,
        delta: (f32, f32),
        scroll: (f32, f32),
        click_count: u16,
    ) -> Result<bool, String> {
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            let (Some(m_add), Some(m_queue), Some(ms_ty), Some(v2_ty)) = (
                self.api.input_add_device,
                self.api.input_queue_mouse_state,
                self.api.mouse_state_type_id,
                self.api.vector2_type_id,
            ) else {
                return Ok(false);
            };
            let mouse_id = if let Some(id) = self.api.virtual_mouse_obj_id {
                id
            } else {
                let layout_str = sess.domain_create_string(self.api.root_domain, "Mouse").await?;
                let dev = sess
                    .invoke_method(
                        m_add,
                        &SdbWireValue::Null,
                        &[
                            SdbWireValue::StringId(layout_str),
                            SdbWireValue::Null,
                            SdbWireValue::Null,
                        ],
                    )
                    .await?;
                let Some(id) = dev.as_object_id() else {
                    return Ok(false);
                };
                self.api.virtual_mouse_obj_id = Some(id);
                id
            };
            let ms_val = SdbWireValue::ValueType {
                is_enum: false,
                klass: ms_ty,
                fields: vec![
                    SdbWireValue::ValueType {
                        is_enum: false,
                        klass: v2_ty,
                        fields: vec![
                            SdbWireValue::F32(self.api.mouse_pos.0),
                            SdbWireValue::F32(self.api.mouse_pos.1),
                        ],
                    },
                    SdbWireValue::ValueType {
                        is_enum: false,
                        klass: v2_ty,
                        fields: vec![SdbWireValue::F32(delta.0), SdbWireValue::F32(delta.1)],
                    },
                    SdbWireValue::ValueType {
                        is_enum: false,
                        klass: v2_ty,
                        fields: vec![SdbWireValue::F32(scroll.0), SdbWireValue::F32(scroll.1)],
                    },
                    SdbWireValue::I32(i32::from(self.api.mouse_buttons)),
                    SdbWireValue::I32(0),
                    SdbWireValue::I32(i32::from(click_count)),
                ],
            };
            let _ = sess
                .invoke_method(
                    m_queue,
                    &SdbWireValue::Null,
                    &[
                        SdbWireValue::ObjectId(mouse_id),
                        ms_val,
                        SdbWireValue::F64(-1.0),
                    ],
                )
                .await?;
            Ok(true)
        }
        .await;
        sess.resume().await;
        res
    }

    async fn queue_keyboard_char(&mut self, sdb: &SdbClient, ch: char) -> Result<bool, String> {
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            let (Some(m_add), Some(m_text)) =
                (self.api.input_add_device, self.api.input_queue_text_event)
            else {
                return Ok(false);
            };
            let kb_id = if let Some(id) = self.api.virtual_keyboard_obj_id {
                id
            } else {
                let layout_str = sess
                    .domain_create_string(self.api.root_domain, "Keyboard")
                    .await?;
                let dev = sess
                    .invoke_method(
                        m_add,
                        &SdbWireValue::Null,
                        &[
                            SdbWireValue::StringId(layout_str),
                            SdbWireValue::Null,
                            SdbWireValue::Null,
                        ],
                    )
                    .await?;
                let Some(id) = dev.as_object_id() else {
                    return Ok(false);
                };
                self.api.virtual_keyboard_obj_id = Some(id);
                id
            };
            let _ = sess
                .invoke_method(
                    m_text,
                    &SdbWireValue::Null,
                    &[
                        SdbWireValue::ObjectId(kb_id),
                        SdbWireValue::I32(ch as i32),
                        SdbWireValue::F64(-1.0),
                    ],
                )
                .await?;
            Ok(true)
        }
        .await;
        sess.resume().await;
        res
    }

    /// Inject virtual gamepad input directly into Unity's `UnityEngine.InputSystem` over SDB
    /// using inflated `InputSystem.QueueStateEvent<GamepadState>` (supports bitfield buttons,
    /// triggers, and analog sticks; drops the SDB lock before sleeping on held inputs).
    pub async fn send_gamepad_input(
        &mut self,
        sdb: &SdbClient,
        event: &InputEvent,
    ) -> Result<bool, String> {
        let mut hold_release_ms: Option<u64> = None;
        let mut release_kind: Option<(&'static str, u32)> = None;

        match event {
            InputEvent::GamepadButton {
                button,
                duration_ms,
            } => {
                let lower = button.trim().to_ascii_lowercase();
                let ms = duration_ms.unwrap_or(50).min(5_000);
                if matches!(lower.as_str(), "lt" | "l2" | "lefttrigger" | "left_trigger") {
                    self.api.pad_lt = 1.0;
                    hold_release_ms = Some(ms);
                    release_kind = Some(("lt", 0));
                } else if matches!(lower.as_str(), "rt" | "r2" | "righttrigger" | "right_trigger") {
                    self.api.pad_rt = 1.0;
                    hold_release_ms = Some(ms);
                    release_kind = Some(("rt", 0));
                } else {
                    let Some(bit) = unity_gamepad_button_bit(&lower) else {
                        return Err(format!("unknown gamepad button '{button}'"));
                    };
                    self.api.pad_buttons |= bit;
                    hold_release_ms = Some(ms);
                    release_kind = Some(("btn", bit));
                }
            }
            InputEvent::GamepadAxis {
                axis,
                value,
                duration_ms,
            } => {
                let v = value.clamp(-1.0, 1.0);
                let lower = axis.trim().to_ascii_lowercase();
                let tag: &'static str = match lower.as_str() {
                    "lx" | "left_x" | "leftx" | "left_stick_x" => {
                        self.api.pad_lx = v;
                        "lx"
                    }
                    "ly" | "left_y" | "lefty" | "left_stick_y" => {
                        self.api.pad_ly = v;
                        "ly"
                    }
                    "rx" | "right_x" | "rightx" | "right_stick_x" => {
                        self.api.pad_rx = v;
                        "rx"
                    }
                    "ry" | "right_y" | "righty" | "right_stick_y" => {
                        self.api.pad_ry = v;
                        "ry"
                    }
                    "lt" | "l2" | "left_trigger" | "lefttrigger" => {
                        self.api.pad_lt = v.clamp(0.0, 1.0);
                        "lt"
                    }
                    "rt" | "r2" | "right_trigger" | "righttrigger" => {
                        self.api.pad_rt = v.clamp(0.0, 1.0);
                        "rt"
                    }
                    _ => return Err(format!("unknown gamepad axis '{axis}'")),
                };
                if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                    hold_release_ms = Some(ms.min(5_000));
                    release_kind = Some((tag, 0));
                }
            }
            _ => return Ok(false),
        }

        let handled = self.flush_gamepad_state(sdb).await?;
        if !handled {
            return Ok(false);
        }
        // Sleep AFTER releasing `SdbSession` mutex so concurrent SDB ops are never blocked.
        if let (Some(ms), Some((kind, bit))) = (hold_release_ms, release_kind) {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            match kind {
                "btn" => self.api.pad_buttons &= !bit,
                "lx" => self.api.pad_lx = 0.0,
                "ly" => self.api.pad_ly = 0.0,
                "rx" => self.api.pad_rx = 0.0,
                "ry" => self.api.pad_ry = 0.0,
                "lt" => self.api.pad_lt = 0.0,
                "rt" => self.api.pad_rt = 0.0,
                _ => {}
            }
            let _ = self.flush_gamepad_state(sdb).await;
        }
        Ok(true)
    }

    async fn flush_gamepad_state(&mut self, sdb: &SdbClient) -> Result<bool, String> {
        let mut sess = sdb.lock_session().await;
        let res = async {
            self.ensure_api(&mut sess).await?;
            let (Some(m_add), Some(m_queue), Some(gs_ty), Some(v2_ty)) = (
                self.api.input_add_device,
                self.api.input_queue_gamepad_state,
                self.api.gamepad_state_type_id,
                self.api.vector2_type_id,
            ) else {
                return Ok(false);
            };

            let pad_id = if let Some(id) = self.api.virtual_gamepad_obj_id {
                id
            } else {
                let layout_str = sess.domain_create_string(self.api.root_domain, "Gamepad").await?;
                let dev = sess
                    .invoke_method(
                        m_add,
                        &SdbWireValue::Null,
                        &[
                            SdbWireValue::StringId(layout_str),
                            SdbWireValue::Null,
                            SdbWireValue::Null,
                        ],
                    )
                    .await?;
                let Some(id) = dev.as_object_id() else {
                    return Ok(false);
                };
                self.api.virtual_gamepad_obj_id = Some(id);
                id
            };

            let gs_val = SdbWireValue::ValueType {
                is_enum: false,
                klass: gs_ty,
                fields: vec![
                    SdbWireValue::U32(self.api.pad_buttons),
                    SdbWireValue::ValueType {
                        is_enum: false,
                        klass: v2_ty,
                        fields: vec![
                            SdbWireValue::F32(self.api.pad_lx),
                            SdbWireValue::F32(self.api.pad_ly),
                        ],
                    },
                    SdbWireValue::ValueType {
                        is_enum: false,
                        klass: v2_ty,
                        fields: vec![
                            SdbWireValue::F32(self.api.pad_rx),
                            SdbWireValue::F32(self.api.pad_ry),
                        ],
                    },
                    SdbWireValue::F32(self.api.pad_lt),
                    SdbWireValue::F32(self.api.pad_rt),
                ],
            };
            let _ = sess
                .invoke_method(
                    m_queue,
                    &SdbWireValue::Null,
                    &[
                        SdbWireValue::ObjectId(pad_id),
                        gs_val,
                        SdbWireValue::F64(-1.0),
                    ],
                )
                .await?;
            Ok(true)
        }
        .await;
        sess.resume().await;
        res
    }
}

fn extract_vec3(v: &SdbWireValue) -> Option<Vec3> {
    if let SdbWireValue::ValueType { fields, .. } = v
        && fields.len() >= 3
    {
        return Some(Vec3 {
            x: fields[0].as_f32()?,
            y: fields[1].as_f32()?,
            z: fields[2].as_f32()?,
        });
    }
    None
}

fn extract_quat(v: &SdbWireValue) -> Option<Quat> {
    if let SdbWireValue::ValueType { fields, .. } = v
        && fields.len() >= 4
    {
        return Some(Quat {
            x: fields[0].as_f32()?,
            y: fields[1].as_f32()?,
            z: fields[2].as_f32()?,
            w: fields[3].as_f32()?,
        });
    }
    None
}

async fn decode_wire_to_json(sess: &mut SdbSession<'_>, val: &SdbWireValue) -> Value {
    match val {
        SdbWireValue::StringId(sid) => sess
            .string_get_value(*sid)
            .await
            .map(Value::String)
            .unwrap_or_else(|_| json!({ "sdb_string_id": sid })),
        other => other.to_json(),
    }
}

async fn encode_json_for_type(
    sess: &mut SdbSession<'_>,
    root_domain: u32,
    target_type_id: Option<u32>,
    v: &Value,
) -> Result<SdbWireValue, String> {
    if let Some(s) = v.as_str() {
        let sid = sess.domain_create_string(root_domain, s).await?;
        return Ok(SdbWireValue::StringId(sid));
    }
    if let Some(tid) = target_type_id
        && let Ok(info) = sess.type_get_info(tid).await
    {
        match info.full_name.as_str() {
            "System.Single" => {
                if let Some(f) = v.as_f64() {
                    return Ok(SdbWireValue::F32(f as f32));
                }
            }
            "System.Double" => {
                if let Some(f) = v.as_f64() {
                    return Ok(SdbWireValue::F64(f));
                }
            }
            "System.Int32" | "System.Int16" | "System.SByte" | "System.Byte" | "System.UInt16" => {
                if let Some(i) = v.as_i64() {
                    return Ok(SdbWireValue::I32(i as i32));
                } else if let Some(f) = v.as_f64() {
                    return Ok(SdbWireValue::I32(f as i32));
                }
            }
            "System.UInt32" => {
                if let Some(u) = v.as_u64() {
                    return Ok(SdbWireValue::U32(u as u32));
                }
            }
            "System.Int64" => {
                if let Some(i) = v.as_i64() {
                    return Ok(SdbWireValue::I64(i));
                }
            }
            "System.UInt64" => {
                if let Some(u) = v.as_u64() {
                    return Ok(SdbWireValue::U64(u));
                }
            }
            "System.Boolean" => {
                if let Some(b) = v.as_bool() {
                    return Ok(SdbWireValue::Bool(b));
                }
            }
            _ => {}
        }
    }
    Ok(SdbWireValue::from_json(v))
}

/// Bit positions for `UnityEngine.InputSystem.LowLevel.GamepadButton` in `GamepadState.buttons`.
fn unity_gamepad_button_bit(lower: &str) -> Option<u32> {
    match lower {
        "dpad_up" | "up" => Some(1 << 0),
        "dpad_down" | "down" => Some(1 << 1),
        "dpad_left" | "left" => Some(1 << 2),
        "dpad_right" | "right" => Some(1 << 3),
        "y" | "north" | "triangle" => Some(1 << 4),
        "b" | "east" | "circle" => Some(1 << 5),
        "a" | "south" | "cross" => Some(1 << 6),
        "x" | "west" | "square" => Some(1 << 7),
        "ls" | "l3" | "leftstick" | "left_stick" => Some(1 << 8),
        "rs" | "r3" | "rightstick" | "right_stick" => Some(1 << 9),
        "lb" | "l1" | "leftshoulder" | "left_bumper" => Some(1 << 10),
        "rb" | "r1" | "rightshoulder" | "right_bumper" => Some(1 << 11),
        "start" | "menu" | "options" => Some(1 << 12),
        "select" | "back" | "view" | "share" => Some(1 << 13),
        _ => None,
    }
}

fn classify_unity_ui_component(components: &[String]) -> Option<(&'static str, Vec<String>)> {
    for c in components {
        match c.as_str() {
            "Button" => return Some(("button", vec!["click".into(), "focus".into()])),
            "Toggle" => return Some(("checkbox", vec!["click".into(), "focus".into()])),
            "InputField" | "TMP_InputField" => {
                return Some(("textbox", vec!["focus".into(), "set_value".into()]));
            }
            "Slider" | "Scrollbar" => return Some(("slider", vec!["focus".into()])),
            "Dropdown" | "TMP_Dropdown" => {
                return Some(("combobox", vec!["click".into(), "focus".into()]));
            }
            "Text" | "TextMeshProUGUI" => return Some(("label", vec![])),
            "UIDocument" => return Some(("panel", vec!["focus".into()])),
            _ => {}
        }
    }
    None
}
