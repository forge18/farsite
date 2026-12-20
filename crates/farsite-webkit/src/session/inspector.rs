use super::{WebKitTab, bootstrap_script};
use crate::inspector::Page;
use crate::pipe::transport;
use crate::transport::WebKitError;
use farsite_proto::{EngineKind, FileChooserOp, PageSnapshot};
use farsite_runtime::{
    FRAME_ID_STRIDE, collect_snapshot_expr, decode_frame_snapshot, match_iframe_offset,
    stitch_page_snapshot,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

impl WebKitTab {
    pub(super) fn inspector_page(&self) -> Result<&Arc<Page>, WebKitError> {
        self.page
            .as_ref()
            .ok_or_else(|| transport("operation requires the WebKit inspector backend"))
    }

    pub async fn raw_inspector(&self, method: &str, params: Value) -> Result<Value, WebKitError> {
        let page = self.inspector_page()?;
        if method.starts_with("Playwright.") {
            page.pipe.root(method, params).await
        } else if ["Emulation.", "Dialog.", "Target.", "Input."]
            .iter()
            .any(|prefix| method.starts_with(prefix))
        {
            page.proxy(method, params).await
        } else {
            page.target(method, params).await
        }
    }

    pub async fn set_show_paint_rects(&self, enabled: bool) -> Result<(), WebKitError> {
        self.inspector_page()?
            .target("Page.setShowPaintRects", json!({"result":enabled}))
            .await?;
        Ok(())
    }

    pub async fn list_workers(&self) -> Vec<Value> {
        self.page
            .as_ref()
            .map(|p| p.list_workers())
            .unwrap_or_default()
    }

    pub async fn eval_in_worker(
        &self,
        worker_id: &str,
        expression: &str,
    ) -> Result<String, WebKitError> {
        self.inspector_page()?
            .eval_worker(worker_id, expression)
            .await
    }

    pub async fn eval_worker(
        &self,
        worker_id: &str,
        expression: &str,
    ) -> Result<String, WebKitError> {
        self.eval_in_worker(worker_id, expression).await
    }

    pub(super) async fn inspector_eval(
        page: &Page,
        expression: &str,
        context: Option<(&str, i64)>,
    ) -> Result<String, WebKitError> {
        let expr = json!(expression);
        let wrapper = format!(
            "(()=>{{const stringify=r=>{{if(r===undefined)return 'undefined';if(typeof r==='string')return r;try{{return JSON.stringify(r)}}catch(_){{return String(r)}}}};const r=(0,eval)({expr});return r&&typeof r.then==='function'?r.then(stringify):stringify(r)}})()"
        );
        let value = if let Some((target, context)) = context {
            page.evaluate_on_target(target, &wrapper, Some(context), true)
                .await?
        } else {
            page.evaluate(&wrapper, None, true).await?
        };
        Ok(value
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| value.to_string()))
    }

    pub(super) async fn update_bootstrap(&self) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        page.state.lock().unwrap().settings.bootstrap = bootstrap_script(&self.init_scripts);
        page.install_bootstrap().await
    }

    pub(super) async fn wait_for_navigation(
        &self,
        loader: Option<&str>,
    ) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                {
                    let state = page.state.lock().unwrap();
                    if let Some(error) = &state.error {
                        return Err(transport(error.clone()));
                    }
                    if let Some((failed, error)) = &state.navigation_error
                        && loader.is_some_and(|wanted| wanted == failed)
                    {
                        return Err(transport(format!("WebKit navigation failed: {error}")));
                    }
                }
                let tree = page.target("Page.getResourceTree", json!({})).await;
                if let Ok(tree) = tree
                    && loader.is_none_or(|l| {
                        l.is_empty() || tree["frameTree"]["frame"]["loaderId"].as_str() == Some(l)
                    })
                    && let Ok(ready) = page.evaluate("document.readyState", None, true).await
                    && ready == "complete"
                {
                    if let Some(url) = tree["frameTree"]["frame"]["url"].as_str() {
                        page.state.lock().unwrap().document_url = url.to_string();
                    }
                    return Ok(());
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| transport("WebKit navigation did not settle"))?
    }

    pub(super) async fn history_navigation(&self, method: &str) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        let _ = page.capture_origins().await;
        self.update_bootstrap().await?;
        let before =
            page.target("Page.getResourceTree", json!({})).await?["frameTree"]["frame"].clone();
        page.target(method, json!({})).await?;
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Ok(tree) = page.target("Page.getResourceTree", json!({})).await {
                    let frame = &tree["frameTree"]["frame"];
                    if frame["loaderId"] != before["loaderId"] || frame["url"] != before["url"] {
                        return self.wait_for_navigation(frame["loaderId"].as_str()).await;
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .map_err(|_| transport("WebKit history navigation did not settle"))?
    }

    pub(super) async fn frame_context(&self, frame: u64) -> Result<(String, i64), WebKitError> {
        let page = self.inspector_page()?;
        let wire_id = page
            .state
            .lock()
            .unwrap()
            .frame_ids
            .iter()
            .find(|(_, id)| **id == frame)
            .map(|(id, _)| id.clone())
            .ok_or_else(|| transport(format!("unknown frame {frame}")))?;
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let changed = page.changed.notified();
                if let Some(context) = page.state.lock().unwrap().context_for_frame(&wire_id) {
                    return context;
                }
                changed.await;
            }
        })
        .await
        .map_err(|_| transport(format!("frame {frame} has no execution context")))
    }

    pub(super) async fn eval_node(
        &mut self,
        node: u64,
        expression: &str,
    ) -> Result<String, WebKitError> {
        let (frame, _) = farsite_runtime::split_frame_node_id(node);
        self.eval_in_frame(frame, expression).await
    }

    pub(super) fn qualify_snapshot(&self, snap: &mut PageSnapshot) {
        snap.tab_id = self.id;
        snap.doc_epoch = self.doc_epoch;
        for node in &mut snap.nodes {
            if let Some(reference) = &mut node.occluded_by {
                reference.tab_id = Some(self.id);
                reference.doc_epoch = Some(self.doc_epoch);
            }
        }
        for reference in &mut snap.removed_refs {
            reference.tab_id = Some(self.id);
            reference.doc_epoch = Some(self.doc_epoch);
        }
    }

    pub(super) async fn refresh_inspector_snapshot(
        &mut self,
        opts: SemanticOptions,
    ) -> Result<&PageSnapshot, WebKitError> {
        let page = self.inspector_page()?.clone();
        page.finish_storage_restore().await?;
        let next = self.generation + 1;
        let raw = page
            .evaluate(&collect_snapshot_expr(0, 0.0, 0.0, next, 0), None, true)
            .await?;
        let main = decode_frame_snapshot(
            raw.as_str()
                .ok_or_else(|| transport("missing snapshot payload"))?,
        )
        .map_err(transport)?;
        let tree = page.target("Page.getResourceTree", json!({})).await?;
        let mut children = Vec::new();
        let mut frames = Vec::new();
        collect_frames(&tree["frameTree"], &mut frames);
        let frame_targets = page.state.lock().unwrap().frame_targets.clone();
        for target in frame_targets {
            if let Ok(tree) = page
                .pipe
                .target(&page.id, &target, "Page.getResourceTree", json!({}))
                .await
            {
                add_frame(&tree["frameTree"]["frame"], &mut frames);
                collect_frames(&tree["frameTree"], &mut frames);
            }
        }

        for (wire_id, url, parent) in frames {
            let (id, context) = {
                let mut state = page.state.lock().unwrap();
                let next_id = state.frame_ids.values().max().copied().unwrap_or(0) + 1;
                let id = *state.frame_ids.entry(wire_id.clone()).or_insert(next_id);
                let context = state.context_for_frame(&wire_id);
                (id, context)
            };
            let Some((target, context)) = context else {
                continue;
            };
            let rects = if let Some(parent) = parent.as_ref() {
                children
                    .iter()
                    .find(|(child_id, _, _, _)| {
                        let state = page.state.lock().unwrap();
                        state.frame_ids.get(parent) == Some(child_id)
                    })
                    .map(
                        |(_, _, _, payload): &(
                            u64,
                            f32,
                            f32,
                            farsite_runtime::FrameSnapshotPayload,
                        )| &payload.iframe_rects,
                    )
                    .unwrap_or(&main.iframe_rects)
            } else {
                &main.iframe_rects
            };
            let (x, y) = match_iframe_offset(rects, &url);
            let expr = collect_snapshot_expr(id, x, y, next, id * FRAME_ID_STRIDE);
            if let Ok(raw) = page
                .evaluate_on_target(&target, &expr, Some(context), true)
                .await
                && let Some(raw) = raw.as_str()
                && let Ok(payload) = decode_frame_snapshot(raw)
            {
                children.push((id, x, y, payload));
            }
        }
        self.doc_epoch = page.state.lock().unwrap().epoch;
        self.generation = next;
        self.url = main.url.clone();
        let mut snap = stitch_page_snapshot(EngineKind::Webkit, main, children, next, None);
        self.qualify_snapshot(&mut snap);
        self.graph = SemanticGraph::from_snapshot(&snap, opts);
        self.snapshot = snap;
        Ok(&self.snapshot)
    }

    pub async fn drain_popups(&mut self) -> Vec<String> {
        self.page
            .as_ref()
            .map(|p| std::mem::take(&mut p.state.lock().unwrap().popups))
            .unwrap_or_default()
    }

    /// Adopt a popup discovered by drain_popups in the same browser context.
    pub async fn adopt_popup(&self, id: u64, proxy_id: &str) -> Result<Self, WebKitError> {
        let parent = self.inspector_page()?;
        let page = self
            .client
            .inspector
            .as_ref()
            .and_then(|b| b.page(proxy_id))
            .filter(|p| p.context == parent.context)
            .ok_or_else(|| transport("popup is not in this context"))?;
        page.wait_ready().await?;
        let mut tab = Self {
            id,
            attached: false,
            client: self.client.clone(),
            session_id: proxy_id.to_string(),
            page: Some(page),
            doc_epoch: 1,
            last_dialog: Default::default(),
            url: "about:blank".into(),
            viewport: self.viewport,
            generation: 0,
            snapshot: self.snapshot.clone(),
            graph: self.graph.clone(),
            dialog_policy: self.dialog_policy.clone(),
            http_policy: self.http_policy.clone(),
            mocks: self.mocks.clone(),
            extra_headers: self.extra_headers.clone(),
            init_scripts: self.init_scripts.clone(),
        };
        tab.refresh_snapshot(SemanticOptions::default()).await?;
        Ok(tab)
    }

    pub async fn last_dialog_message(&self) -> Option<String> {
        if let Some(page) = &self.page {
            return page.state.lock().unwrap().last_dialog.take();
        }
        self.last_dialog.lock().unwrap().take()
    }

    pub async fn file_chooser(&mut self, op: &FileChooserOp) -> Result<Value, WebKitError> {
        let page = self.inspector_page()?;
        let chooser = page.state.lock().unwrap().chooser.clone();
        match op {
            FileChooserOp::Status => Ok(json!({"pending":chooser.is_some()})),
            FileChooserOp::Clear | FileChooserOp::Set { .. } => {
                let (target, object) =
                    chooser.ok_or_else(|| transport("no pending file chooser"))?;
                let paths = match op {
                    FileChooserOp::Set { paths } => paths.as_slice(),
                    _ => &[],
                };
                page.set_files(&target, &object, paths).await?;
                page.state.lock().unwrap().chooser = None;
                Ok(json!({"pending":false,"files":paths.len()}))
            }
        }
    }

    pub async fn downloads(&self) -> Vec<Value> {
        self.page
            .as_ref()
            .map(|p| p.state.lock().unwrap().downloads.clone())
            .unwrap_or_default()
    }
}

fn collect_frames(tree: &Value, frames: &mut Vec<(String, String, Option<String>)>) {
    if let Some(children) = tree["childFrames"].as_array() {
        for child in children {
            add_frame(&child["frame"], frames);
            collect_frames(child, frames);
        }
    }
}

fn add_frame(frame: &Value, frames: &mut Vec<(String, String, Option<String>)>) {
    if let Some(id) = frame["id"].as_str()
        && !frames.iter().any(|(existing, _, _)| existing == id)
    {
        frames.push((
            id.to_string(),
            frame["url"].as_str().unwrap_or("").to_string(),
            frame["parentId"].as_str().map(str::to_string),
        ));
    }
}
