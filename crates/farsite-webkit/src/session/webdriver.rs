//! W3C WebDriver fallback transport and capabilities.

use super::{WebKitNetworkEntry, WebKitStorageState, wd_key_value};
use crate::{
    inspector::Page,
    pipe::transport,
    transport::{WebDriverClient, WebKitError},
};
use farsite_net::MockRule;
use farsite_proto::{EmulateConfig, HttpPolicy, InterceptAction, InterceptStage, MouseOp};
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

pub(super) enum Backend {
    Inspector(Arc<Page>),
    Driver(Box<Driver>),
}

impl Backend {
    pub(super) fn page(&self) -> Option<&Arc<Page>> {
        match self {
            Self::Inspector(page) => Some(page),
            Self::Driver(_) => None,
        }
    }

    pub(super) fn driver(&self) -> Result<&Driver, WebKitError> {
        match self {
            Self::Driver(driver) => Ok(driver),
            Self::Inspector(_) => Err(transport("operation requires the WebDriver backend")),
        }
    }
}

pub(super) struct Driver {
    client: WebDriverClient,
    session_id: String,
    shared: Arc<DriverSession>,
    handle: Mutex<Option<String>>,
    pointer: Mutex<(i32, i32)>,
    unsupported_headers: Mutex<bool>,
    pub(super) emulation: Mutex<EmulateConfig>,
    frames: Mutex<std::collections::HashMap<u64, Vec<FrameHop>>>,
    next_frame: Mutex<u64>,
    exchange_ids: Mutex<std::collections::HashMap<(String, u64), u64>>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize)]
struct FrameHop {
    owner: u64,
    document: String,
}

#[derive(Default)]
struct DriverSession {
    blocked: Mutex<bool>,
    handles: Mutex<HashSet<String>>,
    adopted: Mutex<HashSet<String>>,
    // Window selection and the following command are one operation on the shared session.
    active: tokio::sync::Mutex<Option<String>>,
}

impl Driver {
    pub(super) fn new(client: WebDriverClient, session_id: String) -> Self {
        Self {
            client,
            session_id,
            shared: Arc::default(),
            handle: Mutex::default(),
            pointer: Mutex::default(),
            unsupported_headers: Mutex::default(),
            emulation: Mutex::default(),
            frames: Mutex::default(),
            next_frame: Mutex::new(1),
            exchange_ids: Mutex::default(),
        }
    }

    fn ensure_allowed(&self) -> Result<(), WebKitError> {
        if *self.shared.blocked.lock().unwrap() {
            return Err(transport(
                "restrictive HTTP policy is unsupported on WebDriver; session closed",
            ));
        }
        if *self.unsupported_headers.lock().unwrap() {
            return Err(transport(
                "request headers before navigation require the inspector backend",
            ));
        }
        Ok(())
    }

    pub(super) fn set_required_headers(&self, headers: &[(String, String)]) {
        *self.unsupported_headers.lock().unwrap() = !headers.is_empty();
    }

    pub(super) async fn block(&self) {
        *self.shared.blocked.lock().unwrap() = true;
        let _active = self.shared.active.lock().await;
        let _ = self.client.delete_session(&self.session_id).await;
    }

