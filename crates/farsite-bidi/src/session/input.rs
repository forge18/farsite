//! Trusted W3C BiDi input actions, pointer gestures, key chords, and file uploads.

use super::{FirefoxTab, diag_err};
use crate::transport::BidiError;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, MouseOp, SemanticDiff, SnapshotRef,
};
use farsite_runtime::{KeyDispatchMode, split_frame_node_id};
use farsite_semantic::{SemanticOptions, compute_diff_from_snapshot, validate_target_in_snapshot};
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
        let raw_node = validate_target_in_snapshot(&self.last_snapshot, target)?;
        let frame_id = raw_node.frame_id;
        let (_, local_id) = split_frame_node_id(target.node_id);

        let (target_ctx, frame_ox, frame_oy) = self.resolve_frame_context(frame_id);
        let before_graph = self.graph.clone();
        let prev_url = self.last_snapshot.url.clone();

        let _ = self
            .eval_in_context(
                &target_ctx,
                "globalThis.__farsiteClearDirty && globalThis.__farsiteClearDirty()",
            )
            .await;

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

        let cx = (loc["x"].as_f64().unwrap_or(0.0) + frame_ox as f64).round() as i64;
        let cy = (loc["y"].as_f64().unwrap_or(0.0) + frame_oy as f64).round() as i64;
        let left = loc["left"].as_f64().unwrap_or(0.0) + frame_ox as f64;
        let top = loc["top"].as_f64().unwrap_or(0.0) + frame_oy as f64;

        match action {
            ActionOp::Click => self.perform_pointer_click("mouse", cx, cy).await?,
            ActionOp::ClickAt { x, y } => {
                self.perform_pointer_click(
                    "mouse",
                    (left + *x as f64).round() as i64,
                    (top + *y as f64).round() as i64,
                )
                .await?;
            }
            ActionOp::DoubleClick => self.perform_pointer_double_click(cx, cy).await?,
            ActionOp::RightClick => self.perform_pointer_right_click(cx, cy).await?,
            ActionOp::Hover => {
                self.bidi
                    .send(
                        "input.performActions",
                        json!({
                            "context": self.context_id,
                            "actions": [{
                                "type": "pointer",
                                "id": "ptr",
                                "parameters": { "pointerType": "mouse" },
                                "actions": [
                                    { "type": "pointerMove", "x": cx, "y": cy, "duration": 0 }
                                ]
                            }]
                        }),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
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
                let (dx, dy) = self.locate_ref_center(*dst_ref).await?;
                self.perform_pointer_drag("mouse", cx, cy, dx, dy).await?;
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
                    (left + *from_x as f64).round() as i64,
                    (top + *from_y as f64).round() as i64,
                    (left + *to_x as f64).round() as i64,
                    (top + *to_y as f64).round() as i64,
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
            ActionOp::Select { value } => {
                let enc = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
                let _ = self
                    .eval_in_context(
                        &target_ctx,
                        &format!("globalThis.__farsiteSelectOption({local_id}, {enc})"),
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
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
        &self,
        pointer_type: &str,
        x: i64,
        y: i64,
    ) -> Result<(), ActionDiagnostic> {
        self.bidi
            .send(
                "input.performActions",
                json!({
                    "context": self.context_id,
                    "actions": [{
                        "type": "pointer",
                        "id": "ptr",
                        "parameters": { "pointerType": pointer_type },
                        "actions": [
                            { "type": "pointerMove", "x": x, "y": y, "duration": 0 },
                            { "type": "pointerDown", "button": 0 },
                            { "type": "pointerUp", "button": 0 }
                        ]
                    }]
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    async fn perform_pointer_double_click(&self, x: i64, y: i64) -> Result<(), ActionDiagnostic> {
        self.bidi
            .send(
                "input.performActions",
                json!({
                    "context": self.context_id,
                    "actions": [{
                        "type": "pointer",
                        "id": "ptr",
                        "parameters": { "pointerType": "mouse" },
                        "actions": [
                            { "type": "pointerMove", "x": x, "y": y, "duration": 0 },
                            { "type": "pointerDown", "button": 0 },
                            { "type": "pointerUp", "button": 0 },
                            { "type": "pointerDown", "button": 0 },
                            { "type": "pointerUp", "button": 0 }
                        ]
                    }]
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    async fn perform_pointer_right_click(&self, x: i64, y: i64) -> Result<(), ActionDiagnostic> {
        self.bidi
            .send(
                "input.performActions",
                json!({
                    "context": self.context_id,
                    "actions": [{
                        "type": "pointer",
                        "id": "ptr",
                        "parameters": { "pointerType": "mouse" },
                        "actions": [
                            { "type": "pointerMove", "x": x, "y": y, "duration": 0 },
                            { "type": "pointerDown", "button": 2 },
                            { "type": "pointerUp", "button": 2 }
                        ]
                    }]
                }),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        Ok(())
    }

    async fn locate_ref_center(&self, target: SnapshotRef) -> Result<(i64, i64), ActionDiagnostic> {
        validate_target_in_snapshot(&self.last_snapshot, target)?;
        let (frame_id, local_id) = split_frame_node_id(target.node_id);
        let (target_ctx, frame_ox, frame_oy) = self.resolve_frame_context(frame_id);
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
        Ok((
            (loc["x"].as_f64().unwrap_or(0.0) + frame_ox as f64).round() as i64,
            (loc["y"].as_f64().unwrap_or(0.0) + frame_oy as f64).round() as i64,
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
        let res = self
            .bidi
            .send(
                "script.evaluate",
                json!({
                    "expression": format!("globalThis.__farsiteResolveElement({local_id})"),
                    "target": { "context": target_ctx },
                    "awaitPromise": false,
                    "resultOwnership": "root"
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
        &self,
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
                        "id": "ptr",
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
        Ok(())
    }

    pub async fn mouse(&self, op: &MouseOp) -> Result<(), BidiError> {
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
                "actions": [{ "type": "pointerMove", "x": x.round() as i32, "y": y.round() as i32 }]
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
            MouseOp::Wheel { dx, dy } => json!([{
                "type": "wheel",
                "id": "wheel",
                "actions": [{ "type": "scroll", "x": 0, "y": 0, "deltaX": dx, "deltaY": dy }]
            }]),
        };
        let _ = self
            .bidi
            .send(
                "input.performActions",
                json!({ "context": self.context_id, "actions": actions }),
            )
            .await?;
        Ok(())
    }

    pub async fn scroll_page(&self, dx: i32, dy: i32) -> Result<(), BidiError> {
        let _ = self
            .eval_in_context(&self.context_id, &format!("window.scrollBy({dx}, {dy})"))
            .await?;
        Ok(())
    }

    pub async fn scroll_into_view(&self, target: SnapshotRef) -> Result<(), BidiError> {
        let nid = target.node_id;
        let _ = self
            .eval_in_context(
                &self.context_id,
                &format!(
                    "(() => {{ const el = globalThis.__farsiteNodeById && globalThis.__farsiteNodeById({nid}); if (el && el.scrollIntoView) el.scrollIntoView({{ block: 'center', inline: 'center' }}); return Boolean(el); }})()"
                ),
            )
            .await?;
        Ok(())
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
