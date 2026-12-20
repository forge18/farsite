//! Trusted CDP input dispatch, element actions, pointer/touch gestures, and key chords.

use super::{ChromeTab, KeyDispatchMode, diag_err};
use crate::snapshot::{FrameRoute, split_frame_node_id};
use crate::transport::CdpError;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, FileChooserOp, MouseOp, SemanticDiff, SnapshotRef,
    TouchOp,
};
use farsite_semantic::{
    SemanticOptions, compute_diff_from_snapshot, validate_action_target_in_snapshot,
};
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
        let target_route = self
            .resolve_frame_session(frame_id)
            .await
            .map_err(detached)?;
        let before_graph = self.graph.clone();
        let prev_url = self.last_snapshot.url.clone();

        let upload = matches!(
            action,
            ActionOp::Upload { .. } | ActionOp::UploadFiles { .. }
        );
        if upload {
            let _ = target_route
                .evaluate(
                    &self.cdp,
                    "globalThis.__farsiteClearDirty && globalThis.__farsiteClearDirty()",
                    true,
                )
                .await;
        }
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
            let mut expr = format!(
                "(globalThis.__farsiteClearDirty&&globalThis.__farsiteClearDirty(),{})",
                farsite_runtime::prepare_action_js(local_id, force, offset)
            );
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
            let loc = loop {
                let res = target_route
                    .evaluate(&self.cdp, &expr, true)
                    .await
                    .map_err(detached)?;
                let value: Value =
                    serde_json::from_str(res["result"]["value"].as_str().unwrap_or("null"))
                        .unwrap_or(Value::Null);
                if value["reason"] != "unstable" || tokio::time::Instant::now() >= deadline {
                    break value;
                }
            };
            check_prepared_click(&loc, &self.last_snapshot, target, frame_id)?;
            if trial {
                return Ok(compute_diff_from_snapshot(
                    &self.last_snapshot,
                    &before_graph,
                    &self.graph,
                    &prev_url,
                ));
            }
            loc
        } else if upload {
            Value::Null
        } else {
            let res = target_route
                .evaluate(
                    &self.cdp,
                    &format!(
                        "(globalThis.__farsiteClearDirty&&globalThis.__farsiteClearDirty(),{})",
                        farsite_runtime::locate_node_js(local_id)
                    ),
                    true,
                )
                .await
                .map_err(detached)?;
            let loc: Value =
                serde_json::from_str(res["result"]["value"].as_str().unwrap_or("null"))
                    .unwrap_or(Value::Null);
            if loc.is_null() {
                return Err(diag_err(
                    DiagnosticCode::Detached,
                    format!("ref {target} is no longer connected in DOM"),
                ));
            }
            loc
        };
        let transform = target_route
            .transform(&self.cdp, &self.frame_routes)
            .await
            .map_err(detached)?;
        let (cx, cy) = transform.point(
            loc["x"].as_f64().unwrap_or(0.0),
            loc["y"].as_f64().unwrap_or(0.0),
        );
        let (left, top) = transform.point(
            loc["left"].as_f64().unwrap_or(0.0),
            loc["top"].as_f64().unwrap_or(0.0),
        );

        match action {
            ActionOp::Click { .. } | ActionOp::ClickAt { .. } => {
                let (modifiers, _, _, button, count, _) = click_options.expect("click options");
                self.click_at(cx, cy, button, count, modifiers)
                    .await
                    .map_err(detached)?;
            }
            ActionOp::DoubleClick => {
                self.click_at(cx, cy, "left", 2, &[])
                    .await
                    .map_err(detached)?;
            }
            ActionOp::RightClick => {
                self.click_at(cx, cy, "right", 1, &[])
                    .await
                    .map_err(detached)?;
            }
            ActionOp::Hover => {
                self.send_mouse(json!({"type":"mouseMoved", "x":cx, "y":cy}))
                    .await
                    .map_err(detached)?;
            }
            ActionOp::Focus => {
                let _ = target_route
                    .evaluate(
                        &self.cdp,
                        &format!("globalThis.__farsiteFocusElement({local_id})"),
                        true,
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Blur => {
                let _ = target_route
                    .evaluate(
                        &self.cdp,
                        &format!("globalThis.__farsiteBlurElement({local_id})"),
                        true,
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            }
            ActionOp::Check | ActionOp::Uncheck => {
                let result = target_route
                    .evaluate(
                        &self.cdp,
                        &farsite_runtime::check_toggle_js(
                            local_id,
                            matches!(action, ActionOp::Check),
                        ),
                        true,
                    )
                    .await
                    .map_err(detached)?;
                check_prepared(
                    &serde_json::from_str(result["result"]["value"].as_str().unwrap_or("null"))
                        .unwrap_or(Value::Null),
                )?;
            }
            ActionOp::DragTo { target: dst_ref } => {
                let (dst_frame, dst_local) = split_frame_node_id(dst_ref.node_id);
                let fallback = (draggable && dst_frame == frame_id).then_some((
                    &target_route,
                    local_id,
                    dst_local,
                ));
                self.dispatch_mouse_drag(cx, cy, (cx, cy), Some(*dst_ref), 10, fallback)
                    .await?;
            }
            ActionOp::Press { key } => {
                let _ = target_route
                    .evaluate(
                        &self.cdp,
                        &format!("globalThis.__farsiteFocusElement({local_id})"),
                        true,
                    )
                    .await;
                self.dispatch_key_chord(key, KeyDispatchMode::Press).await?;
            }
            ActionOp::KeyDown { key } => {
                let _ = target_route
                    .evaluate(
                        &self.cdp,
                        &format!("globalThis.__farsiteFocusElement({local_id})"),
                        true,
                    )
                    .await;
                self.dispatch_key_chord(key, KeyDispatchMode::Down).await?;
            }
            ActionOp::KeyUp { key } => {
                self.dispatch_key_chord(key, KeyDispatchMode::Up).await?;
            }
            ActionOp::Drag {
                from_x: _,
                from_y: _,
                to_x,
                to_y,
                steps,
            } => {
                self.dispatch_mouse_drag(
                    cx,
                    cy,
                    (
                        left + *to_x as f64 * transform.sx,
                        top + *to_y as f64 * transform.sy,
                    ),
                    None,
                    (*steps).max(2),
                    None,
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
                    let result = target_route
                        .evaluate(&self.cdp, &expr, true)
                        .await
                        .map_err(detached)?;
                    let value: Value =
                        serde_json::from_str(result["result"]["value"].as_str().unwrap_or("null"))
                            .unwrap_or(Value::Null);
                    check_prepared(&value)?;
                } else {
                    self.dispatch_mouse_click(cx, cy).await?;
                    if *clear {
                        let result = target_route
                            .evaluate(
                                &self.cdp,
                                &farsite_runtime::set_value_js(local_id, "", true),
                                true,
                            )
                            .await
                            .map_err(detached)?;
                        if result["result"]["value"] != true {
                            return Err(diag_err(
                                DiagnosticCode::Detached,
                                "could not clear target",
                            ));
                        }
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
                    let focused = target_route
                        .evaluate(&self.cdp, &focus_check, true)
                        .await
                        .map_err(detached)?;
                    if focused["result"]["value"] != true {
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
                        let result = target_route
                            .evaluate(&self.cdp, &expr, true)
                            .await
                            .map_err(detached)?;
                        if result["result"]["value"] != true {
                            return Err(diag_err(DiagnosticCode::Detached, "composition failed"));
                        }
                    } else {
                        self.cdp
                            .send(
                                Some(&self.session_id),
                                "Input.insertText",
                                json!({"text":text}),
                            )
                            .await
                            .map_err(detached)?;
                        target_route.evaluate(&self.cdp, &format!("(() => {{ const el = globalThis.__farsiteResolveElement({local_id}); if (el) el.dispatchEvent(new Event('change', {{bubbles:true}})); }})()"), true).await.map_err(detached)?;
                    }
                }
            }
            ActionOp::Select { .. } | ActionOp::SelectMultiple { .. } => {
                let values = match action {
                    ActionOp::Select { value } => std::slice::from_ref(value),
                    ActionOp::SelectMultiple { values } => values.as_slice(),
                    _ => unreachable!(),
                };
                let res = target_route
                    .evaluate(
                        &self.cdp,
                        &farsite_runtime::select_options_js(local_id, values),
                        true,
                    )
                    .await
                    .map_err(detached)?;
                check_prepared(
                    &serde_json::from_str(res["result"]["value"].as_str().unwrap_or("null"))
                        .unwrap_or(Value::Null),
                )?;
            }
            ActionOp::Scroll { dx, dy } => {
                self.send_mouse(json!({"type":"mouseWheel","x":cx,"y":cy,"deltaX":dx,"deltaY":dy}))
                    .await
                    .map_err(detached)?;
            }
            ActionOp::Upload { path } => {
                self.set_file_input_files(&target_route, local_id, std::slice::from_ref(path))
                    .await?;
            }
            ActionOp::UploadFiles { paths } => {
                self.set_file_input_files(&target_route, local_id, paths)
                    .await?;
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
            self.yield_after_interactive_input().await;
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

    async fn yield_after_interactive_input(&self) {
        // Yield one animation frame + macrotask so Chrome registers any triggered form POST
        // or link navigation in `in_flight` / `document.readyState` before `settle()` runs.
        let _ = self
            .cdp
            .send_with_timeout(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({
                    "expression": "new Promise(r => requestAnimationFrame(() => setTimeout(r, 0)))",
                    "awaitPromise": true,
                    "returnByValue": true
                }),
                Duration::from_millis(120),
            )
            .await;
    }

    async fn dispatch_mouse_click(&mut self, x: f64, y: f64) -> Result<(), ActionDiagnostic> {
        self.click_at(x, y, "left", 1, &[]).await.map_err(detached)
    }

    async fn click_at(
        &mut self,
        x: f64,
        y: f64,
        button: &str,
        count: u8,
        modifiers: &[String],
    ) -> Result<(), CdpError> {
        let button = button.to_ascii_lowercase();
        let mask = modifiers.iter().fold(0, |mask, modifier| {
            mask | match modifier.to_ascii_lowercase().as_str() {
                "alt" | "option" => 1,
                "control" | "ctrl" => 2,
                "meta" | "cmd" | "command" => 4,
                "shift" => 8,
                _ => 0,
            }
        });
        self.send_mouse(json!({"type":"mouseMoved", "x":x, "y":y, "modifiers":mask}))
            .await?;
        for click_count in 1..=count.max(1) {
            for kind in ["mousePressed", "mouseReleased"] {
                self.send_mouse(json!({"type":kind, "x":x, "y":y, "button":button,
                    "clickCount":click_count, "modifiers":mask}))
                    .await?;
            }
        }
        Ok(())
    }

    async fn send_mouse(&mut self, mut params: Value) -> Result<(), CdpError> {
        if let Some(button) = params["button"].as_str() {
            params["button"] = json!(button.to_ascii_lowercase());
        }
        let bit = match params["button"].as_str() {
            Some("left") => 1,
            Some("right") => 2,
            Some("middle") => 4,
            Some("back") => 8,
            Some("forward") => 16,
            _ => 0,
        };
        let buttons = match params["type"].as_str() {
            Some("mousePressed") => self.mouse_buttons | bit,
            Some("mouseReleased") => self.mouse_buttons & !bit,
            _ => self.mouse_buttons,
        };
        params["buttons"] = json!(buttons);
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchMouseEvent",
                params.clone(),
            )
            .await?;
        self.mouse_buttons = buttons;
        if let (Some(x), Some(y)) = (params["x"].as_f64(), params["y"].as_f64()) {
            self.last_mouse_x = x;
            self.last_mouse_y = y;
        }
        Ok(())
    }

    async fn locate_ref_center(&self, target: SnapshotRef) -> Result<(f64, f64), ActionDiagnostic> {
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
        let route = self
            .resolve_frame_session(frame_id)
            .await
            .map_err(detached)?;
        let loc_res = route
            .evaluate(
                &self.cdp,
                &farsite_runtime::prepare_action_js(local_id, false, None),
                true,
            )
            .await
            .map_err(detached)?;
        let loc: Value =
            serde_json::from_str(loc_res["result"]["value"].as_str().unwrap_or("null"))
                .unwrap_or(Value::Null);
        check_prepared_click(&loc, &self.last_snapshot, target, frame_id)?;
        let transform = route
            .transform(&self.cdp, &self.frame_routes)
            .await
            .map_err(detached)?;
        Ok(transform.point(
            loc["x"].as_f64().unwrap_or(0.0),
            loc["y"].as_f64().unwrap_or(0.0),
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
            self.yield_after_interactive_input().await;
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
        target_route: &FrameRoute,
        local_id: u64,
        files: &[String],
    ) -> Result<(), ActionDiagnostic> {
        let target_sid = &target_route.session_id;
        let files: Vec<_> = files
            .iter()
            .map(|path| farsite_proto::format_display_path(&farsite_proto::normalize_os_path(path)))
            .collect();
        let eval = target_route
            .evaluate(
                &self.cdp,
                &format!("globalThis.__farsiteResolveElement({local_id})"),
                false,
            )
            .await
            .map_err(detached)?;
        let obj_id = eval["result"]["objectId"]
            .as_str()
            .ok_or_else(|| diag_err(DiagnosticCode::Detached, "file input handle missing"))?;
        let desc = self
            .cdp
            .send(
                Some(target_sid),
                "DOM.describeNode",
                json!({"objectId":obj_id}),
            )
            .await;
        let _ = self
            .cdp
            .send(
                Some(target_sid),
                "Runtime.releaseObject",
                json!({"objectId":obj_id}),
            )
            .await;
        let desc = desc.map_err(detached)?;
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
        &mut self,
        from_x: f64,
        from_y: f64,
        destination: (f64, f64),
        target: Option<SnapshotRef>,
        steps: u8,
        fallback: Option<(&FrameRoute, u64, u64)>,
    ) -> Result<(), ActionDiagnostic> {
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.setInterceptDrags",
                json!({"enabled":true}),
            )
            .await
            .map_err(detached)?;
        let result = self
            .dispatch_intercepted_drag(from_x, from_y, destination, target, steps, fallback)
            .await;
        if self.mouse_buttons & 1 != 0 {
            let _ = self
                .mouse(&MouseOp::Up {
                    button: "left".into(),
                })
                .await;
        }
        let disable = self
            .cdp
            .send(
                Some(&self.session_id),
                "Input.setInterceptDrags",
                json!({"enabled":false}),
            )
            .await;
        result?;
        disable.map_err(detached)?;
        Ok(())
    }

    async fn dispatch_intercepted_drag(
        &mut self,
        from_x: f64,
        from_y: f64,
        destination: (f64, f64),
        target: Option<SnapshotRef>,
        steps: u8,
        fallback: Option<(&FrameRoute, u64, u64)>,
    ) -> Result<(), ActionDiagnostic> {
        let mut events = self.cdp.subscribe();
        self.send_mouse(json!({"type":"mouseMoved", "x":from_x, "y":from_y}))
            .await
            .map_err(detached)?;
        self.send_mouse(
            json!({"type":"mousePressed", "x":from_x, "y":from_y, "button":"left", "clickCount":1}),
        )
        .await
        .map_err(detached)?;
        let (to_x, to_y) = if let Some(target) = target {
            // Start the drag while the source is still in view, before scrolling the destination.
            if fallback.is_some() {
                self.send_mouse(
                    json!({"type":"mouseMoved", "x":from_x + 6.0, "y":from_y, "button":"left"}),
                )
                .await
                .map_err(detached)?;
            }
            self.locate_ref_center(target).await?
        } else {
            destination
        };
        let n = steps.max(2) as usize;
        let mut drag_data = None;
        for i in 1..=n {
            let f = i as f64 / n as f64;
            let x = from_x + (to_x - from_x) * f;
            let y = from_y + (to_y - from_y) * f;
            self.send_mouse(json!({"type":"mouseMoved", "x":x, "y":y, "button":"left"}))
                .await
                .map_err(detached)?;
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
        if drag_data.is_none() && fallback.is_some() {
            drag_data = tokio::time::timeout(Duration::from_millis(250), async {
                while let Ok(event) = events.recv().await {
                    if event.session_id.as_deref() == Some(&self.session_id)
                        && event.method == "Input.dragIntercepted"
                    {
                        return Some(event.params["data"].clone());
                    }
                }
                None
            })
            .await
            .ok()
            .flatten();
        }
        if let Some(data) = drag_data {
            for kind in ["dragEnter", "dragOver", "drop"] {
                self.cdp
                    .send(
                        Some(&self.session_id),
                        "Input.dispatchDragEvent",
                        json!({"type":kind,"x":to_x,"y":to_y,"data":data}),
                    )
                    .await
                    .map_err(detached)?;
            }
        } else if let Some((route, source, destination)) = fallback {
            let res = route
                .evaluate(
                    &self.cdp,
                    &farsite_runtime::html5_drag_js(source, destination),
                    true,
                )
                .await
                .map_err(detached)?;
            check_prepared(
                &serde_json::from_str(res["result"]["value"].as_str().unwrap_or("null"))
                    .unwrap_or(Value::Null),
            )?;
        }
        self.send_mouse(
            json!({"type":"mouseReleased","x":to_x,"y":to_y,"button":"left","clickCount":1}),
        )
        .await
        .map_err(detached)?;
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

    pub async fn mouse(&mut self, op: &MouseOp) -> Result<(), CdpError> {
        let x = self.last_mouse_x;
        let y = self.last_mouse_y;
        match op {
            MouseOp::Move { x, y } => {
                self.send_mouse(json!({"type":"mouseMoved", "x":x, "y":y}))
                    .await
            }
            MouseOp::Down { button } => {
                self.send_mouse(
                    json!({"type":"mousePressed", "x":x, "y":y, "button":button, "clickCount":1}),
                )
                .await
            }
            MouseOp::Up { button } => {
                self.send_mouse(
                    json!({"type":"mouseReleased", "x":x, "y":y, "button":button, "clickCount":1}),
                )
                .await
            }
            MouseOp::Wheel { dx, dy } => {
                self.send_mouse(
                    json!({"type":"mouseWheel", "x":x, "y":y, "deltaX":dx, "deltaY":dy}),
                )
                .await
            }
            MouseOp::Click {
                x,
                y,
                button,
                click_count,
                modifiers,
            } => {
                self.click_at((*x).into(), (*y).into(), button, *click_count, modifiers)
                    .await
            }
            MouseOp::DoubleClick { x, y, button } => {
                self.click_at((*x).into(), (*y).into(), button, 2, &[])
                    .await
            }
        }
    }

    pub async fn touch(&mut self, op: &TouchOp) -> Result<Value, CdpError> {
        match *op {
            TouchOp::Tap { x, y } => {
                self.send_touch("touchStart", json!([{"x":x, "y":y, "id":1}]))
                    .await?;
            }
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
                for i in 0..=steps {
                    let fraction = f64::from(i) / f64::from(steps);
                    let radius = (f64::from(start_distance)
                        + (f64::from(end_distance) - f64::from(start_distance)) * fraction)
                        / 2.0;
                    let points = [(-1.0, 1), (1.0, 2)].map(|(sign, id)| json!({
                        "x":f64::from(x) + sign * radius * cos, "y":f64::from(y) + sign * radius * sin,
                        "id":id, "radiusX":5, "radiusY":5, "force":1.0
                    }));
                    if let Err(err) = self
                        .send_touch(
                            if i == 0 { "touchStart" } else { "touchMove" },
                            json!(points),
                        )
                        .await
                    {
                        let _ = self.send_touch("touchCancel", json!([])).await;
                        return Err(err);
                    }
                }
            }
        }
        self.send_touch("touchEnd", json!([])).await?;
        Ok(json!({"ok":true}))
    }

    async fn send_touch(&self, kind: &str, points: Value) -> Result<(), CdpError> {
        self.cdp
            .send(
                Some(&self.session_id),
                "Input.dispatchTouchEvent",
                json!({"type":kind, "touchPoints":points}),
            )
            .await?;
        Ok(())
    }

    pub async fn set_file_chooser(&mut self, paths: &[String]) -> Result<(), CdpError> {
        let paths = paths
            .iter()
            .map(|p| farsite_proto::format_display_path(&farsite_proto::normalize_os_path(p)))
            .collect();
        self.configure_file_chooser(Some(paths)).await
    }

    pub(super) async fn configure_file_chooser(
        &self,
        paths: Option<Vec<String>>,
    ) -> Result<(), CdpError> {
        let mut armed = self.shared.file_chooser_paths.lock().await;
        let enabled = paths.is_some();
        let previous = armed.is_some();
        if enabled != previous {
            let children = self.shared.child_frames.lock().await.clone();
            let mut changed: Vec<&str> = Vec::new();
            for sid in
                std::iter::once(&self.session_id).chain(children.iter().map(|c| &c.session_id))
            {
                let result = self
                    .cdp
                    .send(
                        Some(sid),
                        "Page.setInterceptFileChooserDialog",
                        json!({"enabled":enabled}),
                    )
                    .await;
                if let Err(err) = result {
                    for sid in changed {
                        let _ = self
                            .cdp
                            .send(
                                Some(sid),
                                "Page.setInterceptFileChooserDialog",
                                json!({"enabled":previous}),
                            )
                            .await;
                    }
                    return Err(err);
                }
                changed.push(sid);
            }
        }
        *armed = paths;
        Ok(())
    }

    pub async fn file_chooser(&mut self, op: &FileChooserOp) -> Result<Value, CdpError> {
        match op {
            FileChooserOp::Set { paths } => self.set_file_chooser(paths).await?,
            FileChooserOp::Clear => self.configure_file_chooser(None).await?,
            FileChooserOp::Status => {}
        }
        let paths = self.shared.file_chooser_paths.lock().await;
        Ok(json!({"armed":paths.is_some(), "paths":paths.as_deref().unwrap_or_default()}))
    }

    pub async fn scroll_page(&mut self, dx: i32, dy: i32) -> Result<(), CdpError> {
        let _ = self.eval(&format!("window.scrollBy({dx}, {dy})")).await?;
        Ok(())
    }

    pub async fn scroll_into_view(&mut self, target: SnapshotRef) -> Result<(), CdpError> {
        let (frame, local) = split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&self.last_snapshot)
            || !self
                .last_snapshot
                .nodes
                .iter()
                .any(|node| node.id == target.node_id)
        {
            return Err(crate::snapshot::detached_frame(frame));
        }
        let value = self.eval_in_frame(frame, &format!("(() => {{ const el = globalThis.__farsiteResolveElement({local}); if (!el || !el.isConnected) return false; el.scrollIntoView({{block:'center',inline:'center'}}); return true; }})()")).await?;
        if value != "true" {
            return Err(crate::snapshot::detached_frame(frame));
        }
        Ok(())
    }

    pub async fn scroll_container(
        &mut self,
        target: SnapshotRef,
        dx: i32,
        dy: i32,
    ) -> Result<Value, CdpError> {
        let (frame, local) = split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&self.last_snapshot)
            || !self
                .last_snapshot
                .nodes
                .iter()
                .any(|node| node.id == target.node_id)
        {
            return Err(crate::snapshot::detached_frame(frame));
        }
        let raw = self
            .eval_in_frame(
                frame,
                &format!("globalThis.__farsiteScrollContainer({local}, {dx}, {dy})"),
            )
            .await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| CdpError::Protocol {
            code: -1,
            message: e.to_string(),
        })?;
        if value["ok"] != true {
            return Err(crate::snapshot::detached_frame(frame));
        }
        Ok(value)
    }

    pub async fn highlight(&mut self, target: SnapshotRef) -> Result<Value, CdpError> {
        let (frame, local) = split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&self.last_snapshot)
            || !self
                .last_snapshot
                .nodes
                .iter()
                .any(|node| node.id == target.node_id)
        {
            return Err(crate::snapshot::detached_frame(frame));
        }
        let raw = self
            .eval_in_frame(frame, &format!("globalThis.__farsiteHighlight({local})"))
            .await?;
        let value: Value = serde_json::from_str(&raw).map_err(|e| CdpError::Protocol {
            code: -1,
            message: e.to_string(),
        })?;
        if value["highlighted"] != true {
            return Err(crate::snapshot::detached_frame(frame));
        }
        Ok(value)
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

fn detached(err: CdpError) -> ActionDiagnostic {
    diag_err(DiagnosticCode::Detached, err.to_string())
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