    async fn select_window(
        &self,
    ) -> Result<tokio::sync::MutexGuard<'_, Option<String>>, WebKitError> {
        let mut active = self.shared.active.lock().await;
        self.ensure_allowed()?;
        let handle = self.handle.lock().unwrap().clone();
        if handle.is_some() && handle != *active {
            self.client
                .post(&self.session_id, "/window", json!({"handle":handle}))
                .await?;
            *active = handle;
        }
        Ok(active)
    }

    pub(super) async fn post(&self, path: &str, body: Value) -> Result<Value, WebKitError> {
        let _active = self.select_window().await?;
        self.client.post(&self.session_id, path, body).await
    }

    pub(super) async fn get(&self, path: &str) -> Result<Value, WebKitError> {
        let _active = self.select_window().await?;
        self.client.get(&self.session_id, path).await
    }

    pub(super) async fn delete(&self, path: &str) -> Result<Value, WebKitError> {
        let _active = self.select_window().await?;
        self.client.delete(&self.session_id, path).await
    }

    pub(super) async fn close(&self) {
        *self.unsupported_headers.lock().unwrap() = false;
        let handle = self.handle.lock().unwrap().clone();
        if let Ok(mut active) = self.select_window().await {
            let remaining = {
                let mut adopted = self.shared.adopted.lock().unwrap();
                if let Some(handle) = &handle {
                    adopted.remove(handle);
                }
                adopted.len()
            };
            if remaining == 0 {
                let _ = self.client.delete_session(&self.session_id).await;
            } else {
                let _ = self.client.delete(&self.session_id, "/window").await;
                *active = None;
            }
        }
    }

    pub(super) async fn adopt(&self, handle: &str) -> Result<Self, WebKitError> {
        let handles = self.get("/window/handles").await?;
        if !handles
            .as_array()
            .is_some_and(|items| items.iter().any(|v| v.as_str() == Some(handle)))
            || !self
                .shared
                .adopted
                .lock()
                .unwrap()
                .insert(handle.to_string())
        {
            return Err(transport("popup window is unavailable or already adopted"));
        }
        Ok(Self {
            client: self.client.clone(),
            session_id: self.session_id.clone(),
            shared: self.shared.clone(),
            handle: Mutex::new(Some(handle.to_string())),
            pointer: Mutex::default(),
            unsupported_headers: Mutex::default(),
            emulation: Mutex::new(self.emulation.lock().unwrap().clone()),
            frames: Mutex::default(),
            next_frame: Mutex::new(1),
            exchange_ids: Mutex::default(),
        })
    }

    pub(super) async fn execute_sync(&self, script: &str) -> Result<Value, WebKitError> {
        self.post("/execute/sync", json!({"script":script,"args":[]}))
            .await
    }

    pub(super) async fn document_token(
        &self,
        install: bool,
    ) -> Result<Option<String>, WebKitError> {
        let script = if install {
            "return globalThis.__farsiteWebDriverDocument ||= String(performance.timeOrigin) + ':' + Math.random()"
        } else {
            "return globalThis.__farsiteWebDriverDocument || null"
        };
        Ok(self.execute_sync(script).await?.as_str().map(str::to_owned))
    }

    pub(super) async fn eval(&self, expression: &str) -> Result<String, WebKitError> {
        let expr = json!(expression);
        let script = format!(
            "const done=arguments[arguments.length-1]; Promise.resolve().then(() => (0,eval)({expr})).then(r=>{{let value; if(r===undefined) value='undefined'; else if(typeof r==='string') value=r; else {{try{{value=JSON.stringify(r)}}catch(_){{value=String(r)}}}} done({{ok:true,value:value===undefined?String(r):value}});}}).catch(e=>done({{ok:false,message:String(e)}}));"
        );
        let value = self
            .post("/execute/async", json!({"script":script,"args":[]}))
            .await?;
        if value["ok"] == true
            && let Some(result) = value["value"].as_str()
        {
            return Ok(result.to_string());
        }
        Err(WebKitError::Protocol {
            error: "javascript error".into(),
            message: value["message"]
                .as_str()
                .unwrap_or("malformed evaluation result")
                .to_string(),
        })
    }

    fn frame_expression(route: &[FrameHop], expression: &str) -> String {
        let route = json!(route);
        let expr = json!(expression);
        format!(
            "(()=>{{let w=window;for(const hop of {route}){{const owner=w.__farsiteResolveElement(hop.owner);if(!owner||!owner.isConnected||!owner.contentWindow)throw new Error('frame detached');w=owner.contentWindow;if(w.__farsiteWebDriverDocument!==hop.document)throw new Error('frame document changed');}}return w.eval({expr});}})()"
        )
    }

    pub(super) async fn eval_in_frame(
        &self,
        frame: u64,
        expression: &str,
    ) -> Result<String, WebKitError> {
        let route = self
            .frames
            .lock()
            .unwrap()
            .get(&frame)
            .cloned()
            .ok_or_else(|| transport("unknown or inaccessible WebDriver frame"))?;
        self.eval(&Self::frame_expression(&route, expression)).await
    }

    pub(super) async fn collect_frames(
        &self,
        main: &farsite_runtime::FrameSnapshotPayload,
        generation: u64,
    ) -> Vec<(u64, f32, f32, farsite_runtime::FrameSnapshotPayload)> {
        let old_routes = self.frames.lock().unwrap().clone();
        let mut routes = std::collections::HashMap::new();
        let mut children = Vec::new();
        let mut pending: Vec<_> = main
            .iframe_rects
            .iter()
            .filter_map(|r| Some((0, r.owner_node_id?, Vec::new())))
            .collect();
        while let Some((parent, owner, route)) = pending.pop() {
            let (_, local) = farsite_runtime::split_frame_node_id(owner);
            // A same-origin owner supplies the actual window. Cross-origin frames are
            // represented in the snapshot but cannot be evaluated via this fallback.
            let preload = json!(farsite_runtime::PRELOAD_SCRIPT);
            let install = format!(
                "(()=>{{const e=globalThis.__farsiteResolveElement({local});if(!e||!e.isConnected||!e.contentWindow)throw new Error('frame detached');const w=e.contentWindow;w.eval({preload});return w.__farsiteWebDriverDocument ||= String(w.performance.timeOrigin)+':'+w.Math.random();}})()"
            );
            let Ok(document) = self.eval(&Self::frame_expression(&route, &install)).await else {
                continue;
            };
            let mut route = route;
            route.push(FrameHop {
                owner: local,
                document,
            });
            let id = old_routes
                .iter()
                .find(|(_, old)| **old == route)
                .map(|(id, _)| *id)
                .unwrap_or_else(|| {
                    let mut next = self.next_frame.lock().unwrap();
                    let id = *next;
                    *next += 1;
                    id
                });
            let expr = farsite_runtime::collect_snapshot_expr(
                id,
                0.0,
                0.0,
                generation,
                id * farsite_runtime::FRAME_ID_STRIDE,
            );
            let Ok(raw) = self.eval(&Self::frame_expression(&route, &expr)).await else {
                continue;
            };
            let Ok(mut payload) = farsite_runtime::decode_frame_snapshot(&raw) else {
                continue;
            };
            payload.parent_frame_id = Some(parent);
            payload.owner_node_id = Some(owner);
            pending.extend(
                payload
                    .iframe_rects
                    .iter()
                    .filter_map(|r| Some((id, r.owner_node_id?, route.clone()))),
            );
            routes.insert(id, route);
            children.push((id, 0.0, 0.0, payload));
        }
        *self.frames.lock().unwrap() = routes;
        children
    }

    pub(super) async fn network_history(&self) -> Result<Vec<WebKitNetworkEntry>, WebKitError> {
        let document = self
            .document_token(false)
            .await?
            .ok_or_else(|| transport("WebDriver document changed"))?;
        let raw = self
            .eval("JSON.stringify(globalThis.__farsiteWkNet || [])")
            .await?;
        let mut entries: Vec<WebKitNetworkEntry> =
            serde_json::from_str(&raw).map_err(|e| transport(e.to_string()))?;
        if self.document_token(false).await?.as_ref() != Some(&document) {
            return Err(transport(
                "WebDriver document changed during network collection",
            ));
        }
        // The runtime log counter restarts on navigation. Assign session-local IDs
        // so an old exchange ID can never resolve to a new document's response.
        let mut ids = self.exchange_ids.lock().unwrap();
        for entry in &mut entries {
            let next = ids.len() as u64 + 1;
            entry.id = *ids.entry((document.clone(), entry.id)).or_insert(next);
        }
        Ok(entries)
    }

    pub(super) async fn install_network(
        &self,
        policy: &HttpPolicy,
        rules: &[MockRule],
        headers: &[(String, String)],
    ) -> Result<(), WebKitError> {
        validate_network(policy, rules, headers)?;
        let requests: Vec<_> = rules.iter().filter(|m| m.stage == InterceptStage::Request)
            .map(|m| json!({"url_pattern":m.url_pattern,"action":m.action,"status":m.status_override.unwrap_or(m.status),
                "content_type":m.content_type,"body":std::str::from_utf8(&m.body).expect("validated UTF-8")})).collect();
        let responses: Vec<_> = rules.iter().filter(|m| m.stage == InterceptStage::Response)
            .map(|m| {
                let replace = if m.action == InterceptAction::Continue { None } else {
                    m.replace_body.as_deref().or_else(|| (!m.body.is_empty() && m.patch_json.is_none()).then(|| std::str::from_utf8(&m.body).expect("validated UTF-8")))
                };
                // The shared fetch shim treats numeric 200 as its legacy no-override sentinel.
                // Response converts a string status to the requested number, including 200.
                json!({"url_pattern":m.url_pattern,"status":m.status_override.map(|status|status.to_string()),
                    "replace_body":replace,"patch_json":if m.action==InterceptAction::Continue {None} else {m.patch_json.as_deref()},"set_headers":m.extra_headers})
            }).collect();
        self.execute_sync(&format!(
            "globalThis.__farsiteSetRequestRules({});globalThis.__farsiteSetResponseRules({});",
            json!(requests),
            json!(responses)
        ))
        .await?;
        Ok(())
    }

    pub(super) async fn initialize_handles(&self) {
        if let Ok(current) = self.get("/window").await
            && let Some(handle) = current.as_str()
        {
            *self.handle.lock().unwrap() = Some(handle.to_string());
            *self.shared.active.lock().await = Some(handle.to_string());
            self.shared
                .adopted
                .lock()
                .unwrap()
                .insert(handle.to_string());
            self.shared
                .handles
                .lock()
                .unwrap()
                .insert(handle.to_string());
        }
        if let Ok(value) = self.get("/window/handles").await {
            self.shared.handles.lock().unwrap().extend(
                value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_owned)),
            );
        }
    }

    pub(super) async fn drain_popups(&self) -> Vec<String> {
        let Ok(value) = self.get("/window/handles").await else {
            return Vec::new();
        };
        let mut known = self.shared.handles.lock().unwrap();
        value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|handle| known.insert((*handle).to_string()))
            .map(str::to_owned)
            .collect()
    }

    pub(super) async fn actions(&self, actions: Value) -> Result<(), WebKitError> {
        self.post("/actions", json!({"actions": actions})).await?;
        Ok(())
    }

    pub(super) async fn key_event(&self, kind: &str, key: &str) -> Result<(), WebKitError> {
        self.actions(
            json!([{"type":"key","id":"kbd","actions":[{"type":kind,"value":wd_key_value(key)}]}]),
        )
        .await
    }

    pub(super) async fn type_focused(&self, text: &str) -> Result<(), WebKitError> {
        let mut actions = Vec::new();
        for ch in text.chars() {
            actions.push(json!({"type":"keyDown","value":ch.to_string()}));
            actions.push(json!({"type":"keyUp","value":ch.to_string()}));
        }
        self.actions(json!([{"type":"key","id":"kbd","actions":actions}]))
            .await
    }

    pub(super) async fn mouse(&self, op: &MouseOp) -> Result<(), WebKitError> {
        let button_code = |b: &str| match b.to_ascii_lowercase().as_str() {
            "right" => 2,
            "middle" => 1,
            _ => 0,
        };
        let pointer_move = |x: f32, y: f32| json!({"type":"pointerMove","origin":"viewport","x":x.round() as i32,"y":y.round() as i32,"duration":0});
        let (seq, position) = match op {
            MouseOp::Move { x, y } => (vec![pointer_move(*x, *y)], Some((*x, *y))),
            MouseOp::Down { button } => (
                vec![json!({"type":"pointerDown","button":button_code(button)})],
                None,
            ),
            MouseOp::Up { button } => (
                vec![json!({"type":"pointerUp","button":button_code(button)})],
                None,
            ),
            MouseOp::Click {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                for key in modifiers {
                    self.key_event("keyDown", key).await?;
                }
                let result = self.click(*x, *y, button_code(button), *click_count).await;
                for key in modifiers.iter().rev() {
                    self.key_event("keyUp", key).await?;
                }
                return result;
            }
            MouseOp::DoubleClick { x, y, button } => {
                return self.click(*x, *y, button_code(button), 2).await;
            }
            MouseOp::Wheel { dx, dy } => {
                let (x, y) = *self.pointer.lock().unwrap();
                return self.actions(json!([{"type":"wheel","id":"wheel","actions":[{"type":"scroll","x":x,"y":y,"deltaX":dx,"deltaY":dy,"duration":0}]}])).await;
            }
        };
        self.actions(json!([{"type":"pointer","id":"mouse","parameters":{"pointerType":"mouse"},"actions":seq}])).await?;
        if let Some((x, y)) = position {
            *self.pointer.lock().unwrap() = (x.round() as i32, y.round() as i32);
        }
        Ok(())
    }

    pub(super) async fn swipe(
        &self,
        from: (f32, f32),
        to: (f32, f32),
        steps: u8,
    ) -> Result<(), WebKitError> {
        let point = |x: f32, y: f32| json!({"type":"pointerMove","origin":"viewport","x":x.round() as i32,"y":y.round() as i32,"duration":20});
        let mut seq = vec![
            point(from.0, from.1),
            json!({"type":"pointerDown","button":0}),
        ];
        for i in 1..=steps.max(1) {
            let t = f32::from(i) / f32::from(steps.max(1));
            seq.push(point(
                from.0 + (to.0 - from.0) * t,
                from.1 + (to.1 - from.1) * t,
            ));
        }
        seq.push(json!({"type":"pointerUp","button":0}));
        self.actions(json!([{"type":"pointer","id":"touch","parameters":{"pointerType":"touch"},"actions":seq}])).await
    }

    async fn click(&self, x: f32, y: f32, button: u8, count: u8) -> Result<(), WebKitError> {
        let mut seq = vec![
            json!({"type":"pointerMove","origin":"viewport","x":x.round() as i32,"y":y.round() as i32,"duration":0}),
        ];
        for _ in 0..count.max(1) {
            seq.push(json!({"type":"pointerDown","button":button}));
            seq.push(json!({"type":"pointerUp","button":button}));
        }
        self.actions(json!([{"type":"pointer","id":"mouse","parameters":{"pointerType":"mouse"},"actions":seq}])).await?;
        *self.pointer.lock().unwrap() = (x.round() as i32, y.round() as i32);
        Ok(())
    }
}

