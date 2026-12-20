//! Trusted W3C BiDi input actions, pointer gestures, key chords, and file uploads.

use super::{FirefoxTab, detached_frame, diag_err};
use crate::transport::BidiError;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, FileChooserOp, MouseOp, SemanticDiff, SnapshotRef,
    TouchOp,
};
use farsite_runtime::{KeyDispatchMode, split_frame_node_id};
use farsite_semantic::{
    SemanticOptions, compute_diff_from_snapshot, validate_action_target_in_snapshot,
    validate_target_in_snapshot,
};
use serde_json::{Value, json};
use std::time::Duration;

impl FirefoxTab {
    /// Fail-closed trusted W3C WebDriver BiDi action returning a causal [`SemanticDiff`].
    pub async fn act(
        &mut self,
        target: SnapshotRef,
        action: &ActionOp,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<SemanticDiff, ActionDiagnostic> {
        let click_options = match action {
            ActionOp::Click {
                modifiers,
                force,
                trial,
                button,
                click_count,
            } => Some((
                modifiers,
                *force,
                *trial,
                button.as_deref().unwrap_or("left"),
                click_count.unwrap_or(1),
                None,
            )),
            ActionOp::ClickAt {
                x,
                y,
                modifiers,
                force,
                trial,
                button,
                click_count,
            } => Some((
                modifiers,
                *force,
                *trial,
                button.as_deref().unwrap_or("left"),
                click_count.unwrap_or(1),
                Some((*x, *y)),
            )),
            _ => None,
        };
        let raw_node = if click_options.is_some() {
            if !target.matches_snapshot(&self.last_snapshot) {
                return Err(diag_err(
                    DiagnosticCode::StaleRef,
                    format!("stale ref {target}"),
                ));
            }
            self.last_snapshot
                .nodes
                .iter()
                .find(|n| n.id == target.node_id)
                .ok_or_else(|| {
                    diag_err(DiagnosticCode::Detached, format!("detached ref {target}"))
                })?
        } else {
            validate_action_target_in_snapshot(&self.last_snapshot, target, action)?
        };
        let frame_id = raw_node.frame_id;
        let draggable = raw_node.attr("draggable") == Some("true");
        let (_, local_id) = split_frame_node_id(target.node_id);
        let target_ctx = self
            .resolve_frame_context(frame_id)
            .await
            .map_err(detached)?;
        let before_graph = self.graph.clone();
        let prev_url = self.last_snapshot.url.clone();

        let _ = self
            .eval_in_context(
                &target_ctx,
                "globalThis.__farsiteClearDirty && globalThis.__farsiteClearDirty()",
            )
            .await;
        let upload = matches!(
            action,
            ActionOp::Upload { .. } | ActionOp::UploadFiles { .. }
        );
        let loc = if let Some((_, force, trial, _, _, offset)) = click_options {
            let expr = farsite_runtime::prepare_action_js(local_id, force, offset);
            let deadline = tokio::time::Instant::now() + settle_timeout;
            let value = loop {
                let raw = self
                    .eval_in_context(&target_ctx, &expr)
                    .await
                    .map_err(detached)?;
                let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                if value["reason"] != "unstable" || tokio::time::Instant::now() >= deadline {
                    break value;
                }
            };
            check_prepared_click(&value, &self.last_snapshot, target, frame_id)?;
            if trial {
                return Ok(compute_diff_from_snapshot(
                    &self.last_snapshot,
                    &before_graph,
                    &self.graph,
                    &prev_url,
                ));
            }
            value
        } else if upload {
            Value::Null
        } else {
            let loc_str = self
                .eval_in_context(&target_ctx, &farsite_runtime::locate_node_js(local_id))
                .await
                .map_err(detached)?;
            let value: Value = serde_json::from_str(&loc_str).unwrap_or(Value::Null);
            if value.is_null() {
                return Err(diag_err(
                    DiagnosticCode::Detached,
                    format!("ref {target} is no longer connected in DOM"),
                ));
            }
            value
        };
        let [ox, oy, sx, sy] = self.frame_transform(frame_id).await.map_err(detached)?;
        let cx = (loc["x"].as_f64().unwrap_or(0.0) * sx + ox).round() as i64;
        let cy = (loc["y"].as_f64().unwrap_or(0.0) * sy + oy).round() as i64;
        let left = loc["left"].as_f64().unwrap_or(0.0) * sx + ox;
        let top = loc["top"].as_f64().unwrap_or(0.0) * sy + oy;

        if matches!(
            action,
            ActionOp::Click { .. }
                | ActionOp::ClickAt { .. }
                | ActionOp::DoubleClick
                | ActionOp::Tap
                | ActionOp::Press { .. }
        ) {
            self.capture_before_navigation().await;
        }
        match action {
            ActionOp::Click { .. } | ActionOp::ClickAt { .. } => {
                let (modifiers, _, _, button, count, _) = click_options.expect("click options");
                self.click_at(cx, cy, button, count, modifiers)
                    .await
                    .map_err(detached)?;
            }
            ActionOp::DoubleClick => self
                .click_at(cx, cy, "left", 2, &[])
                .await
                .map_err(detached)?,
            ActionOp::RightClick => self
                .click_at(cx, cy, "right", 1, &[])
                .await
                .map_err(detached)?,
            ActionOp::Hover => {
                self.mouse(&MouseOp::Move {
                    x: cx as f32,
                    y: cy as f32,
                })
                .await
                .map_err(detached)?;
            }
            ActionOp::Focus => {
                let _ = self
                    .eval_in_context(
                        &target_ctx,
                        &format!("globalThis.__farsiteFocusElement({local_id})"),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Blur => {
                let _ = self
                    .eval_in_context(
                        &target_ctx,
                        &format!("globalThis.__farsiteBlurElement({local_id})"),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Check => {
                let _ = self
                    .eval_in_context(
                        &target_ctx,
                        &farsite_runtime::set_checked_js(local_id, true),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Uncheck => {
                let _ = self
                    .eval_in_context(
                        &target_ctx,
                        &farsite_runtime::set_checked_js(local_id, false),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::DragTo { target: dst_ref } => {
                self.perform_actions(json!([pointer_source(
                    "mouse",
                    "mouse",
                    vec![
                        pointer_move(cx, cy, 0),
                        json!({"type":"pointerDown", "button":0})
                    ]
                )]))
                .await
                .map_err(detached)?;
                self.last_mouse_x = cx as f64;
                self.last_mouse_y = cy as f64;
                let destination = self.locate_ref_center(*dst_ref).await;
                let result = match destination {
                    Ok((dx, dy)) => {
                        let (dst_frame, dst_local) = split_frame_node_id(dst_ref.node_id);
                        if draggable && dst_frame == frame_id {
                            let result = self
                                .eval_in_context(
                                    &target_ctx,
                                    &farsite_runtime::html5_drag_js(local_id, dst_local),
                                )
                                .await
                                .map_err(detached);
                            match result {
                                Ok(raw) => check_prepared(
                                    &serde_json::from_str(&raw).unwrap_or(Value::Null),
                                ),
                                Err(err) => Err(err),
                            }
                        } else {
                            self.mouse(&MouseOp::Move {
                                x: dx as f32,
                                y: dy as f32,
                            })
                            .await
                            .map_err(detached)
                        }
                    }
                    Err(err) => Err(err),
                };
                let release = self
                    .mouse(&MouseOp::Up {
                        button: "left".into(),
                    })
                    .await
                    .map_err(detached);
                result?;
                release?;
                if let Ok((dx, dy)) = self.locate_ref_center(*dst_ref).await {
                    self.mouse(&MouseOp::Move {
                        x: dx as f32,
                        y: dy as f32,
                    })
                    .await
                    .map_err(detached)?;
                }
            }
            ActionOp::Press { key } => {
                let _ = self
                    .eval_in_context(
                        &target_ctx,
                        &format!("globalThis.__farsiteFocusElement({local_id})"),
                    )
                    .await;
                self.dispatch_key_chord(key, KeyDispatchMode::Press).await?;
            }
            ActionOp::KeyDown { key } => {
                let _ = self
                    .eval_in_context(
                        &target_ctx,
                        &format!("globalThis.__farsiteFocusElement({local_id})"),
                    )
                    .await;
                self.dispatch_key_chord(key, KeyDispatchMode::Down).await?;
            }
            ActionOp::KeyUp { key } => {
                self.dispatch_key_chord(key, KeyDispatchMode::Up).await?;
            }
            ActionOp::Tap => self.perform_pointer_click("touch", cx, cy).await?,
            ActionOp::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                ..
            } => {
                self.perform_pointer_drag(
                    "mouse",
                    (left + *from_x as f64 * sx).round() as i64,
                    (top + *from_y as f64 * sy).round() as i64,
                    (left + *to_x as f64 * sx).round() as i64,
                    (top + *to_y as f64 * sy).round() as i64,
                )
                .await?;
            }
            ActionOp::Swipe { dx, dy, .. } => {
                self.perform_pointer_drag("touch", cx, cy, cx + *dx as i64, cy + *dy as i64)
                    .await?;
            }
            ActionOp::Type { text, clear } => {
                self.perform_pointer_click("mouse", cx, cy).await?;
                if *clear {
                    let _ = self
                        .eval_in_context(
                            &target_ctx,
                            &farsite_runtime::set_value_js(local_id, "", true),
                        )
                        .await;
                }
                let mut key_actions = Vec::new();
                for ch in text.chars() {
                    let s = ch.to_string();
                    key_actions.push(json!({ "type": "keyDown", "value": s }));
                    key_actions.push(json!({ "type": "keyUp", "value": s }));
                }
                self.bidi
                    .send(
                        "input.performActions",
                        json!({
                            "context": self.context_id,
                            "actions": [{
                                "type": "key",
                                "id": "keyboard",
                                "actions": key_actions
                            }]
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Select { .. } | ActionOp::SelectMultiple { .. } => {
                let values = match action {
                    ActionOp::Select { value } => std::slice::from_ref(value),
                    ActionOp::SelectMultiple { values } => values.as_slice(),
                    _ => unreachable!(),
                };
                let raw = self
                    .eval_in_context(
                        &target_ctx,
                        &farsite_runtime::select_options_js(local_id, values),
                    )
                    .await
                    .map_err(detached)?;
                check_prepared(&serde_json::from_str(&raw).unwrap_or(Value::Null))?;
            }
            ActionOp::Scroll { dx, dy } => {
                self.bidi
                    .send(
                        "input.performActions",
                        json!({
                            "context": self.context_id,
                            "actions": [{
                                "type": "wheel",
                                "id": "wheel",
                                "actions": [{
                                    "type": "scroll",
                                    "x": cx,
                                    "y": cy,
                                    "deltaX": dx,
                                    "deltaY": dy
                                }]
                            }]
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Upload { path } => {
                self.set_input_files(&target_ctx, local_id, std::slice::from_ref(path))
                    .await?;
            }
            ActionOp::UploadFiles { paths } => {
                self.set_input_files(&target_ctx, local_id, paths).await?;
            }
        }

        if matches!(
            action,
            ActionOp::Click { .. }
                | ActionOp::ClickAt { .. }
                | ActionOp::DoubleClick
                | ActionOp::Tap
                | ActionOp::Press { .. }
        ) {
            // Brief yield so Firefox registers any triggered form POST or link navigation
            // in `in_flight` / `document.readyState` before the settle check runs.
            tokio::time::sleep(Duration::from_millis(80)).await;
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

    async fn perform_pointer_click(
        &mut self,
        pointer_type: &str,
        x: i64,
        y: i64,
    ) -> Result<(), ActionDiagnostic> {
        if pointer_type == "touch" {
            self.touch(&TouchOp::Tap {
                x: x as f32,
                y: y as f32,
            })
            .await
            .map_err(detached)?;
            return Ok(());
        }
        self.click_at(x, y, "left", 1, &[]).await.map_err(detached)
    }

    async fn click_at(
        &mut self,
        x: i64,
        y: i64,
        button: &str,
        count: u8,
        modifiers: &[String],
    ) -> Result<(), BidiError> {
        let button = button_code(button)?;
        let keys: Vec<_> = modifiers
            .iter()
            .filter_map(|key| match key.to_ascii_lowercase().as_str() {
                "alt" | "option" => Some(farsite_runtime::w3c_key_value("Alt")),
                "control" | "ctrl" => Some(farsite_runtime::w3c_key_value("Control")),
                "meta" | "cmd" | "command" => Some(farsite_runtime::w3c_key_value("Meta")),
                "shift" => Some(farsite_runtime::w3c_key_value("Shift")),
                _ => None,
            })
            .collect();
        let mut pointer = Vec::new();
        let mut keyboard = Vec::new();
        for key in &keys {
            pointer.push(json!({"type":"pause"}));
            keyboard.push(json!({"type":"keyDown", "value":key}));
        }
        pointer.push(pointer_move(x, y, 0));
        for _ in 0..count.max(1) {
            pointer.push(json!({"type":"pointerDown", "button":button}));
            pointer.push(json!({"type":"pointerUp", "button":button}));
        }
        keyboard.resize(pointer.len(), json!({"type":"pause"}));
        for key in keys.iter().rev() {
            pointer.push(json!({"type":"pause"}));
            keyboard.push(json!({"type":"keyUp", "value":key}));
        }
        let mut actions = vec![pointer_source("mouse", "mouse", pointer)];
        if !keys.is_empty() {
            actions.push(json!({"type":"key", "id":"keyboard", "actions":keyboard}));
        }
        if let Err(err) = self.perform_actions(json!(actions)).await {
            let _ = self
                .bidi
                .send("input.releaseActions", json!({"context":self.context_id}))
                .await;
            return Err(err);
        }
        self.last_mouse_x = x as f64;
        self.last_mouse_y = y as f64;
        Ok(())
    }

    async fn perform_actions(&self, actions: Value) -> Result<(), BidiError> {
        self.bidi
            .send(
                "input.performActions",
                json!({"context":self.context_id, "actions":actions}),
            )
            .await?;
        Ok(())
    }

    async fn locate_ref_center(&self, target: SnapshotRef) -> Result<(i64, i64), ActionDiagnostic> {
        validate_target_in_snapshot(&self.last_snapshot, target)?;
        let (frame_id, local_id) = split_frame_node_id(target.node_id);
        let target_ctx = self
            .resolve_frame_context(frame_id)
            .await
            .map_err(detached)?;
        let loc_str = self
            .eval_in_context(
                &target_ctx,
                &farsite_runtime::locate_node_js(local_id),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let loc: Value = serde_json::from_str(&loc_str).unwrap_or(Value::Null);
        if loc.is_null() {
            return Err(diag_err(
                DiagnosticCode::Detached,
                format!("ref {target} is no longer connected in DOM"),
            ));
        }
        let [ox, oy, sx, sy] = self.frame_transform(frame_id).await.map_err(detached)?;
        Ok((
            (loc["x"].as_f64().unwrap_or(0.0) * sx + ox).round() as i64,
            (loc["y"].as_f64().unwrap_or(0.0) * sy + oy).round() as i64,
        ))
    }

    async fn dispatch_key_chord(
        &self,
        chord: &str,
        mode: KeyDispatchMode,
    ) -> Result<(), ActionDiagnostic> {
        let parts: Vec<&str> = chord.split('+').collect();
        let mods: Vec<&str> = if parts.len() > 1 {
            parts[..parts.len() - 1].to_vec()
        } else {
            Vec::new()
        };
        let main_key = farsite_runtime::w3c_key_value(parts.last().unwrap_or(&chord));
        let mut actions = Vec::new();
        if matches!(mode, KeyDispatchMode::Press | KeyDispatchMode::Down) {
            for m in &mods {
                actions.push(json!({ "type": "keyDown", "value": farsite_runtime::w3c_key_value(m) }));
            }
            actions.push(json!({ "type": "keyDown", "value": main_key }));
        }
        if matches!(mode, KeyDispatchMode::Press | KeyDispatchMode::Up) {
            actions.push(json!({ "type": "keyUp", "value": main_key }));
            for m in mods.iter().rev() {
                actions.push(json!({ "type": "keyUp", "value": farsite_runtime::w3c_key_value(m) }));
            }
        }
        self.bidi
            .send(
                "input.performActions",
                json!({
                    "context": self.context_id,
                    "actions": [{
                        "type": "key",
                        "id": "keyboard",
                        "actions": actions
                    }]
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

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
            .eval_in_context(&self.context_id, "globalThis.__farsiteClearDirty()")
            .await;
        self.capture_before_navigation().await;
        self.dispatch_key_chord(key, mode).await?;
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

    async fn set_input_files(
        &self,
        target_ctx: &str,
        local_id: u64,
        files: &[String],
    ) -> Result<(), ActionDiagnostic> {
        let files: Vec<_> = files
            .iter()
            .map(|p| farsite_proto::format_display_path(&farsite_proto::normalize_os_path(p)))
            .collect();
        let res = self
            .bidi
            .send(
                "script.evaluate",
                json!({
                    "expression": format!("globalThis.__farsiteResolveElement({local_id})"),
                    "target": { "context": target_ctx },
                    "awaitPromise": false,
                    "resultOwnership": "none"
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let shared_id = res["result"]["sharedId"]
            .as_str()
            .ok_or_else(|| diag_err(DiagnosticCode::Detached, "missing element sharedId"))?;
        self.bidi
            .send(
                "input.setFiles",
                json!({
                    "context": target_ctx,
                    "element": { "sharedId": shared_id },
                    "files": files
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    async fn perform_pointer_drag(
        &mut self,
        pointer_type: &str,
        x0: i64,
        y0: i64,
        x1: i64,
        y1: i64,
    ) -> Result<(), ActionDiagnostic> {
        self.bidi
            .send(
                "input.performActions",
                json!({
                    "context": self.context_id,
                    "actions": [{
                        "type": "pointer",
                        "id": if pointer_type == "mouse" { "mouse" } else { "finger1" },
                        "parameters": { "pointerType": pointer_type },
                        "actions": [
                            { "type": "pointerMove", "x": x0, "y": y0, "duration": 0 },
                            { "type": "pointerDown", "button": 0 },
                            { "type": "pointerMove", "x": x1, "y": y1, "duration": 100 },
                            { "type": "pointerUp", "button": 0 }
                        ]
                    }]
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        if pointer_type == "mouse" {
            self.last_mouse_x = x1 as f64;
            self.last_mouse_y = y1 as f64;
        }
        Ok(())
    }

    pub async fn mouse(&mut self, op: &MouseOp) -> Result<(), BidiError> {
        let x = self.last_mouse_x.round() as i64;
        let y = self.last_mouse_y.round() as i64;
        match op {
            MouseOp::Move { x, y } => {
                self.perform_actions(json!([pointer_source(
                    "mouse",
                    "mouse",
                    vec![pointer_move(x.round() as i64, y.round() as i64, 0)]
                )]))
                .await?;
                self.last_mouse_x = (*x).into();
                self.last_mouse_y = (*y).into();
            }
            MouseOp::Down { button } | MouseOp::Up { button } => {
                let kind = if matches!(op, MouseOp::Down { .. }) {
                    "pointerDown"
                } else {
                    "pointerUp"
                };
                self.perform_actions(json!([pointer_source(
                    "mouse",
                    "mouse",
                    vec![
                        pointer_move(x, y, 0),
                        json!({"type":kind, "button":button_code(button)?})
                    ]
                )]))
                .await?;
            }
            MouseOp::Wheel { dx, dy } => {
                self.perform_actions(json!([{"type":"wheel", "id":"wheel", "actions":[
                    {"type":"scroll", "x":x, "y":y, "deltaX":dx, "deltaY":dy}
                ]}]))
                .await?;
            }
            MouseOp::Click {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                self.click_at(
                    x.round() as i64,
                    y.round() as i64,
                    button,
                    *click_count,
                    modifiers,
                )
                .await?
            }
            MouseOp::DoubleClick { x, y, button } => {
                self.click_at(x.round() as i64, y.round() as i64, button, 2, &[])
                    .await?
            }
        }
        Ok(())
    }

    pub async fn touch(&mut self, op: &TouchOp) -> Result<Value, BidiError> {
        let actions = match *op {
            TouchOp::Tap { x, y } => vec![pointer_source(
                "finger1",
                "touch",
                vec![
                    pointer_move(x.round() as i64, y.round() as i64, 0),
                    json!({"type":"pointerDown", "button":0}),
                    json!({"type":"pointerUp", "button":0}),
                ],
            )],
            TouchOp::Pinch {
                x,
                y,
                start_distance,
                end_distance,
                steps,
                angle_deg,
            } => {
                let (sin, cos) = f64::from(angle_deg).to_radians().sin_cos();
                let steps = steps.max(4);
                [(-1.0, "finger1"), (1.0, "finger2")]
                    .into_iter()
                    .map(|(sign, id)| {
                        let mut actions = Vec::new();
                        for i in 0..=steps {
                            let fraction = f64::from(i) / f64::from(steps);
                            let radius = (f64::from(start_distance)
                                + (f64::from(end_distance) - f64::from(start_distance)) * fraction)
                                / 2.0;
                            let px = (f64::from(x) + sign * radius * cos).round() as i64;
                            let py = (f64::from(y) + sign * radius * sin).round() as i64;
                            actions.push(pointer_move(px, py, if i == 0 { 0 } else { 16 }));
                            if i == 0 {
                                actions.push(json!({"type":"pointerDown", "button":0}));
                            }
                        }
                        actions.push(json!({"type":"pointerUp", "button":0}));
                        pointer_source(id, "touch", actions)
                    })
                    .collect()
            }
        };
        let result = self.perform_actions(json!(actions)).await;
        let released = self
            .bidi
            .send("input.releaseActions", json!({"context":self.context_id}))
            .await;
        result?;
        released?;
        Ok(json!({"ok":true}))
    }

    pub async fn set_file_chooser(&mut self, paths: &[String]) -> Result<(), BidiError> {
        let paths = paths
            .iter()
            .map(|p| farsite_proto::format_display_path(&farsite_proto::normalize_os_path(p)))
            .collect();
        let mut armed = self.shared.file_chooser_paths.lock().await;
        if armed.is_none() {
            self.bidi
                .send(
                    "session.subscribe",
                    json!({"events":["input.fileDialogOpened"],"contexts":[self.context_id]}),
                )
                .await?;
        }
        *armed = Some(paths);
        Ok(())
    }

    pub async fn file_chooser(&mut self, op: &FileChooserOp) -> Result<Value, BidiError> {
        match op {
            FileChooserOp::Set { paths } => self.set_file_chooser(paths).await?,
            FileChooserOp::Clear => {
                let mut armed = self.shared.file_chooser_paths.lock().await;
                if armed.is_some() {
                    self.bidi.send("session.unsubscribe", json!({"events":["input.fileDialogOpened"],"contexts":[self.context_id]})).await?;
                    *armed = None;
                }
            }
            FileChooserOp::Status => {}
        }
        let paths = self.shared.file_chooser_paths.lock().await;
        Ok(json!({"armed":paths.is_some(), "paths":paths.as_deref().unwrap_or_default()}))
    }

    pub async fn scroll_page(&self, dx: i32, dy: i32) -> Result<(), BidiError> {
        let _ = self
            .eval_in_context(&self.context_id, &format!("window.scrollBy({dx}, {dy})"))
            .await?;
        Ok(())
    }

    pub async fn scroll_into_view(&mut self, target: SnapshotRef) -> Result<(), BidiError> {
        let (frame, local) = split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&self.last_snapshot)
            || !self
                .last_snapshot
                .nodes
                .iter()
                .any(|node| node.id == target.node_id)
        {
            return Err(detached_frame(frame));
        }
        let value = self.eval_in_frame(frame, &format!("(() => {{ const el = globalThis.__farsiteResolveElement({local}); if (!el || !el.isConnected) return false; el.scrollIntoView({{block:'center',inline:'center'}}); return true; }})()")).await?;
        if value != "true" {
            return Err(detached_frame(frame));
        }
        Ok(())
    }

    pub async fn scroll_container(
        &mut self,
        target: SnapshotRef,
        dx: i32,
        dy: i32,
    ) -> Result<Value, BidiError> {
        let (frame, local) = split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&self.last_snapshot)
            || !self
                .last_snapshot
                .nodes
                .iter()
                .any(|node| node.id == target.node_id)
        {
            return Err(detached_frame(frame));
        }
        let raw = self
            .eval_in_frame(
                frame,
                &format!("globalThis.__farsiteScrollContainer({local}, {dx}, {dy})"),
            )
            .await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| BidiError::Protocol {
            error: "invalid_result".into(),
            message: e.to_string(),
        })?;
        if value["ok"] != true {
            return Err(detached_frame(frame));
        }
        Ok(value)
    }

    pub async fn highlight(&mut self, target: SnapshotRef) -> Result<Value, BidiError> {
        let (frame, local) = split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&self.last_snapshot)
            || !self
                .last_snapshot
                .nodes
                .iter()
                .any(|node| node.id == target.node_id)
        {
            return Err(detached_frame(frame));
        }
        let raw = self
            .eval_in_frame(frame, &format!("globalThis.__farsiteHighlight({local})"))
            .await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| BidiError::Protocol {
            error: "invalid_result".into(),
            message: e.to_string(),
        })?;
        if value["highlighted"] != true {
            return Err(detached_frame(frame));
        }
        Ok(value)
    }

    pub async fn type_focused(&self, text: &str) -> Result<(), BidiError> {
        let mut key_actions = Vec::new();
        for ch in text.chars() {
            let s = ch.to_string();
            key_actions.push(json!({ "type": "keyDown", "value": s }));
            key_actions.push(json!({ "type": "keyUp", "value": s }));
        }
        let _ = self
            .bidi
            .send(
                "input.performActions",
                json!({
                    "context": self.context_id,
                    "actions": [{ "type": "key", "id": "kbd", "actions": key_actions }]
                }),
            )
            .await?;
        Ok(())
    }
}

fn detached(err: BidiError) -> ActionDiagnostic {
    diag_err(DiagnosticCode::Detached, err.to_string())
}

fn button_code(button: &str) -> Result<u8, BidiError> {
    match button.to_ascii_lowercase().as_str() {
        "left" => Ok(0),
        "middle" => Ok(1),
        "right" => Ok(2),
        "back" => Ok(3),
        "forward" => Ok(4),
        _ => Err(BidiError::Protocol {error:"invalid argument".into(),message:format!("unknown mouse button {button}")}),
    }
}

fn pointer_move(x: i64, y: i64, duration: u32) -> Value {
    json!({"type":"pointerMove", "x":x, "y":y, "duration":duration, "origin":"viewport"})
}

fn pointer_source(id: &str, pointer_type: &str, actions: Vec<Value>) -> Value {
    json!({"type":"pointer", "id":id, "parameters":{"pointerType":pointer_type}, "actions":actions})
}
#[allow(clippy::result_large_err)]
fn check_prepared(value: &Value) -> Result<(), ActionDiagnostic> {
    if value["ok"] == true {
        return Ok(());
    }
    let reason = value["reason"]
        .as_str()
        .or_else(|| value["error"].as_str())
        .unwrap_or("action preparation failed");
    let code = match reason {
        "occluded" => DiagnosticCode::Occluded,
        "disabled" | "inert" => DiagnosticCode::Disabled,
        _ => DiagnosticCode::Detached,
    };
    Err(diag_err(code, reason))
}

#[allow(clippy::result_large_err)]
fn check_prepared_click(
    value: &Value,
    snapshot: &farsite_proto::PageSnapshot,
    target: SnapshotRef,
    frame_id: u64,
) -> Result<(), ActionDiagnostic> {
    if value["ok"] == true {
        return Ok(());
    }
    if value["reason"].as_str() == Some("occluded") {
        let blocker_id = value["occluded_by"]
            .as_u64()
            .map(|local| frame_id.saturating_mul(farsite_runtime::FRAME_ID_STRIDE).saturating_add(local));
        let blocking_ref = blocker_id.map(|id| snapshot.node_ref(id));
        let suggested_ref = blocker_id
            .and_then(|id| farsite_semantic::find_dismiss_in_snapshot(snapshot, id))
            .or_else(|| farsite_semantic::find_dismiss_in_snapshot(snapshot, 0));
        return Err(ActionDiagnostic {
            code: DiagnosticCode::Occluded,
            message: format!("target {target} is occluded"),
            target: Some(target),
            blocking_ref,
            suggested_ref,
        });
    }
    check_prepared(value)
}
