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
        self.act_impl(target, action, settle_timeout, options, false)
            .await
    }

    /// Explicitly insert text through the runtime's IME composition path.
    pub async fn type_composed(
        &mut self,
        target: SnapshotRef,
        text: &str,
        clear: bool,
        settle_timeout: Duration,
        options: SemanticOptions,
    ) -> Result<SemanticDiff, ActionDiagnostic> {
        self.act_impl(
            target,
            &ActionOp::Type {
                text: text.to_owned(),
                clear,
            },
            settle_timeout,
            options,
            true,
        )
        .await
    }

    async fn act_impl(
        &mut self,
        target: SnapshotRef,
        action: &ActionOp,
        settle_timeout: Duration,
        options: SemanticOptions,
        compose: bool,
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
        let live_pointer = click_options.is_some()
            || matches!(
                action,
                ActionOp::DoubleClick
                    | ActionOp::RightClick
                    | ActionOp::Hover
                    | ActionOp::Type { .. }
                    | ActionOp::Check
                    | ActionOp::Uncheck
                    | ActionOp::Drag { .. }
                    | ActionOp::DragTo { .. }
                    | ActionOp::Tap
                    | ActionOp::Swipe { .. }
            );
        let raw_node = if live_pointer {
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
        if let ActionOp::DragTo {
            target: destination,
        } = action
        {
            self.locate_ref_center(*destination).await?;
        }
        let loc = if live_pointer {
            let (force, trial, offset) = click_options
                .map(|(_, f, t, _, _, o)| (f, t, o))
                .unwrap_or((
                    false,
                    false,
                    match action {
                        ActionOp::Drag { from_x, from_y, .. } => Some((*from_x, *from_y)),
                        _ => None,
                    },
                ));
            let mut expr = farsite_runtime::prepare_action_js(local_id, force, offset);
            if matches!(action, ActionOp::Hover) {
                expr = format!(
                    r#"({expr}).then(raw => {{
                    const result = JSON.parse(raw);
                    if (result.reason !== "disabled") return raw;
                    const el = globalThis.__farsiteResolveElement({local_id});
                    if (!el?.isConnected) return JSON.stringify({{ok:false,reason:"detached"}});
                    const styles = getComputedStyle(el);
                    if (el.getAttribute("aria-hidden") === "true" || styles.visibility !== "visible" ||
                        styles.display === "none" || styles.contentVisibility === "hidden") {{
                        return JSON.stringify({{ok:false,reason:"hidden"}});
                    }}
                    function contains(ancestor, node) {{
                        for (let current = node; current; current = current.assignedSlot || current.parentNode || current.host) {{
                            if (ancestor === current) return true;
                        }}
                        return false;
                    }}
                    for (const rect of el.getClientRects()) {{
                        const left = Math.max(0, rect.left), right = Math.min(innerWidth, rect.right);
                        const top = Math.max(0, rect.top), bottom = Math.min(innerHeight, rect.bottom);
                        if (right <= left || bottom <= top) continue;
                        const x = (left + right)/2, y = (top + bottom)/2;
                        let root = el.getRootNode();
                        let hit = root.elementFromPoint(x,y);
                        if (!contains(el, hit)) continue;
                        let covered = false;
                        while (root.host) {{
                            const host = root.host;
                            root = host.getRootNode();
                            if (!contains(host, root.elementFromPoint(x,y))) {{ covered = true; break; }}
                        }}
                        if (!covered) return JSON.stringify({{...result,ok:true,reason:null,x,y}});
                    }}
                    return JSON.stringify({{ok:false,reason:"occluded"}});
                }})"#
                );
            }
            if matches!(action, ActionOp::Type { .. }) {
                expr = format!(
                    r#"({expr}).then(raw => {{
                    const r = JSON.parse(raw);
                    if (!r.ok) return raw;
                    const el = globalThis.__farsiteResolveElement({local_id});
                    if (!el || !el.isConnected) return JSON.stringify({{ok:false,reason:"detached"}});
                    const type = el.tagName === "INPUT" ? el.type : "";
                    if (el.readOnly || el.closest('[aria-readonly="true"]') ||
                        !(el.isContentEditable || el.tagName === "TEXTAREA" ||
                            ["text","search","email","url","tel","password","date","time","datetime-local","month","week","range","color","number"].includes(type))) {{
                        return JSON.stringify({{ok:false,reason:"readonly"}});
                    }}
                    r.inputType = type;
                    return JSON.stringify(r);
                }})"#
                );
            }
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
        let lx = loc["x"].as_f64().unwrap_or(0.0).round() as i64;
        let ly = loc["y"].as_f64().unwrap_or(0.0).round() as i64;
        let cx = (loc["x"].as_f64().unwrap_or(0.0) * sx + ox).round() as i64;
        let cy = (loc["y"].as_f64().unwrap_or(0.0) * sy + oy).round() as i64;
        let left = loc["left"].as_f64().unwrap_or(0.0) * sx + ox;
        let top = loc["top"].as_f64().unwrap_or(0.0) * sy + oy;
        let (click_ctx, click_x, click_y) = if frame_id != 0 {
            (target_ctx.clone(), lx, ly)
        } else {
            (self.context_id.clone(), cx, cy)
        };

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
                self.click_at_in_context(&click_ctx, click_x, click_y, button, count, modifiers)
                    .await
                    .map_err(detached)?;
            }
            ActionOp::DoubleClick => self
                .click_at_in_context(&click_ctx, click_x, click_y, "left", 2, &[])
                .await
                .map_err(detached)?,
            ActionOp::RightClick => self
                .click_at_in_context(&click_ctx, click_x, click_y, "right", 1, &[])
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
            ActionOp::Check | ActionOp::Uncheck => {
                let result = self
                    .eval_in_context(
                        &target_ctx,
                        &farsite_runtime::check_toggle_js(
                            local_id,
                            matches!(action, ActionOp::Check),
                        ),
                    )
                    .await
                    .map_err(detached)?;
                check_prepared(&serde_json::from_str(&result).unwrap_or(Value::Null))?;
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
                from_x: _,
                from_y: _,
                to_x,
                to_y,
                steps,
            } => {
                self.perform_pointer_drag(
                    "mouse",
                    cx,
                    cy,
                    (left + *to_x as f64 * sx).round() as i64,
                    (top + *to_y as f64 * sy).round() as i64,
                    *steps,
                )
                .await?;
            }
            ActionOp::Swipe { dx, dy, steps } => {
                self.perform_pointer_drag(
                    "touch",
                    cx,
                    cy,
                    cx + *dx as i64,
                    cy + *dy as i64,
                    *steps,
                )
                .await?;
            }
            ActionOp::Type { text, clear } => {
                let ty = loc["inputType"].as_str().unwrap_or("");
                if matches!(
                    ty,
                    "date"
                        | "time"
                        | "datetime-local"
                        | "month"
                        | "week"
                        | "range"
                        | "color"
                        | "number"
                ) {
                    let mut expr = farsite_runtime::set_typed_value_js(local_id, text);
                    // The shared runtime currently omits month and week from its typed-input helper.
                    if matches!(ty, "month" | "week") {
                        expr = format!(
                            r#"(() => {{
                            const el = globalThis.__farsiteResolveElement({local_id});
                            if (!el?.isConnected || el.disabled || el.readOnly) return JSON.stringify({{ok:false}});
                            el.focus();
                            Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value").set.call(el, {});
                            el.dispatchEvent(new Event("input", {{bubbles:true,composed:true}}));
                            el.dispatchEvent(new Event("change", {{bubbles:true}}));
                            return JSON.stringify({{ok:el.isConnected,value:el.value}});
                        }})()"#,
                            json!(text)
                        );
                    }
                    let expr = format!(
                        r#"(() => {{
                        const el = globalThis.__farsiteResolveElement({local_id});
                        if (!el?.isConnected || el.matches(":disabled") || el.readOnly ||
                            el.closest('[inert], [aria-disabled="true"], [aria-readonly="true"]')) return JSON.stringify({{ok:false}});
                        const expected = el.cloneNode(false);
                        expected.value = {};
                        if ({} !== "" && expected.value === "") return JSON.stringify({{ok:false,error:"invalid typed value"}});
                        const result = JSON.parse({expr});
                        return JSON.stringify({{...result,ok:result.ok && el.isConnected && result.value === expected.value}});
                    }})()"#,
                        json!(text),
                        json!(text)
                    );
                    let result = self
                        .eval_in_context(&target_ctx, &expr)
                        .await
                        .map_err(detached)?;
                    let value: Value = serde_json::from_str(&result).unwrap_or(Value::Null);
                    check_prepared(&value)?;
                } else {
                    if frame_id != 0 {
                        self.click_at_in_context(&click_ctx, click_x, click_y, "left", 1, &[])
                            .await
                            .map_err(detached)?;
                    } else {
                        self.perform_pointer_click("mouse", cx, cy).await?;
                    }
                    if *clear
                        && self
                            .eval_in_context(
                                &target_ctx,
                                &farsite_runtime::set_value_js(local_id, "", true),
                            )
                            .await
                            .map_err(detached)?
                            != "true"
                    {
                        return Err(diag_err(DiagnosticCode::Detached, "could not clear target"));
                    }
                    let focus_check = format!(
                        r#"(() => {{
                        const el = globalThis.__farsiteResolveElement({local_id});
                        if (!el?.isConnected || el.matches(":disabled") || el.readOnly ||
                            el.closest('[inert], [aria-disabled="true"], [aria-readonly="true"]')) return false;
                        const active = el.getRootNode().activeElement;
                        return active === el || (el.isContentEditable && active?.contains(el));
                    }})()"#
                    );
                    if self
                        .eval_in_context(&target_ctx, &focus_check)
                        .await
                        .map_err(detached)?
                        != "true"
                    {
                        return Err(diag_err(
                            DiagnosticCode::Detached,
                            "typing target lost focus or became non-editable",
                        ));
                    }
                    if compose || !text.is_ascii() {
                        let expr = format!(
                            "(globalThis.__farsiteComposeText || globalThis.__farsiteInsertComposition)({local_id}, {}, false)",
                            json!(text)
                        );
                        if self
                            .eval_in_context(&target_ctx, &expr)
                            .await
                            .map_err(detached)?
                            != "true"
                        {
                            return Err(diag_err(DiagnosticCode::Detached, "composition failed"));
                        }
                    } else {
                        self.type_focused(text).await.map_err(detached)?;
                    }
                }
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
        self.settle(settle_timeout).await?;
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
        let ctx = self.context_id.clone();
        self.click_at_in_context(&ctx, x, y, button, count, modifiers)
            .await
    }

    async fn click_at_in_context(
        &mut self,
        context: &str,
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
        if let Err(err) = self
            .bidi
            .send(
                "input.performActions",
                json!({"context": context, "actions": json!(actions)}),
            )
            .await
        {
            let _ = self
                .bidi
                .send("input.releaseActions", json!({"context": context}))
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
        if !target.matches_snapshot(&self.last_snapshot) {
            return Err(diag_err(
                DiagnosticCode::StaleRef,
                format!("stale ref {target}"),
            ));
        }
        if !self
            .last_snapshot
            .nodes
            .iter()
            .any(|node| node.id == target.node_id)
        {
            return Err(diag_err(
                DiagnosticCode::Detached,
                format!("detached ref {target}"),
            ));
        }
        let (frame_id, local_id) = split_frame_node_id(target.node_id);
        let target_ctx = self
            .resolve_frame_context(frame_id)
            .await
            .map_err(detached)?;
        let loc_str = self
            .eval_in_context(
                &target_ctx,
                &farsite_runtime::prepare_action_js(local_id, false, None),
            )
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
        let loc: Value = serde_json::from_str(&loc_str).unwrap_or(Value::Null);
        check_prepared_click(&loc, &self.last_snapshot, target, frame_id)?;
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
        self.settle(settle_timeout).await?;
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
        steps: u8,
    ) -> Result<(), ActionDiagnostic> {
        let steps = i64::from(steps.max(1));
        let mut actions = vec![
            pointer_move(x0, y0, 0),
            json!({"type":"pointerDown","button":0}),
        ];
        for i in 1..=steps {
            actions.push(pointer_move(
                x0 + (x1 - x0) * i / steps,
                y0 + (y1 - y0) * i / steps,
                16,
            ));
        }
        actions.push(json!({"type":"pointerUp","button":0}));
        self.bidi
            .send(
                "input.performActions",
                json!({
                    "context": self.context_id,
                    "actions": [{
                        "type": "pointer",
                        "id": if pointer_type == "mouse" { "mouse" } else { "finger1" },
                        "parameters": { "pointerType": pointer_type },
                        "actions": actions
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
        "disabled" | "inert" | "readonly" => DiagnosticCode::Disabled,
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
        if value["x"].is_number() && value["y"].is_number() {
            return Ok(());
        }
        return Err(diag_err(
            DiagnosticCode::Detached,
            "action preparation returned no live coordinates",
        ));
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
