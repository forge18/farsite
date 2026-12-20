//! WebKit pointer and keyboard input, uploads, and scrolling.

use super::{WebKitTab, diag_err};
use crate::transport::WebKitError;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, MouseOp, RegionId, RegionKind, RegionSummary,
    SemanticDiff, SnapshotRef, TouchOp,
};
use farsite_semantic::{
    SemanticOptions, compute_diff_from_snapshot, validate_action_target_in_snapshot,
};
use serde_json::{Value, json};
use std::time::Duration;

impl WebKitTab {
    pub async fn act(
        &mut self,
        target: SnapshotRef,
        action: &ActionOp,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<SemanticDiff, ActionDiagnostic> {
        let nid = target.node_id;
        let (frame, local) = farsite_runtime::split_frame_node_id(nid);
        let pointer_action = matches!(
            action,
            ActionOp::Click { .. }
                | ActionOp::ClickAt { .. }
                | ActionOp::Tap
                | ActionOp::DoubleClick
                | ActionOp::RightClick
                | ActionOp::Hover
                | ActionOp::Drag { .. }
                | ActionOp::DragTo { .. }
                | ActionOp::Swipe { .. }
                | ActionOp::Check
                | ActionOp::Uncheck
        );
        self.ensure_live_document().await?;
        let node = self.validate_ref(target)?;
        let draggable = node.attr("draggable") == Some("true");
        if !pointer_action {
            validate_action_target_in_snapshot(&self.snapshot, target, action)?;
        }
        if let ActionOp::DragTo { target: dest } = action {
            self.validate_ref(*dest)?;
        }
        let before_graph = self.graph.clone();
        let before_url = self.url.clone();
        if let Some(page) = self.backend.page() {
            page.state.lock().unwrap().last_dialog = None;
        }
        *self.last_dialog.lock().unwrap() = None;
        let forced = matches!(
            action,
            ActionOp::Click { force: true, .. } | ActionOp::ClickAt { force: true, .. }
        );
        let offset = match action {
            ActionOp::ClickAt { x, y, .. } => Some((*x, *y)),
            ActionOp::Drag { from_x, from_y, .. } => Some((*from_x, *from_y)),
            _ => None,
        };
        let mut point = (0.0, 0.0);
        let mut location = Value::Null;
        if pointer_action {
            self.scroll_frame_owners(frame)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            location = self
                .prepare_pointer(nid, forced, offset, settle_timeout)
                .await?;
            self.validate_ref(target)?;
            self.ensure_live_document().await?;
            point = self
                .frame_point(
                    frame,
                    location["x"].as_f64().unwrap(),
                    location["y"].as_f64().unwrap(),
                    !forced,
                )
                .await
                .map_err(|e| diag_err(DiagnosticCode::Occluded, e.to_string()))?;
        }
        let (cx, cy) = point;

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
                    x: cx,
                    y: cy,
                    button: button.clone().unwrap_or_else(|| "left".into()),
                    click_count: click_count.unwrap_or(1),
                    modifiers: modifiers.clone(),
                })
                .await
            }
            ActionOp::Tap if self.backend.page().is_none() => self.click(cx, cy, "left", 1).await,
            ActionOp::Tap => self.touch(&TouchOp::Tap { x: cx, y: cy }).await.map(|_| ()),
            ActionOp::ClickAt {
                button,
                click_count,
                modifiers,
                ..
            } => {
                self.mouse(&MouseOp::Click {
                    x: cx,
                    y: cy,
                    button: button.clone().unwrap_or_else(|| "left".into()),
                    click_count: click_count.unwrap_or(1),
                    modifiers: modifiers.clone(),
                })
                .await
            }
            ActionOp::DoubleClick => self.click(cx, cy, "left", 2).await,
            ActionOp::RightClick => self.click(cx, cy, "right", 1).await,
            ActionOp::Hover => self.mouse(&MouseOp::Move { x: cx, y: cy }).await,
            ActionOp::Focus | ActionOp::Blur => {
                self.focus_node(nid, local, matches!(action, ActionOp::Focus))
                    .await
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
                    Ok(_) => self.click(cx, cy, "left", 1).await,
                    Err(e) => Err(e),
                }
            }
            ActionOp::Type { text, clear } => self.type_node(nid, local, text, *clear).await,
            ActionOp::Press { key } => self.press_target(nid, local, key).await,
            ActionOp::KeyDown { key } => self.key_event("keyDown", key).await,
            ActionOp::KeyUp { key } => self.key_event("keyUp", key).await,
            ActionOp::Select { value } => {
                self.select_values(nid, local, std::slice::from_ref(value))
                    .await
            }
            ActionOp::SelectMultiple { values } => self.select_values(nid, local, values).await,
            ActionOp::Scroll { dx, dy } => self.scroll_page(*dx, *dy).await,
            ActionOp::Drag {
                to_x, to_y, steps, ..
            } => {
                let destination = self
                    .frame_point(
                        frame,
                        location["left"].as_f64().unwrap() + f64::from(*to_x),
                        location["top"].as_f64().unwrap() + f64::from(*to_y),
                        false,
                    )
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
                self.drag(point, destination, *steps).await
            }
            ActionOp::DragTo { target: dst } => {
                self.drag_to(nid, *dst, point, draggable, settle_timeout)
                    .await
            }
            ActionOp::Swipe { dx, dy, steps } => {
                self.swipe(point, (cx + *dx as f32, cy + *dy as f32), *steps)
                    .await
            }
            ActionOp::Upload { path } => self.upload_files(nid, std::slice::from_ref(path)).await,
            ActionOp::UploadFiles { paths } => self.upload_files(nid, paths).await,
        };
        if let Err(e) = res {
            return Err(diag_err(DiagnosticCode::Detached, e.to_string()));
        }
        if matches!(
            action,
            ActionOp::Click { .. }
                | ActionOp::ClickAt { .. }
                | ActionOp::Tap
                | ActionOp::Press { .. }
        ) {
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
        self.settle(settle_timeout).await?;
        self.generation += 1;
        let dialog_msg = match self.backend.page() {
            Some(page) => page.state.lock().unwrap().last_dialog.clone(),
            None => self.last_dialog.lock().unwrap().clone(),
        };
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

    pub(super) async fn ensure_live_document(&self) -> Result<(), ActionDiagnostic> {
        if let Ok(driver) = self.backend.driver() {
            let current = driver
                .document_token(false)
                .await
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            if current.is_none() || current != self.driver_document {
                return Err(diag_err(
                    DiagnosticCode::StaleRef,
                    "WebDriver document changed",
                ));
            }
        }
        Ok(())
    }

    pub(super) fn validate_ref(
        &self,
        target: SnapshotRef,
    ) -> Result<&farsite_proto::RawNode, ActionDiagnostic> {
        if !target.matches_snapshot(&self.snapshot)
            || self
                .backend
                .page()
                .is_some_and(|p| p.state.lock().unwrap().epoch != self.snapshot.doc_epoch)
        {
            return Err(diag_err(
                DiagnosticCode::StaleRef,
                format!("stale ref {target}"),
            ));
        }
        self.snapshot
            .nodes
            .iter()
            .find(|node| node.id == target.node_id)
            .ok_or_else(|| diag_err(DiagnosticCode::Detached, format!("detached ref {target}")))
    }

    async fn prepare_pointer(
        &mut self,
        nid: u64,
        force: bool,
        offset: Option<(f32, f32)>,
        timeout: Duration,
    ) -> Result<Value, ActionDiagnostic> {
        let (_, local) = farsite_runtime::split_frame_node_id(nid);
        let expr = farsite_runtime::prepare_action_js(local, force, offset);
        let result = tokio::time::timeout(timeout, async {
            loop {
                let raw = self
                    .eval_node(nid, &expr)
                    .await
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
                let value: Value = serde_json::from_str(&raw)
                    .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
                if value["reason"] != "unstable" {
                    return Ok(value);
                }
            }
        })
        .await
        .map_err(|_| {
            diag_err(
                DiagnosticCode::SettleTimeout,
                "action target did not settle",
            )
        })??;
        if result["ok"] != true || result["x"].as_f64().is_none() || result["y"].as_f64().is_none()
        {
            let code = match result["reason"].as_str() {
                Some("occluded") => DiagnosticCode::Occluded,
                Some("disabled" | "inert") => DiagnosticCode::Disabled,
                _ => DiagnosticCode::Detached,
            };
            return Err(diag_err(
                code,
                format!("live target is unavailable: {}", result["reason"]),
            ));
        }
        Ok(result)
    }

    async fn focus_node(&mut self, nid: u64, local: u64, focus: bool) -> Result<(), WebKitError> {
        let verb = if focus { "focus" } else { "blur" };
        let raw = self.eval_node(nid, &format!("(()=>{{const e=globalThis.__farsiteResolveElement({local});if(!e||!e.isConnected)return false;e.{verb}();return e.isConnected&&(e.getRootNode().activeElement===e)==={focus};}})()")).await?;
        if raw != "true" {
            return Err(crate::pipe::transport(format!(
                "{verb} postcondition failed"
            )));
        }
        Ok(())
    }

    async fn press_target(&mut self, nid: u64, local: u64, key: &str) -> Result<(), WebKitError> {
        self.focus_node(nid, local, true).await?;
        self.press_key(key).await
    }

    async fn type_node(
        &mut self,
        nid: u64,
        local: u64,
        text: &str,
        clear: bool,
    ) -> Result<(), WebKitError> {
        self.focus_node(nid, local, true).await?;
        if clear {
            // Select the editable text through DOM selection, then use native keyboard input.
            self.eval_node(nid,&format!("(()=>{{const el=globalThis.__farsiteNodeById({local}); if(el.isContentEditable){{const r=document.createRange();r.selectNodeContents(el);const s=getSelection();s.removeAllRanges();s.addRange(r);}}else if(el.select)el.select();}})()")).await?;
            if self.backend.page().is_none() || text.is_empty() {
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
        let raw = self
            .eval_node(nid, &farsite_runtime::select_options_js(local, values))
            .await?;
        let result: Value =
            serde_json::from_str(&raw).map_err(|e| crate::pipe::transport(e.to_string()))?;
        if result["ok"] != true {
            return Err(crate::pipe::transport(
                result["error"].as_str().unwrap_or("selection failed"),
            ));
        }
        let focused = self.eval_node(nid,&format!("(()=>{{const e=globalThis.__farsiteResolveElement({local});return !!e&&e.isConnected&&e.getRootNode().activeElement===e}})()")).await?;
        if focused != "true" {
            return Err(crate::pipe::transport("select did not retain focus"));
        }
        Ok(())
    }

    async fn upload_files(&mut self, nid: u64, paths: &[String]) -> Result<(), WebKitError> {
        let (frame, local) = farsite_runtime::split_frame_node_id(nid);
        if let Some(page) = self.backend.page() {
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

    async fn click(&self, x: f32, y: f32, button: &str, count: u8) -> Result<(), WebKitError> {
        self.mouse(&MouseOp::Click {
            x,
            y,
            button: button.into(),
            click_count: count,
            modifiers: vec![],
        })
        .await
    }

    async fn start_drag(&self, point: (f32, f32)) -> Result<(), WebKitError> {
        self.mouse(&MouseOp::Move {
            x: point.0,
            y: point.1,
        })
        .await?;
        self.mouse(&MouseOp::Down {
            button: "left".into(),
        })
        .await
    }

    async fn finish_drag(
        &self,
        from: (f32, f32),
        to: (f32, f32),
        steps: u8,
    ) -> Result<(), WebKitError> {
        let result = async {
            for i in 1..=steps.max(1) {
                let t = f32::from(i) / f32::from(steps.max(1));
                self.mouse(&MouseOp::Move {
                    x: from.0 + (to.0 - from.0) * t,
                    y: from.1 + (to.1 - from.1) * t,
                })
                .await?;
            }
            Ok(())
        }
        .await;
        let release = self
            .mouse(&MouseOp::Up {
                button: "left".into(),
            })
            .await;
        result.and(release)
    }

    async fn drag(&self, from: (f32, f32), to: (f32, f32), steps: u8) -> Result<(), WebKitError> {
        self.start_drag(from).await?;
        self.finish_drag(from, to, steps).await
    }

    async fn drag_to(
        &mut self,
        source: u64,
        dest: SnapshotRef,
        from: (f32, f32),
        draggable: bool,
        timeout: Duration,
    ) -> Result<(), WebKitError> {
        let (frame, local) = farsite_runtime::split_frame_node_id(dest.node_id);
        let (src_frame, src_local) = farsite_runtime::split_frame_node_id(source);
        if draggable && frame == src_frame {
            // WebKit native mouse events do not reliably start HTML5 drags.
            // Preserve a single DataTransfer from dragstart through drop, scrolling only after start.
            let raw = self.eval_node(source,&format!(r#"(()=>{{const src=globalThis.__farsiteResolveElement({src_local});
                if(!src||!src.isConnected)return false;
                const dt=new DataTransfer();
                const dispatch=(el,type)=>{{const r=el.getBoundingClientRect();return el.dispatchEvent(new DragEvent(type,{{bubbles:true,cancelable:true,composed:true,dataTransfer:dt,clientX:r.left+r.width/2,clientY:r.top+r.height/2}}));}};
                if(!dispatch(src,'dragstart'))return false;
                try{{const dst=globalThis.__farsiteResolveElement({local});if(!dst||!dst.isConnected)return false;
                dst.scrollIntoView({{block:'center',inline:'center',behavior:'instant'}});if(!dst.isConnected)return false;
                dispatch(dst,'dragenter');dispatch(dst,'dragover');if(!dst.isConnected)return false;dispatch(dst,'drop');return true;}}
                finally{{dispatch(src,'dragend');}}}})()"#)).await?;
            return if raw == "true" {
                Ok(())
            } else {
                Err(crate::pipe::transport(
                    "HTML5 drag destination detached or dragstart canceled",
                ))
            };
        }
        self.start_drag(from).await?;
        let destination = async {
            self.scroll_frame_owners(frame).await?;
            let loc = self
                .prepare_pointer(dest.node_id, false, None, timeout)
                .await
                .map_err(|d| crate::pipe::transport(d.message))?;
            self.frame_point(
                frame,
                loc["x"].as_f64().unwrap(),
                loc["y"].as_f64().unwrap(),
                true,
            )
            .await
        }
        .await;
        match destination {
            Ok(to) => self.finish_drag(from, to, 10).await,
            Err(e) => {
                let _ = self
                    .mouse(&MouseOp::Up {
                        button: "left".into(),
                    })
                    .await;
                Err(e)
            }
        }
    }

    async fn swipe(&self, from: (f32, f32), to: (f32, f32), steps: u8) -> Result<(), WebKitError> {
        if self.backend.page().is_some() {
            self.inspector_swipe(from, to, steps).await
        } else {
            self.backend.driver()?.swipe(from, to, steps).await
        }
    }

    pub async fn mouse(&self, op: &MouseOp) -> Result<(), WebKitError> {
        match &self.backend {
            super::webdriver::Backend::Inspector(_) => self.inspector_mouse(op).await,
            super::webdriver::Backend::Driver(driver) => driver.mouse(op).await,
        }
    }

    pub async fn press_key(&self, key: &str) -> Result<(), WebKitError> {
        let (modifiers, key) = if key == "+" {
            (vec![], key)
        } else {
            key.rsplit_once('+')
                .map_or((vec![], key), |(prefix, last)| {
                    (prefix.split('+').collect::<Vec<_>>(), last)
                })
        };
        if key.is_empty()
            || modifiers.iter().any(|modifier| {
                !matches!(
                    modifier.to_ascii_lowercase().as_str(),
                    "ctrl" | "control" | "alt" | "shift" | "meta" | "command"
                )
            })
        {
            return Err(crate::pipe::transport("invalid key chord"));
        }
        for modifier in &modifiers {
            self.key_event("keyDown", modifier).await?;
        }
        let result = async {
            self.key_event("keyDown", key).await?;
            self.key_event("keyUp", key).await
        }
        .await;
        for modifier in modifiers.into_iter().rev() {
            self.key_event("keyUp", modifier).await?;
        }
        result
    }

    pub async fn key_event(&self, kind: &str, key: &str) -> Result<(), WebKitError> {
        match &self.backend {
            super::webdriver::Backend::Inspector(_) => self.inspector_key(kind, key).await,
            super::webdriver::Backend::Driver(driver) => driver.key_event(kind, key).await,
        }
    }

    pub async fn type_focused(&self, text: &str) -> Result<(), WebKitError> {
        match &self.backend {
            super::webdriver::Backend::Inspector(page) => {
                page.target("Page.insertText", json!({"text":text})).await?;
                Ok(())
            }
            super::webdriver::Backend::Driver(driver) => driver.type_focused(text).await,
        }
    }

    pub async fn scroll_page(&mut self, dx: i32, dy: i32) -> Result<(), WebKitError> {
        let _ = self.eval(&format!("window.scrollBy({dx}, {dy})")).await?;
        Ok(())
    }

    pub async fn scroll_into_view(&mut self, target: SnapshotRef) -> Result<(), WebKitError> {
        self.ensure_live_document()
            .await
            .map_err(|d| crate::pipe::transport(d.message))?;
        self.validate_ref(target)
            .map_err(|d| crate::pipe::transport(d.message))?;
        let nid = target.node_id;
        let (frame, local) = farsite_runtime::split_frame_node_id(nid);
        self.scroll_frame_owners(frame).await?;
        let result = self.eval_node(nid,&format!("(()=>{{const el=globalThis.__farsiteResolveElement({local});if(!el||!el.isConnected)return false;el.scrollIntoView({{block:'center',inline:'center',behavior:'instant'}});return el.isConnected;}})()")).await?;
        if result != "true" {
            return Err(crate::pipe::transport("scroll target detached"));
        }
        Ok(())
    }
}
