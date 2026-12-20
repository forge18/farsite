//! WebKit pointer and keyboard input, uploads, and scrolling.

use super::{WebKitTab, diag_err, wd_key_value};
use crate::transport::WebKitError;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, MouseOp, Rect, RegionId, RegionKind, RegionSummary,
    SemanticDiff, SnapshotRef, TouchOp,
};
use farsite_semantic::{
    SemanticOptions, compute_diff_from_snapshot, validate_action_target_in_snapshot,
};
use serde_json::json;
use std::time::Duration;

impl WebKitTab {
    pub async fn act(
        &mut self,
        target: SnapshotRef,
        action: &ActionOp,
        _settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<SemanticDiff, ActionDiagnostic> {
        if let Some(page) = &self.page
            && page.state.lock().unwrap().epoch != self.snapshot.doc_epoch
        {
            return Err(diag_err(
                DiagnosticCode::StaleRef,
                format!("ref {target} belongs to an earlier WebKit document"),
            ));
        }
        let node = validate_action_target_in_snapshot(&self.snapshot, target, action)?;
        let before_graph = self.graph.clone();
        let before_url = self.url.clone();
        let nid = node.id;
        let (frame, local) = farsite_runtime::split_frame_node_id(nid);
        let offset = self
            .snapshot
            .frames
            .iter()
            .find(|f| f.frame_id == frame)
            .map(|f| (f.offset_x, f.offset_y))
            .unwrap_or_default();
        if let Some(page) = &self.page {
            page.state.lock().unwrap().last_dialog = None;
        }
        *self.last_dialog.lock().unwrap() = None;
        let rect = node.rect.unwrap_or(Rect {
            x: 10.0,
            y: 10.0,
            width: 20.0,
            height: 20.0,
        });
        let mut cx = (rect.x + rect.width * 0.5).round() as i32;
        let mut cy = (rect.y + rect.height * 0.5).round() as i32;
        let mut base_x = rect.x;
        let mut base_y = rect.y;
        let pointer_action = matches!(
            action,
            ActionOp::Click { .. }
                | ActionOp::ClickAt { .. }
                | ActionOp::Tap
                | ActionOp::DoubleClick
                | ActionOp::RightClick
                | ActionOp::Hover
                | ActionOp::DragTo { .. }
                | ActionOp::Swipe { .. }
                | ActionOp::Check
                | ActionOp::Uncheck
        );
        if pointer_action {
            let location = self
                .eval_node(nid, &farsite_runtime::locate_node_js(local))
                .await
                .ok()
                .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok());
            if let Some(loc) = location
                && let (Some(lx), Some(ly)) = (loc["x"].as_f64(), loc["y"].as_f64())
            {
                cx = (lx + f64::from(offset.0)).round() as i32;
                cy = (ly + f64::from(offset.1)).round() as i32;
                base_x = loc["left"]
                    .as_f64()
                    .map(|v| v as f32 + offset.0)
                    .unwrap_or(rect.x);
                base_y = loc["top"]
                    .as_f64()
                    .map(|v| v as f32 + offset.1)
                    .unwrap_or(rect.y);
            } else if self.page.is_some() {
                return Err(diag_err(
                    DiagnosticCode::Detached,
                    format!("ref {target} no longer has a live layout rectangle"),
                ));
            }
            let forced = matches!(
                action,
                ActionOp::Click { force: true, .. } | ActionOp::ClickAt { force: true, .. }
            );
            if self.page.is_some() && !forced {
                let (x, y) = match action {
                    ActionOp::ClickAt { x, y, .. } => {
                        (base_x + *x - offset.0, base_y + *y - offset.1)
                    }
                    _ => (cx as f32 - offset.0, cy as f32 - offset.1),
                };
                let hit=self.eval_node(nid,&format!("(()=>{{const e=globalThis.__farsiteNodeById({local});if(!e||!e.isConnected)return false;const roots=[];for(let r=e.getRootNode();r.host;r=r.host.getRootNode())roots.unshift(r);let hit=document.elementFromPoint({x},{y});for(const r of roots){{if(hit!==r.host)return false;hit=r.elementFromPoint({x},{y});}}return hit===e||e.contains(hit);}})()")).await;
                if !hit.is_ok_and(|value| value == "true") {
                    return Err(diag_err(
                        DiagnosticCode::Occluded,
                        format!("ref {target} is no longer the hit target"),
                    ));
                }
            }
        }

        if matches!(
            action,
            ActionOp::Click { trial: true, .. } | ActionOp::ClickAt { trial: true, .. }
        ) {
            return Ok(compute_diff_from_snapshot(
                &self.snapshot,
                &before_graph,
                &self.graph,
                &before_url,
            ));
        }
        let res: Result<(), WebKitError> = match action {
            ActionOp::Click {
                button,
                click_count,
                modifiers,
                ..
            } => {
                self.mouse(&MouseOp::Click {
                    x: cx as f32,
                    y: cy as f32,
                    button: button.clone().unwrap_or_else(|| "left".into()),
                    click_count: click_count.unwrap_or(1),
                    modifiers: modifiers.clone(),
                })
                .await
            }
            ActionOp::Tap if self.page.is_none() => self.wd_click(cx, cy, 0, 1).await,
            ActionOp::Tap => self
                .touch(&TouchOp::Tap {
                    x: cx as f32,
                    y: cy as f32,
                })
                .await
                .map(|_| ()),
            ActionOp::ClickAt {
                x,
                y,
                button,
                click_count,
                modifiers,
                ..
            } => {
                self.mouse(&MouseOp::Click {
                    x: base_x + *x,
                    y: base_y + *y,
                    button: button.clone().unwrap_or_else(|| "left".into()),
                    click_count: click_count.unwrap_or(1),
                    modifiers: modifiers.clone(),
                })
                .await
            }
            ActionOp::DoubleClick => self.wd_click(cx, cy, 0, 2).await,
            ActionOp::RightClick => self.wd_click(cx, cy, 2, 1).await,
            ActionOp::Hover => {
                self.mouse(&MouseOp::Move {
                    x: cx as f32,
                    y: cy as f32,
                })
                .await
            }
            ActionOp::Focus | ActionOp::Blur => {
                let verb = if matches!(action, ActionOp::Focus) {
                    "focus"
                } else {
                    "blur"
                };
                self.eval_node(
                    nid,
                    &format!("globalThis.__farsiteNodeById({local}).{verb}()"),
                )
                .await
                .map(|_| ())
            }
            ActionOp::Check | ActionOp::Uncheck => {
                let expected = matches!(action, ActionOp::Check);
                match self
                    .eval_node(
                        nid,
                        &format!("String(globalThis.__farsiteNodeById({local}).checked)"),
                    )
                    .await
                {
                    Ok(value) if value == expected.to_string() => Ok(()),
                    Ok(_) => self.wd_click(cx, cy, 0, 1).await,
                    Err(e) => Err(e),
                }
            }
            ActionOp::Type { text, clear } => self.type_node(nid, local, text, *clear).await,
            ActionOp::Press { key } => self.press_key(key).await,
            ActionOp::KeyDown { key } => self.key_event("keyDown", key).await,
            ActionOp::KeyUp { key } => self.key_event("keyUp", key).await,
            ActionOp::Select { value } => {
                self.select_values(nid, local, std::slice::from_ref(value))
                    .await
            }
            ActionOp::SelectMultiple { values } => self.select_values(nid, local, values).await,
            ActionOp::Scroll { dx, dy } => self.scroll_page(*dx, *dy).await,
            ActionOp::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } => {
                self.wd_drag(
                    from_x.round() as i32,
                    from_y.round() as i32,
                    to_x.round() as i32,
                    to_y.round() as i32,
                )
                .await
            }
            ActionOp::DragTo { target: dst } => {
                let dst_rect = self
                    .snapshot
                    .nodes
                    .iter()
                    .find(|n| n.id == dst.node_id)
                    .and_then(|n| n.rect)
                    .unwrap_or(rect);
                self.wd_drag(
                    cx,
                    cy,
                    (dst_rect.x + dst_rect.width * 0.5).round() as i32,
                    (dst_rect.y + dst_rect.height * 0.5).round() as i32,
                )
                .await
            }
            ActionOp::Swipe { dx, dy, .. } => self.wd_drag(cx, cy, cx + dx, cy + dy).await,
            ActionOp::Upload { path } => self.upload_files(nid, std::slice::from_ref(path)).await,
            ActionOp::UploadFiles { paths } => self.upload_files(nid, paths).await,
        };
        let mut dialog_msg = self.handle_pending_alert().await;
        if let Err(e) = res {
            return Err(diag_err(DiagnosticCode::Detached, e.to_string()));
        }
        if self.page.is_some() {
            self.wait_for_navigation(None)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            dialog_msg = self.handle_pending_alert().await;
        } else if dialog_msg.is_none()
            && matches!(
                action,
                ActionOp::Click { .. }
                    | ActionOp::ClickAt { .. }
                    | ActionOp::Tap
                    | ActionOp::DoubleClick
                    | ActionOp::Press { .. }
            )
        {
            tokio::time::sleep(Duration::from_millis(60)).await;
            let deadline =
                tokio::time::Instant::now() + _settle_timeout.min(Duration::from_secs(8));
            while tokio::time::Instant::now() < deadline {
                if let Some(m) = self.handle_pending_alert().await {
                    dialog_msg = Some(m);
                    break;
                }
                if let Ok(state) = self
                    .eval("JSON.stringify({rs:document.readyState,pending:Boolean(globalThis.__farsiteNavPending),tok:Boolean(globalThis.__farsiteNavToken)})")
                    .await
                    && let Ok(v) = serde_json::from_str::<serde_json::Value>(&state)
                {
                    let ready = v["rs"].as_str() == Some("complete");
                    let pending = v["pending"].as_bool().unwrap_or(false);
                    let same_doc = v["tok"].as_bool().unwrap_or(false);
                    // Wait for the old document to unload when a real non-prevented form submit
                    // or link navigation is in flight; otherwise settle as soon as readyState is complete.
                    if ready && (!pending || !same_doc) {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
        }
        self.refresh_snapshot(sem_opts)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let mut diff =
            compute_diff_from_snapshot(&self.snapshot, &before_graph, &self.graph, &before_url);
        if let Some(msg) = dialog_msg {
            diff.dialogs_opened.push(RegionSummary {
                id: RegionId(0),
                kind: RegionKind::Dialog,
                label: Some(msg),
                interactive_count: 0,
                hint: None,
            });
        }
        Ok(diff)
    }

    async fn type_node(
        &mut self,
        nid: u64,
        local: u64,
        text: &str,
        clear: bool,
    ) -> Result<(), WebKitError> {
        self.eval_node(
            nid,
            &format!("globalThis.__farsiteNodeById({local}).focus()"),
        )
        .await?;
        if clear {
            // Select the editable text through DOM selection, then use native keyboard input.
            self.eval_node(nid,&format!("(()=>{{const el=globalThis.__farsiteNodeById({local}); if(el.isContentEditable){{const r=document.createRange();r.selectNodeContents(el);const s=getSelection();s.removeAllRanges();s.addRange(r);}}else if(el.select)el.select();}})()")).await?;
            if self.page.is_none() || text.is_empty() {
                self.press_key("Backspace").await?;
            }
        }
        self.type_focused(text).await
    }

    async fn select_values(
        &mut self,
        nid: u64,
        local: u64,
        values: &[String],
    ) -> Result<(), WebKitError> {
        let values = json!(values);
        self.eval_node(nid,&format!("(()=>{{const el=globalThis.__farsiteNodeById({local});for(const o of el.options)o.selected={values}.includes(o.value);el.dispatchEvent(new Event('input',{{bubbles:true}}));el.dispatchEvent(new Event('change',{{bubbles:true}}));}})()")).await?;
        Ok(())
    }

    async fn upload_files(&mut self, nid: u64, paths: &[String]) -> Result<(), WebKitError> {
        let (frame, local) = farsite_runtime::split_frame_node_id(nid);
        if let Some(page) = &self.page {
            let (target, context) = if frame == 0 {
                (page.state.lock().unwrap().target.clone(), None)
            } else {
                let (target, context) = self.frame_context(frame).await?;
                (target, Some(context))
            };
            let obj = page
                .evaluate_on_target(
                    &target,
                    &format!("globalThis.__farsiteNodeById({local})"),
                    context,
                    false,
                )
                .await?;
            let object = obj["objectId"]
                .as_str()
                .ok_or_else(|| crate::pipe::transport("file input detached"))?;
            return page.set_files(&target, object, paths).await;
        }
        use base64::Engine as _;
        let mut files_meta = Vec::with_capacity(paths.len());
        for p in paths {
            let norm = farsite_proto::normalize_os_path(p);
            let name = norm
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file.bin");
            let bytes =
                std::fs::read(&norm).map_err(|e| crate::pipe::transport(format!("{p}: {e}")))?;
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            files_meta.push(json!({ "name": name, "b64": b64 }));
        }
        let meta_json = json!(files_meta);
        self.eval_node(nid,&format!(
            "(() => {{ const el = globalThis.__farsiteNodeById({local}); const dt = new DataTransfer(); for (const f of {meta_json}) {{ const raw = atob(f.b64); const u8 = new Uint8Array(raw.length); for (let i = 0; i < raw.length; i++) u8[i] = raw.charCodeAt(i); dt.items.add(new File([u8], f.name)); }} el.files = dt.files; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); }})()"
        )).await?;
        Ok(())
    }

    async fn wd_click(&self, x: i32, y: i32, button: u8, count: u8) -> Result<(), WebKitError> {
        if self.page.is_some() {
            return self
                .inspector_click(
                    x,
                    y,
                    ["left", "middle", "right"]
                        .get(button as usize)
                        .copied()
                        .unwrap_or("left"),
                    count,
                    &[],
                )
                .await;
        }
        let mut seq = vec![json!({
            "type": "pointerMove",
            "origin": "viewport",
            "x": x,
            "y": y,
            "duration": 0
        })];
        for _ in 0..count {
            seq.push(json!({ "type": "pointerDown", "button": button }));
            seq.push(json!({ "type": "pointerUp", "button": button }));
        }
        let _ = self
            .client
            .post(
                &self.session_id,
                "/actions",
                json!({
                    "actions": [{
                        "type": "pointer",
                        "id": "mouse",
                        "parameters": { "pointerType": "mouse" },
                        "actions": seq
                    }]
                }),
            )
            .await?;
        Ok(())
    }

    async fn wd_drag(&self, x0: i32, y0: i32, x1: i32, y1: i32) -> Result<(), WebKitError> {
        if self.page.is_some() {
            self.mouse(&MouseOp::Move {
                x: x0 as f32,
                y: y0 as f32,
            })
            .await?;
            self.mouse(&MouseOp::Down {
                button: "left".into(),
            })
            .await?;
            let result = self
                .mouse(&MouseOp::Move {
                    x: x1 as f32,
                    y: y1 as f32,
                })
                .await;
            let release = self
                .mouse(&MouseOp::Up {
                    button: "left".into(),
                })
                .await;
            return result.and(release);
        }
        let _ = self
            .client
            .post(
                &self.session_id,
                "/actions",
                json!({
                    "actions": [{
                        "type": "pointer",
                        "id": "mouse",
                        "parameters": { "pointerType": "mouse" },
                        "actions": [
                            { "type": "pointerMove", "origin": "viewport", "x": x0, "y": y0, "duration": 0 },
                            { "type": "pointerDown", "button": 0 },
                            { "type": "pointerMove", "origin": "viewport", "x": x1, "y": y1, "duration": 50 },
                            { "type": "pointerUp", "button": 0 }
                        ]
                    }]
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn mouse(&self, op: &MouseOp) -> Result<(), WebKitError> {
        if self.page.is_some() {
            return self.inspector_mouse(op).await;
        }
        let btn_code = |b: &str| match b.to_ascii_lowercase().as_str() {
            "right" => 2,
            "middle" => 1,
            _ => 0,
        };
        let actions = match op {
            MouseOp::Move { x, y } => json!([{
                "type": "pointer",
                "id": "mouse",
                "parameters": { "pointerType": "mouse" },
                "actions": [{ "type": "pointerMove", "origin": "viewport", "x": x.round() as i32, "y": y.round() as i32, "duration": 0 }]
            }]),
            MouseOp::Down { button } => json!([{
                "type": "pointer",
                "id": "mouse",
                "parameters": { "pointerType": "mouse" },
                "actions": [{ "type": "pointerDown", "button": btn_code(button) }]
            }]),
            MouseOp::Up { button } => json!([{
                "type": "pointer",
                "id": "mouse",
                "parameters": { "pointerType": "mouse" },
                "actions": [{ "type": "pointerUp", "button": btn_code(button) }]
            }]),
            MouseOp::Click {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                let mut keys = Vec::new();
                for key in modifiers {
                    keys.push(json!({"type":"keyDown","value":wd_key_value(key)}));
                }
                let mut pointer = vec![
                    json!({"type":"pointerMove","origin":"viewport","x":x.round() as i32,"y":y.round() as i32,"duration":0}),
                ];
                for _ in 0..*click_count {
                    pointer.push(json!({"type":"pointerDown","button":btn_code(button)}));
                    pointer.push(json!({"type":"pointerUp","button":btn_code(button)}));
                }
                let mut actions = vec![
                    json!({"type":"pointer","id":"mouse","parameters":{"pointerType":"mouse"},"actions":pointer}),
                ];
                if !keys.is_empty() {
                    actions.push(json!({"type":"key","id":"kbd","actions":keys}));
                }
                json!(actions)
            }
            MouseOp::DoubleClick { x, y, button } => {
                return self
                    .wd_click(x.round() as i32, y.round() as i32, btn_code(button), 2)
                    .await;
            }
            MouseOp::Wheel { dx, dy } => json!([{
                "type": "wheel",
                "id": "wheel",
                "actions": [{ "type": "scroll", "x": 0, "y": 0, "deltaX": dx, "deltaY": dy }]
            }]),
        };
        let _ = self
            .client
            .post(&self.session_id, "/actions", json!({ "actions": actions }))
            .await?;
        Ok(())
    }

    pub async fn press_key(&self, key: &str) -> Result<(), WebKitError> {
        if self.page.is_some() {
            self.key_event("keyDown", key).await?;
            return self.key_event("keyUp", key).await;
        }
        let val = wd_key_value(key);
        let _ = self
            .client
            .post(
                &self.session_id,
                "/actions",
                json!({
                    "actions": [{
                        "type": "key",
                        "id": "kbd",
                        "actions": [
                            { "type": "keyDown", "value": val },
                            { "type": "keyUp", "value": val }
                        ]
                    }]
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn key_event(&self, kind: &str, key: &str) -> Result<(), WebKitError> {
        if self.page.is_some() {
            return self.inspector_key(kind, key).await;
        }
        let val = wd_key_value(key);
        let _ = self
            .client
            .post(
                &self.session_id,
                "/actions",
                json!({
                    "actions": [{
                        "type": "key",
                        "id": "kbd",
                        "actions": [{ "type": kind, "value": val }]
                    }]
                }),
            )
            .await?;
        Ok(())
    }

    pub async fn type_focused(&self, text: &str) -> Result<(), WebKitError> {
        if let Some(page) = &self.page {
            page.target("Page.insertText", json!({"text":text})).await?;
            return Ok(());
        }
        let mut acts = Vec::new();
        for ch in text.chars() {
            let s = ch.to_string();
            acts.push(json!({ "type": "keyDown", "value": s }));
            acts.push(json!({ "type": "keyUp", "value": s }));
        }
        let _ = self
            .client
            .post(
                &self.session_id,
                "/actions",
                json!({ "actions": [{ "type": "key", "id": "kbd", "actions": acts }] }),
            )
            .await?;
        Ok(())
    }

    pub async fn scroll_page(&mut self, dx: i32, dy: i32) -> Result<(), WebKitError> {
        let _ = self.eval(&format!("window.scrollBy({dx}, {dy})")).await?;
        Ok(())
    }

    pub async fn scroll_into_view(&mut self, target: SnapshotRef) -> Result<(), WebKitError> {
        let nid = target.node_id;
        let (_, local) = farsite_runtime::split_frame_node_id(nid);
        let _ = self
            .eval_node(nid,&format!(
                "(() => {{ const el = globalThis.__farsiteNodeById && globalThis.__farsiteNodeById({local}); if (el && el.scrollIntoView) el.scrollIntoView({{ block: 'center' }}); return Boolean(el); }})()"
            ))
            .await?;
        Ok(())
    }
}
