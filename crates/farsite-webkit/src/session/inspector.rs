use super::{WebKitTab, bootstrap_script};
use crate::inspector::Page;
use crate::pipe::transport;
use crate::transport::WebKitError;
use farsite_proto::{EngineKind, FileChooserOp, PageSnapshot};
use farsite_runtime::{
    FRAME_ID_STRIDE, collect_snapshot_expr, decode_frame_snapshot, stitch_page_snapshot,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;

impl WebKitTab {
    pub(super) fn inspector_page(&self) -> Result<&Arc<Page>, WebKitError> {
        self.backend
            .page()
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
        self.backend
            .page()
            .map(|p| p.list_workers())
            .unwrap_or_default()
    }

    pub async fn eval_in_worker(
        &self,
        worker_id: &str,
        expression: &str,
    ) -> Result<String, WebKitError> {
        self.inspector_page()?
            .eval_worker_value(worker_id, expression)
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
            "(()=>{{const stringify=r=>{{if(r===undefined)return 'undefined';if(typeof r==='string')return r;try{{return JSON.stringify(r)}}catch(_){{return String(r)}}}};const r=(0,eval)({expr});return r&&typeof r.then==='function'?Promise.resolve(r).then(stringify):stringify(r)}})()"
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
        timeout: Duration,
    ) -> Result<(), WebKitError> {
        let page = self.inspector_page()?;
        tokio::time::timeout(timeout, async {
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
                let in_flight_empty = page.state.lock().unwrap().in_flight.is_empty();
                let tree = page.target("Page.getResourceTree", json!({})).await;
                if let Ok(tree) = tree
                    && loader.is_none_or(|l| {
                        l.is_empty() || tree["frameTree"]["frame"]["loaderId"].as_str() == Some(l)
                    })
                    && (loader.is_some() || in_flight_empty)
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
                        return self
                            .wait_for_navigation(
                                frame["loaderId"].as_str(),
                                Duration::from_secs(30),
                            )
                            .await;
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

    /// Resolve owners from the current frame contexts, verifying each window identity.
    pub(super) async fn frame_chain(
        &mut self,
        mut frame: u64,
    ) -> Result<Vec<(u64, String)>, WebKitError> {
        let mut chain = Vec::new();
        while frame != 0 {
            let (parent, owner) = *self
                .frame_owners
                .get(&frame)
                .ok_or_else(|| transport("frame owner is unavailable"))?;
            let index = self.eval_in_frame(frame, "(()=>{for(let i=0;i<parent.length;i++)if(parent.frames[i]===window)return i;return -1})()").await?
                .parse::<usize>().map_err(|_| transport("frame is detached"))?;
            let (_, local) = farsite_runtime::split_frame_node_id(owner);
            let resolve = format!(
                "const el=globalThis.__farsiteResolveElement({local}); if(!el||!el.isConnected||el.contentWindow!==window.frames[{index}]) throw new Error('frame owner detached');"
            );
            chain.push((parent, resolve));
            frame = parent;
        }
        Ok(chain)
    }

    pub(super) async fn scroll_frame_owners(&mut self, frame: u64) -> Result<(), WebKitError> {
        for (parent, resolve) in self.frame_chain(frame).await?.into_iter().rev() {
            self.eval_in_frame(parent, &format!("(()=>{{{resolve} el.scrollIntoView({{block:'center',inline:'center',behavior:'instant'}});return true}})()")).await?;
        }
        Ok(())
    }

    pub(super) async fn frame_point(
        &mut self,
        frame: u64,
        mut x: f64,
        mut y: f64,
        hit: bool,
    ) -> Result<(f32, f32), WebKitError> {
        for (parent, resolve) in self.frame_chain(frame).await? {
            let raw = self.eval_in_frame(parent, &format!(r#"(()=>{{{resolve}
                const r=el.getBoundingClientRect(), cs=getComputedStyle(el);
                const n=p=>parseFloat(cs[p])||0;
                const sx=r.width/(el.clientWidth+n('borderLeftWidth')+n('borderRightWidth')||1);
                const sy=r.height/(el.clientHeight+n('borderTopWidth')+n('borderBottomWidth')||1);
                const x=r.left+(n('borderLeftWidth')+n('paddingLeft')+{x})*sx;
                const y=r.top+(n('borderTopWidth')+n('paddingTop')+{y})*sy;
                if({hit}){{let root=el.getRootNode(),target=root.elementFromPoint(x,y);
                    if(target!==el)throw new Error('frame owner is occluded');
                    while(root.host){{const host=root.host;root=host.getRootNode();if(root.elementFromPoint(x,y)!==host)throw new Error('frame owner is occluded');}}
                }}
                return JSON.stringify([x,y]);}})()"#)).await?;
            [x, y] = serde_json::from_str(&raw).map_err(|_| transport("invalid frame geometry"))?;
        }
        Ok((x as f32, y as f32))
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
        let next = self.generation.max(1);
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

        for (wire_id, _url, parent) in frames {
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
            let expr = collect_snapshot_expr(id, 0.0, 0.0, next, id * FRAME_ID_STRIDE);
            if let Ok(raw) = page
                .evaluate_on_target(&target, &expr, Some(context), true)
                .await
                && let Some(raw) = raw.as_str()
                && let Ok(mut payload) = decode_frame_snapshot(raw)
            {
                payload.parent_frame_id = parent
                    .as_ref()
                    .and_then(|parent| page.state.lock().unwrap().frame_ids.get(parent).copied())
                    .or(Some(0));
                children.push((id, 0.0, 0.0, payload));
            }
        }
        // Associate each child with its actual DOM owner using the frame path.
        // Drop unresolved contexts so URL matching cannot attach them to the wrong iframe.
        let owners: Vec<_> = std::iter::once((0, &main))
            .chain(children.iter().map(|(id, _, _, p)| (*id, p)))
            .flat_map(|(parent, p)| {
                p.iframe_rects
                    .iter()
                    .filter_map(move |r| Some((parent, r.frame_path.clone()?, r.owner_node_id?)))
            })
            .collect();
        self.frame_owners.clear();
        children.retain_mut(|(id, _, _, child)| {
            if let Some((parent, _, owner)) = owners
                .iter()
                .find(|(_, path, _)| child.frame_path.as_ref() == Some(path))
            {
                child.parent_frame_id = Some(*parent);
                child.owner_node_id = Some(*owner);
                self.frame_owners.insert(*id, (*parent, *owner));
                true
            } else {
                false
            }
        });
        // A child whose parent could not be resolved cannot be safely placed either.
        loop {
            let ids: std::collections::HashSet<_> =
                children.iter().map(|(id, _, _, _)| *id).collect();
            let before = children.len();
            children.retain(|(_, _, _, child)| {
                child
                    .parent_frame_id
                    .is_some_and(|parent| parent == 0 || ids.contains(&parent))
            });
            if children.len() == before {
                break;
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
        match &self.backend {
            super::webdriver::Backend::Inspector(page) => {
                std::mem::take(&mut page.state.lock().unwrap().popups)
            }
            super::webdriver::Backend::Driver(driver) => driver.drain_popups().await,
        }
    }

    /// Adopt a popup discovered by drain_popups in the same browser context.
    pub async fn adopt_popup(&self, id: u64, proxy_id: &str) -> Result<Self, WebKitError> {
        let backend = match &self.backend {
            super::webdriver::Backend::Inspector(parent) => {
                let page = self
                    .client
                    .inspector
                    .as_ref()
                    .and_then(|b| b.page(proxy_id))
                    .filter(|p| p.context == parent.context)
                    .ok_or_else(|| transport("popup is not in this context"))?;
                page.wait_ready().await?;
                super::webdriver::Backend::Inspector(page)
            }
            super::webdriver::Backend::Driver(driver) => {
                super::webdriver::Backend::Driver(Box::new(driver.adopt(proxy_id).await?))
            }
        };
        let mut tab = Self {
            id,
            attached: false,
            client: self.client.clone(),
            session_id: if backend.page().is_some() {
                proxy_id.to_string()
            } else {
                self.session_id.clone()
            },
            backend,
            frame_owners: Default::default(),
            driver_document: None,
            doc_epoch: 1,
            last_dialog: Default::default(),
            url: "about:blank".into(),
            viewport: self.viewport,
            generation: 1,
            snapshot: self.snapshot.clone(),
            graph: self.graph.clone(),
            semantic_options: self.semantic_options,
            dialog_policy: self.dialog_policy.clone(),
            http_policy: self.http_policy.clone(),
            mocks: self.mocks.clone(),
            extra_headers: self.extra_headers.clone(),
            init_scripts: self.init_scripts.clone(),
        };
        if let Err(error) = tab.refresh_snapshot(self.semantic_options).await {
            tab.close().await;
            return Err(error);
        }
        Ok(tab)
    }

    pub async fn last_dialog_message(&self) -> Option<String> {
        if let Some(page) = self.backend.page() {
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
        self.backend
            .page()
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
