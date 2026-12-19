//! W3C WebDriver pointer/keyboard input actions, uploads, and scrolling for WebKit.

use super::{WebKitTab, diag_err, wd_key_value};
use crate::transport::WebKitError;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, MouseOp, Rect, RegionId, RegionKind,
    RegionSummary, SemanticDiff, SnapshotRef,
};
use farsite_semantic::{SemanticOptions, compute_diff_from_snapshot, validate_target_in_snapshot};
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
        let node = validate_target_in_snapshot(&self.snapshot, target)?;
        let before_graph = self.graph.clone();
        let before_url = self.url.clone();
        let nid = node.id;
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
        if matches!(
            action,
            ActionOp::Click
                | ActionOp::ClickAt { .. }
                | ActionOp::Tap
                | ActionOp::DoubleClick
                | ActionOp::RightClick
                | ActionOp::Hover
                | ActionOp::DragTo { .. }
                | ActionOp::Swipe { .. }
        ) && let Ok(raw_loc) = self.eval(&farsite_runtime::locate_node_js(nid)).await
            && let Ok(loc) = serde_json::from_str::<serde_json::Value>(&raw_loc)
            && let (Some(lx), Some(ly)) = (loc["x"].as_f64(), loc["y"].as_f64())
        {
            cx = lx.round() as i32;
            cy = ly.round() as i32;
            base_x = loc["left"].as_f64().unwrap_or(rect.x as f64) as f32;
            base_y = loc["top"].as_f64().unwrap_or(rect.y as f64) as f32;
        }

        let res: Result<(), WebKitError> = match action {
            ActionOp::Click | ActionOp::Tap => self.wd_click_element(nid, cx, cy).await,
            ActionOp::ClickAt { x, y } => {
                self.wd_click((base_x + *x).round() as i32, (base_y + *y).round() as i32, 0, 1)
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
            ActionOp::Focus => self
                .eval(&format!("(globalThis.__farsiteNodeById({nid})||{{focus(){{}}}}).focus()"))
                .await
                .map(|_| ()),
            ActionOp::Blur => self
                .eval(&format!("(globalThis.__farsiteNodeById({nid})||{{blur(){{}}}}).blur()"))
                .await
                .map(|_| ()),
            ActionOp::Check => self
                .eval(&format!(
                    "(() => {{ const el = globalThis.__farsiteNodeById({nid}); if (el && !el.checked) el.click(); }})()"
                ))
                .await
                .map(|_| ()),
            ActionOp::Uncheck => self
                .eval(&format!(
                    "(() => {{ const el = globalThis.__farsiteNodeById({nid}); if (el && el.checked) el.click(); }})()"
                ))
                .await
                .map(|_| ()),
            ActionOp::Type { text, clear } => {
                let enc = serde_json::to_string(text).unwrap_or_else(|_| "\"\"".into());
                self.eval(&format!(
                    "(() => {{ const el = globalThis.__farsiteNodeById({nid}); if (!el) return false; el.focus(); el.value = {clear} ? {enc} : String(el.value || '') + {enc}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); el.dispatchEvent(new Event('change', {{ bubbles: true }})); return true; }})()"
                ))
                .await
                .map(|_| ())
            }
            ActionOp::Press { key } => self.press_key(key).await,
            ActionOp::KeyDown { key } => self.key_event("keyDown", key).await,
            ActionOp::KeyUp { key } => self.key_event("keyUp", key).await,
            ActionOp::Select { value } => {
                let enc = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
                self.eval(&format!(
                    "(() => {{ const el = globalThis.__farsiteNodeById({nid}); if (!el) return false; el.value = {enc}; el.dispatchEvent(new Event('change', {{ bubbles: true }})); return true; }})()"
                ))
                .await
                .map(|_| ())
            }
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
        if let Err(e) = res
            && dialog_msg.is_none()
        {
            return Err(diag_err(DiagnosticCode::Detached, e.to_string()));
        }
        if dialog_msg.is_none()
            && matches!(
                action,
                ActionOp::Click
                    | ActionOp::ClickAt { .. }
                    | ActionOp::Tap
                    | ActionOp::DoubleClick
                    | ActionOp::Press { .. }
            )
        {
            tokio::time::sleep(Duration::from_millis(60)).await;
            let deadline = tokio::time::Instant::now() + _settle_timeout.min(Duration::from_secs(8));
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

    async fn upload_files(&mut self, nid: u64, paths: &[String]) -> Result<(), WebKitError> {
        use base64::Engine as _;
        let mut files_meta = Vec::with_capacity(paths.len());
        for p in paths {
            let norm = farsite_proto::normalize_os_path(p);
            let name = norm
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("file.bin")
                .to_string();
            let bytes = std::fs::read(&norm).unwrap_or_default();
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            files_meta.push(json!({ "name": name, "b64": b64 }));
        }
        let meta_json = serde_json::to_string(&files_meta).unwrap_or_else(|_| "[]".into());
        let _ = self
            .eval(&format!(
                "(() => {{ const el = globalThis.__farsiteNodeById({nid}); if (!el) return false; const dt = new DataTransfer(); for (const f of {meta_json}) {{ const raw = atob(f.b64); const u8 = new Uint8Array(raw.length); for (let i = 0; i < raw.length; i++) u8[i] = raw.charCodeAt(i); dt.items.add(new File([u8], f.name)); }} el.files = dt.files; el.dispatchEvent(new Event('change', {{ bubbles: true }})); return true; }})()"
            ))
            .await?;
        Ok(())
    }

    async fn wd_click_element(&self, nid: u64, cx: i32, cy: i32) -> Result<(), WebKitError> {
        if let Ok(val) = self
            .execute_sync(&format!(
                "const el = globalThis.__farsiteNodeById ? globalThis.__farsiteNodeById({nid}) : null; \
                 if (el) {{ \
                   globalThis.__farsiteNavToken = 1; \
                   globalThis.__farsiteNavPending = false; \
                   globalThis.__farsiteWkClicked = false; \
                   const __h = () => {{ globalThis.__farsiteWkClicked = true; }}; \
                   const __sub = (e) => {{ if (!e.defaultPrevented) globalThis.__farsiteNavPending = true; }}; \
                   const __clk = (e) => {{ \
                     if (e.defaultPrevented) return; \
                     const a = el.closest ? el.closest('a[href]') : null; \
                     if (a) {{ const hr = a.getAttribute('href') || ''; if (hr && !hr.startsWith('#') && !hr.startsWith('javascript:')) globalThis.__farsiteNavPending = true; }} \
                   }}; \
                   el.addEventListener('click', __h, {{ capture: true, once: true }}); \
                   document.addEventListener('submit', __sub, {{ once: true }}); \
                   el.addEventListener('click', __clk, {{ once: true }}); \
                   globalThis.__farsiteWkClickCleanup = () => {{ el.removeEventListener('click', __h, {{ capture: true }}); }}; \
                 }} \
                 return el;"
            ))
            .await
            && let Some(elem_id) = val
                .get("element-6066-11e4-a52e-4f735466cecf")
                .or_else(|| val.get("ELEMENT"))
                .and_then(|v| v.as_str())
        {
            let click_res = self
                .client
                .post(&self.session_id, &format!("/element/{elem_id}/click"), json!({}))
                .await;
            let not_interactable = matches!(
                &click_res,
                Err(WebKitError::Protocol { error, .. })
                    if error.contains("not interactable") || error.contains("intercepted")
            );
            if !not_interactable {
                click_res?;
            }
            // On macOS background sessions, safaridriver's NSEvent click can return 200 OK while
            // macOS silently drops the event without dispatching `click`; on Linux WebKitGTK,
            // inline image-wrapping anchors can return `element not interactable`. Verify whether
            // the native click fired; if not, dispatch DOM `el.click()`.
            let fired = self
                .execute_sync(
                    "if (globalThis.__farsiteWkClickCleanup) { try { globalThis.__farsiteWkClickCleanup(); } catch (_) {} } \
                     return Boolean(globalThis.__farsiteWkClicked);",
                )
                .await;
            if not_interactable || matches!(fired, Ok(serde_json::Value::Bool(false))) {
                let _ = self
                    .execute_sync(&format!(
                        "const el = globalThis.__farsiteNodeById ? globalThis.__farsiteNodeById({nid}) : null; \
                         if (el && typeof el.click === 'function') {{ el.click(); return true; }} \
                         return false;"
                    ))
                    .await;
            }
            return Ok(());
        }
        self.wd_click(cx, cy, 0, 1).await
    }

    async fn wd_click(&self, x: i32, y: i32, button: u8, count: u8) -> Result<(), WebKitError> {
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
        let _ = self
            .eval(&format!(
                "(() => {{ const el = globalThis.__farsiteNodeById && globalThis.__farsiteNodeById({nid}); if (el && el.scrollIntoView) el.scrollIntoView({{ block: 'center' }}); return Boolean(el); }})()"
            ))
            .await?;
        Ok(())
    }
}
