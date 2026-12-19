//! Trusted CDP input dispatch, element actions, pointer/touch gestures, and key chords.

use super::{ChromeTab, KeyDispatchMode, diag_err};
use crate::snapshot::split_frame_node_id;
use crate::transport::CdpError;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, MouseOp, SemanticDiff, SnapshotRef,
};
use farsite_semantic::{SemanticOptions, compute_diff_from_snapshot, validate_target_in_snapshot};
use serde_json::{Value, json};
use std::time::Duration;

impl ChromeTab {
    /// Fail-closed trusted CDP action returning an `O(changed)` [`SemanticDiff`].
    pub async fn act(
        &mut self,
        target: SnapshotRef,
        action: &ActionOp,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<SemanticDiff, ActionDiagnostic> {
        let raw_node = validate_target_in_snapshot(&self.last_snapshot, target)?;
        let frame_id = raw_node.frame_id;
        let (_, local_id) = split_frame_node_id(target.node_id);

        let (target_sid, frame_ox, frame_oy) = self.resolve_frame_session(frame_id).await;
        let before_graph = self.graph.clone();
        let prev_url = self.last_snapshot.url.clone();

        // Clear dirty mutation markers before dispatching the trusted input event.
        let _ = self
            .cdp
            .send(
                Some(&target_sid),
                "Runtime.evaluate",
                json!({ "expression": "globalThis.__farsiteClearDirty && globalThis.__farsiteClearDirty()" }),
            )
            .await;

        let loc_res = self
            .cdp
            .send(
                Some(&target_sid),
                "Runtime.evaluate",
                json!({
                    "expression": farsite_runtime::locate_node_js(local_id),
                    "returnByValue": true
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let loc_str = loc_res["result"]["value"].as_str().unwrap_or("null");
        let loc: Value = serde_json::from_str(loc_str).unwrap_or(Value::Null);
        if loc.is_null() {
            return Err(diag_err(
                DiagnosticCode::Detached,
                format!("ref {target} is no longer connected in DOM"),
            ));
        }

        let cx = loc["x"].as_f64().unwrap_or(0.0) + frame_ox as f64;
        let cy = loc["y"].as_f64().unwrap_or(0.0) + frame_oy as f64;
        let left = loc["left"].as_f64().unwrap_or(0.0) + frame_ox as f64;
        let top = loc["top"].as_f64().unwrap_or(0.0) + frame_oy as f64;

        match action {
            ActionOp::Click => {
                self.dispatch_mouse_click(cx, cy).await?;
            }
            ActionOp::ClickAt { x, y } => {
                self.dispatch_mouse_click(left + *x as f64, top + *y as f64)
                    .await?;
            }
            ActionOp::DoubleClick => {
                self.dispatch_mouse_double_click(cx, cy).await?;
            }
            ActionOp::RightClick => {
                self.dispatch_mouse_right_click(cx, cy).await?;
            }
            ActionOp::Hover => {
                self.cdp
                    .send(
                        Some(&self.session_id),
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseMoved",
                            "x": cx,
                            "y": cy,
                            "button": "none",
                            "clickCount": 0
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Focus => {
                let _ = self
                    .cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("globalThis.__farsiteFocusElement({local_id})"),
                            "returnByValue": true
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Blur => {
                let _ = self
                    .cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("globalThis.__farsiteBlurElement({local_id})"),
                            "returnByValue": true
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Check => {
                let _ = self
                    .cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": farsite_runtime::set_checked_js(local_id, true),
                            "returnByValue": true
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Uncheck => {
                let _ = self
                    .cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": farsite_runtime::set_checked_js(local_id, false),
                            "returnByValue": true
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::DragTo { target: dst_ref } => {
                let (dst_cx, dst_cy) = self.locate_ref_center(*dst_ref).await?;
                self.dispatch_mouse_drag(cx, cy, dst_cx, dst_cy, 10).await?;
            }
            ActionOp::Press { key } => {
                let _ = self
                    .cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("globalThis.__farsiteFocusElement({local_id})"),
                            "returnByValue": true
                        }),
                    )
                    .await;
                self.dispatch_key_chord(key, KeyDispatchMode::Press).await?;
            }
            ActionOp::KeyDown { key } => {
                let _ = self
                    .cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("globalThis.__farsiteFocusElement({local_id})"),
                            "returnByValue": true
                        }),
                    )
                    .await;
                self.dispatch_key_chord(key, KeyDispatchMode::Down).await?;
            }
            ActionOp::KeyUp { key } => {
                self.dispatch_key_chord(key, KeyDispatchMode::Up).await?;
            }
            ActionOp::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                steps,
            } => {
                self.dispatch_mouse_drag(
                    left + *from_x as f64,
                    top + *from_y as f64,
                    left + *to_x as f64,
                    top + *to_y as f64,
                    (*steps).max(2),
                )
                .await?;
            }
            ActionOp::Tap => {
                self.dispatch_touch_tap(cx, cy).await?;
            }
            ActionOp::Swipe { dx, dy, steps } => {
                self.dispatch_touch_swipe(cx, cy, *dx as f64, *dy as f64, (*steps).max(2))
                    .await?;
            }
            ActionOp::Type { text, clear } => {
                self.dispatch_mouse_click(cx, cy).await?;
                if *clear {
                    let _ = self
                        .cdp
                        .send(
                            Some(&target_sid),
                            "Runtime.evaluate",
                            json!({
                                "expression": farsite_runtime::set_value_js(local_id, "", true),
                                "returnByValue": true
                            }),
                        )
                        .await;
                }
                self.cdp
                    .send(
                        Some(&self.session_id),
                        "Input.insertText",
                        json!({ "text": text }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
                // Also dispatch change so form listeners fire cleanly.
                let _ = self
                    .cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("(function(){{ const el = globalThis.__farsiteResolveElement({local_id}); if (el) el.dispatchEvent(new Event('change', {{bubbles:true}})); }})()")
                        }),
                    )
                    .await;
            }
            ActionOp::Select { value } => {
                let encoded = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
                self.cdp
                    .send(
                        Some(&target_sid),
                        "Runtime.evaluate",
                        json!({
                            "expression": format!("globalThis.__farsiteSelectOption({local_id}, {encoded})"),
                            "returnByValue": true
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Scroll { dx, dy } => {
                self.cdp
                    .send(
                        Some(&self.session_id),
                        "Input.dispatchMouseEvent",
                        json!({
                            "type": "mouseWheel",
                            "x": cx,
                            "y": cy,
                            "deltaX": dx,
                            "deltaY": dy
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Upload { path } => {
                self.set_file_input_files(&target_sid, local_id, std::slice::from_ref(path))
                    .await?;
            }
            ActionOp::UploadFiles { paths } => {
                self.set_file_input_files(&target_sid, local_id, paths)
                    .await?;
            }
        }

        if matches!(
            action,
            ActionOp::Click
                | ActionOp::ClickAt { .. }
                | ActionOp::DoubleClick
                | ActionOp::Tap
                | ActionOp::Press { .. }
        ) {
            // Brief yield so Chrome registers any triggered form POST or link navigation
            // in `in_flight` / `document.readyState` before the settle check runs.
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        let settle_result = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;

        settle_result?;
        let diff = compute_diff_from_snapshot(
            &self.last_snapshot,
            &before_graph,
            &self.graph,
            &prev_url,
        );
        Ok(diff)
    }

    async fn dispatch_mouse_click(&self, x: f64, y: f64) -> Result<(), ActionDiagnostic> {
        for (ev_type, click_count) in [
            ("mouseMoved", 0),
            ("mousePressed", 1),
            ("mouseReleased", 1),
        ] {
            self.cdp
                .send(
                    Some(&self.session_id),
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": ev_type,
                        "x": x,
                        "y": y,
                        "button": "left",
                        "clickCount": click_count
                    }),
                )
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        }
        Ok(())
    }

    async fn dispatch_mouse_double_click(&self, x: f64, y: f64) -> Result<(), ActionDiagnostic> {
        for (ev_type, click_count) in [
            ("mouseMoved", 0),
            ("mousePressed", 1),
            ("mouseReleased", 1),
            ("mousePressed", 2),
            ("mouseReleased", 2),
        ] {
            self.cdp
                .send(
                    Some(&self.session_id),
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": ev_type,
                        "x": x,
                        "y": y,
                        "button": "left",
                        "clickCount": click_count
                    }),
                )
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        }
        Ok(())
    }

    async fn dispatch_mouse_right_click(&self, x: f64, y: f64) -> Result<(), ActionDiagnostic> {
        for (ev_type, click_count) in [
            ("mouseMoved", 0),
            ("mousePressed", 1),
            ("mouseReleased", 1),
        ] {
            self.cdp
                .send(
                    Some(&self.session_id),
                    "Input.dispatchMouseEvent",
                    json!({
                        "type": ev_type,
                        "x": x,
                        "y": y,
                        "button": "right",
                        "clickCount": click_count
                    }),
                )
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        }
        Ok(())
    }

    async fn locate_ref_center(&self, target: SnapshotRef) -> Result<(f64, f64), ActionDiagnostic> {
        validate_target_in_snapshot(&self.last_snapshot, target)?;
        let (frame_id, local_id) = split_frame_node_id(target.node_id);
        let (target_sid, frame_ox, frame_oy) = self.resolve_frame_session(frame_id).await;
        let loc_res = self
            .cdp
            .send(
                Some(&target_sid),
                "Runtime.evaluate",
                json!({
                    "expression": farsite_runtime::locate_node_js(local_id),
                    "returnByValue": true
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let loc_str = loc_res["result"]["value"].as_str().unwrap_or("null");
        let loc: Value = serde_json::from_str(loc_str).unwrap_or(Value::Null);
        if loc.is_null() {
            return Err(diag_err(
                DiagnosticCode::Detached,
                format!("ref {target} is no longer connected in DOM"),
            ));
        }
        Ok((
            loc["x"].as_f64().unwrap_or(0.0) + frame_ox as f64,
            loc["y"].as_f64().unwrap_or(0.0) + frame_oy as f64,
        ))
    }

    async fn dispatch_key_chord(
        &self,
        chord: &str,
        mode: KeyDispatchMode,
    ) -> Result<(), ActionDiagnostic> {
        let (modifiers, key, code, vk, text) = parse_cdp_key_chord(chord);
        if matches!(mode, KeyDispatchMode::Press | KeyDispatchMode::Down) {
            let ev_type = if text.is_some() {
                "keyDown"
            } else {
                "rawKeyDown"
            };
            let mut params = json!({
                "type": ev_type,
                "modifiers": modifiers,
                "key": key,
                "code": code,
                "windowsVirtualKeyCode": vk,
                "nativeVirtualKeyCode": vk,
            });
            if let Some(ref t) = text {
                params["text"] = Value::String(t.clone());
                params["unmodifiedText"] = Value::String(t.clone());
            }
            self.cdp
                .send(Some(&self.session_id), "Input.dispatchKeyEvent", params)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        }
        if matches!(mode, KeyDispatchMode::Press | KeyDispatchMode::Up) {
            self.cdp
                .send(
                    Some(&self.session_id),
                    "Input.dispatchKeyEvent",
                    json!({
                        "type": "keyUp",
                        "modifiers": modifiers,
                        "key": key,
                        "code": code,
                        "windowsVirtualKeyCode": vk,
                        "nativeVirtualKeyCode": vk,
                    }),
                )
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        }
        Ok(())
    }

    /// Page-level keyboard press/keydown/keyup returning causal semantic diff (including focused node).
    pub async fn press_page_key(
        &mut self,
        key: &str,
        mode: KeyDispatchMode,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<SemanticDiff, ActionDiagnostic> {
        let before_graph = self.graph.clone();
        let prev_url = self.last_snapshot.url.clone();
        let _ = self
            .cdp
            .send(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({ "expression": "globalThis.__farsiteClearDirty()" }),
            )
            .await;
        self.dispatch_key_chord(key, mode).await?;
        if key.eq_ignore_ascii_case("enter") {
            tokio::time::sleep(Duration::from_millis(60)).await;
        }
        let _ = self.settle(settle_timeout).await;
        self.generation += 1;
        self.refresh_snapshot(options)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(compute_diff_from_snapshot(
            &self.last_snapshot,
            &before_graph,
            &self.graph,
            &prev_url,
        ))
    }

    async fn set_file_input_files(
        &self,
        target_sid: &str,
        local_id: u64,
        files: &[String],
    ) -> Result<(), ActionDiagnostic> {
        let eval = self
            .cdp
            .send(
                Some(target_sid),
                "Runtime.evaluate",
                json!({
                    "expression": format!("globalThis.__farsiteResolveElement({local_id})"),
                    "returnByValue": false
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let obj_id = eval["result"]["objectId"]
            .as_str()
            .ok_or_else(|| diag_err(DiagnosticCode::Detached, "file input handle missing"))?;
        let desc = self
            .cdp
            .send(
                Some(target_sid),
                "DOM.describeNode",
                json!({ "objectId": obj_id }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let backend_node_id = desc["node"]["backendNodeId"]
            .as_i64()
            .ok_or_else(|| diag_err(DiagnosticCode::Detached, "backendNodeId missing"))?;
        self.cdp
            .send(
                Some(target_sid),
                "DOM.setFileInputFiles",
                json!({
                    "backendNodeId": backend_node_id,
                    "files": files
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    async fn dispatch_mouse_drag(
        &self, from_x: f64, from_y: f64, to_x: f64, to_y: f64, steps: u8,
    ) -> Result<(), ActionDiagnostic> {
        self.cdp.send(Some(&self.session_id), "Input.setInterceptDrags", json!({ "enabled": true }))
            .await.map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let result = self.dispatch_intercepted_drag(from_x, from_y, to_x, to_y, steps).await;
        let _ = self.cdp.send(Some(&self.session_id), "Input.setInterceptDrags", json!({ "enabled": false })).await;
        result
    }

    async fn dispatch_intercepted_drag(
        &self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        steps: u8,
    ) -> Result<(), ActionDiagnostic> {
        let mut events = self.cdp.subscribe();
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": from_x, "y": from_y }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mousePressed",
                    "x": from_x,
                    "y": from_y,
                    "button": "left",
                    "buttons": 1,
                    "clickCount": 1
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;

        let n = steps.max(2) as usize;
        let mut drag_data = None;
        for i in 1..=n {
            let f = i as f64 / n as f64;
            let x = from_x + (to_x - from_x) * f;
            let y = from_y + (to_y - from_y) * f;
            self.cdp
                .send(
                    Some(&self.session_id),
                    "Input.dispatchMouseEvent",
                    json!({ "type": "mouseMoved", "x": x, "y": y, "button": "left", "buttons": 1 }),
                )
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            while let Ok(event) = events.try_recv() {
                if event.session_id.as_deref() == Some(&self.session_id)
                    && event.method == "Input.dragIntercepted"
                {
                    drag_data = Some(event.params["data"].clone());
                    break;
                }
            }
            if drag_data.is_some() {
                break;
            }
        }
        if let Some(data) = drag_data {
            for kind in ["dragEnter", "dragOver", "drop"] {
                self.cdp.send(Some(&self.session_id), "Input.dispatchDragEvent",
                    json!({ "type": kind, "x": to_x, "y": to_y, "data": data }))
                    .await.map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
        }

        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchMouseEvent",
                json!({
                    "type": "mouseReleased",
                    "x": to_x,
                    "y": to_y,
                    "button": "left",
                    "clickCount": 1
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    async fn dispatch_touch_tap(&self, x: f64, y: f64) -> Result<(), ActionDiagnostic> {
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchTouchEvent",
                json!({
                    "type": "touchStart",
                    "touchPoints": [{ "x": x, "y": y, "id": 1 }]
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchTouchEvent",
                json!({
                    "type": "touchEnd",
                    "touchPoints": []
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    async fn dispatch_touch_swipe(
        &self,
        start_x: f64,
        start_y: f64,
        dx: f64,
        dy: f64,
        steps: u8,
    ) -> Result<(), ActionDiagnostic> {
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchTouchEvent",
                json!({
                    "type": "touchStart",
                    "touchPoints": [{ "x": start_x, "y": start_y, "id": 1 }]
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;

        let n = steps.max(2) as usize;
        for i in 1..=n {
            let frac = (i as f64) / (n as f64);
            let x = start_x + dx * frac;
            let y = start_y + dy * frac;
            self.cdp
                .send(
                    Some(&self.session_id),
                    "Input.dispatchTouchEvent",
                    json!({
                        "type": "touchMove",
                        "touchPoints": [{ "x": x, "y": y, "id": 1 }]
                    }),
                )
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        }

        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchTouchEvent",
                json!({
                    "type": "touchEnd",
                    "touchPoints": []
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    pub async fn mouse(&self, op: &MouseOp) -> Result<(), CdpError> {
        match op {
            MouseOp::Move { x, y } => {
                let _ = self
                    .cdp
                    .send(
                        Some(&self.session_id),
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseMoved", "x": x, "y": y }),
                    )
                    .await?;
            }
            MouseOp::Down { button } => {
                let _ = self
                    .cdp
                    .send(
                        Some(&self.session_id),
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mousePressed", "x": 0, "y": 0, "button": button, "clickCount": 1 }),
                    )
                    .await?;
            }
            MouseOp::Up { button } => {
                let _ = self
                    .cdp
                    .send(
                        Some(&self.session_id),
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseReleased", "x": 0, "y": 0, "button": button, "clickCount": 1 }),
                    )
                    .await?;
            }
            MouseOp::Wheel { dx, dy } => {
                let _ = self
                    .cdp
                    .send(
                        Some(&self.session_id),
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseWheel", "x": 0, "y": 0, "deltaX": dx, "deltaY": dy }),
                    )
                    .await?;
            }
        }
        Ok(())
    }

    pub async fn scroll_page(&mut self, dx: i32, dy: i32) -> Result<(), CdpError> {
        let _ = self.eval(&format!("window.scrollBy({dx}, {dy})")).await?;
        Ok(())
    }

    pub async fn scroll_into_view(&mut self, target: SnapshotRef) -> Result<(), CdpError> {
        let nid = target.node_id;
        let _ = self
            .eval(&format!(
                "(() => {{ const el = globalThis.__farsiteNodeById && globalThis.__farsiteNodeById({nid}); if (el && el.scrollIntoView) el.scrollIntoView({{ block: 'center', inline: 'center' }}); return Boolean(el); }})()"
            ))
            .await?;
        Ok(())
    }

    pub async fn type_focused(&self, text: &str) -> Result<(), CdpError> {
        let _ = self
            .cdp
            .send(
                Some(&self.session_id),
                "Input.insertText",
                json!({ "text": text }),
            )
            .await?;
        Ok(())
    }
}

fn parse_cdp_key_chord(chord: &str) -> (u8, String, String, u32, Option<String>) {
    let parts: Vec<&str> = chord.split('+').collect();
    let mut modifiers: u8 = 0;
    let key_part = if parts.len() > 1 {
        for &m in &parts[..parts.len() - 1] {
            match m.to_ascii_lowercase().as_str() {
                "alt" | "option" => modifiers |= 1,
                "control" | "ctrl" => modifiers |= 2,
                "meta" | "cmd" | "command" => modifiers |= 4,
                "shift" => modifiers |= 8,
                _ => {}
            }
        }
        parts[parts.len() - 1]
    } else {
        chord
    };

    let (key, code, vk, text) = match key_part {
        "Enter" => ("Enter", "Enter", 13, Some("\r".to_string())),
        "Tab" => ("Tab", "Tab", 9, None),
        "Escape" | "Esc" => ("Escape", "Escape", 27, None),
        "Backspace" => ("Backspace", "Backspace", 8, None),
        "Delete" => ("Delete", "Delete", 46, None),
        "ArrowUp" => ("ArrowUp", "ArrowUp", 38, None),
        "ArrowDown" => ("ArrowDown", "ArrowDown", 40, None),
        "ArrowLeft" => ("ArrowLeft", "ArrowLeft", 37, None),
        "ArrowRight" => ("ArrowRight", "ArrowRight", 39, None),
        "Home" => ("Home", "Home", 36, None),
        "End" => ("End", "End", 35, None),
        "PageUp" => ("PageUp", "PageUp", 33, None),
        "PageDown" => ("PageDown", "PageDown", 34, None),
        "Space" | " " => (" ", "Space", 32, Some(" ".to_string())),
        "Shift" => ("Shift", "ShiftLeft", 16, None),
        "Control" => ("Control", "ControlLeft", 17, None),
        "Alt" => ("Alt", "AltLeft", 18, None),
        "Meta" => ("Meta", "MetaLeft", 91, None),
        other => {
            let ch = other.chars().next();
            let vk = ch
                .map(|c| c.to_ascii_uppercase() as u32)
                .unwrap_or(0);
            let txt = if other.chars().count() == 1 && (modifiers & (1 | 2 | 4)) == 0 {
                Some(other.to_string())
            } else {
                None
            };
            return (modifiers, other.to_string(), other.to_string(), vk, txt);
        }
    };
    (modifiers, key.to_string(), code.to_string(), vk, text)
}