pub(super) fn validate_storage(storage: &WebKitStorageState) -> Result<(), WebKitError> {
    if storage.origin.is_empty()
        && (!storage.cookies.is_empty()
            || !storage.local_storage.is_empty()
            || !storage.session_storage.is_empty())
    {
        return Err(transport(
            "originless storage restoration is unsupported on WebDriver",
        ));
    }
    if !storage.origins.is_empty() {
        return Err(transport(
            "multi-origin storage restoration requires the inspector backend",
        ));
    }
    Ok(())
}

pub(super) fn validate_network(
    policy: &HttpPolicy,
    rules: &[MockRule],
    headers: &[(String, String)],
) -> Result<(), WebKitError> {
    if !policy.is_empty() {
        return Err(transport(
            "restrictive HTTP policy requires the inspector backend; unsupported on WebDriver",
        ));
    }
    if !headers.is_empty() {
        return Err(transport(
            "request headers before navigation require the inspector backend",
        ));
    }
    for rule in rules {
        if std::str::from_utf8(&rule.body).is_err() {
            return Err(transport(
                "binary route payload requires native interception; unsupported on WebDriver",
            ));
        }
        if rule.strict_unmatched_abort
            || rule.delay_ms != 0
            || (rule.stage == InterceptStage::Request && !rule.extra_headers.is_empty())
            || rule.method.is_some()
            || rule.body_contains.is_some()
            || rule.rewrite_url.is_some()
            || rule.rewrite_method.is_some()
            || rule.rewrite_post_data.is_some()
            || rule.times.is_some()
            || rule.fallback
            || !rule.ignore_params.is_empty()
            || (rule.stage == InterceptStage::Response && rule.action == InterceptAction::Abort)
        {
            return Err(transport(
                "route requires native interception; unsupported on WebDriver",
            ));
        }
    }
    Ok(())
}
