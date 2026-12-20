//! CDP snapshots and exact frame-owner routing, including in-process iframes.

use crate::transport::{CdpConnection, CdpError};
use farsite_proto::{EngineKind, PageSnapshot};
use farsite_runtime::{
    FrameSnapshotPayload, collect_snapshot_expr, decode_frame_snapshot, stitch_page_snapshot,
};
use serde_json::{Value, json};
use std::collections::HashSet;

pub use farsite_runtime::{FRAME_ID_STRIDE, PRELOAD_SCRIPT, split_frame_node_id};

#[derive(Debug, Clone)]
pub struct ChildFrameSession {
    pub frame_idx: u64,
    pub session_id: String,
    pub url: String,
    pub target_id: String,
    pub parent_session_id: String,
}

#[derive(Debug, Clone)]
pub(crate) struct FrameRoute {
    pub frame_idx: u64,
    pub protocol_id: String,
    pub loader_id: String,
    pub session_id: String,
    pub parent_idx: Option<u64>,
    pub parent_session: Option<String>,
}

impl FrameRoute {
    pub fn main(session_id: &str) -> Self {
        Self {
            frame_idx: 0,
            protocol_id: String::new(),
            loader_id: String::new(),
            session_id: session_id.into(),
            parent_idx: None,
            parent_session: None,
        }
    }

    async fn owner_object(&self, cdp: &CdpConnection) -> Result<String, CdpError> {
        let parent = self
            .parent_session
            .as_deref()
            .ok_or_else(|| detached_frame(self.frame_idx))?;
        let owner = cdp
            .send(
                Some(parent),
                "DOM.getFrameOwner",
                json!({"frameId": self.protocol_id}),
            )
            .await?;
        let backend = owner["backendNodeId"]
            .as_u64()
            .ok_or_else(|| detached_frame(self.frame_idx))?;
        let resolved = cdp
            .send(
                Some(parent),
                "DOM.resolveNode",
                json!({"backendNodeId":backend}),
            )
            .await?;
        resolved["object"]["objectId"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| detached_frame(self.frame_idx))
    }

    async fn call_owner(
        &self,
        cdp: &CdpConnection,
        function: &str,
        args: Value,
        by_value: bool,
    ) -> Result<Value, CdpError> {
        let parent = self
            .parent_session
            .as_deref()
            .ok_or_else(|| detached_frame(self.frame_idx))?;
        let object_id = self.owner_object(cdp).await?;
        let result = cdp
            .send(
                Some(parent),
                "Runtime.callFunctionOn",
                json!({
                    "objectId":object_id, "functionDeclaration":function, "arguments":args,
                    "returnByValue":by_value, "awaitPromise":true
                }),
            )
            .await;
        let _ = cdp
            .send(
                Some(parent),
                "Runtime.releaseObject",
                json!({"objectId":object_id}),
            )
            .await;
        checked_eval(result?)
    }

    pub async fn evaluate(
        &self,
        cdp: &CdpConnection,
        expression: &str,
        by_value: bool,
    ) -> Result<Value, CdpError> {
        if self.parent_session.as_deref() == Some(self.session_id.as_str()) {
            // The exact owner, rather than its URL, identifies same-origin in-process frames.
            if let Ok(val) = self
                .call_owner(
                    cdp,
                    "function(expr) { return this.contentWindow.eval(expr); }",
                    json!([{"value":expression}]),
                    by_value,
                )
                .await
            {
                return Ok(val);
            }
            // Cross-origin in-process iframes (e.g. chrome-headless-shell without site isolation)
            // block parent `contentWindow.eval`; run in a persistent isolated world for `frameId`.
            let world = cdp
                .send(
                    Some(&self.session_id),
                    "Page.createIsolatedWorld",
                    json!({
                        "frameId": self.protocol_id,
                        "worldName": "farsite_frame"
                    }),
                )
                .await?;
            let ctx_id = world["executionContextId"]
                .as_i64()
                .ok_or_else(|| detached_frame(self.frame_idx))?;
            return checked_eval(
                cdp.send(
                    Some(&self.session_id),
                    "Runtime.evaluate",
                    json!({
                        "contextId": ctx_id,
                        "expression": expression,
                        "returnByValue": by_value,
                        "awaitPromise": true
                    }),
                )
                .await?,
            );
        }
        checked_eval(
            cdp.send(
                Some(&self.session_id),
                "Runtime.evaluate",
                json!({
                    "expression":expression, "returnByValue":by_value, "awaitPromise":true
                }),
            )
            .await?,
        )
    }

    async fn local_transform(&self, cdp: &CdpConnection) -> Result<FrameTransform, CdpError> {
        let result = self.call_owner(cdp, r#"function() {
            const r = this.getBoundingClientRect(), cs = getComputedStyle(this);
            const n = property => parseFloat(cs[property]) || 0;
            const sx = r.width / (this.clientWidth + n("borderLeftWidth") + n("borderRightWidth") || 1);
            const sy = r.height / (this.clientHeight + n("borderTopWidth") + n("borderBottomWidth") || 1);
            return [r.left + (n("borderLeftWidth") + n("paddingLeft")) * sx,
                    r.top + (n("borderTopWidth") + n("paddingTop")) * sy, sx, sy];
        }"#, json!([]), true).await?;
        let value = &result["result"]["value"];
        let number = |index: usize| {
            value[index]
                .as_f64()
                .ok_or_else(|| detached_frame(self.frame_idx))
        };
        Ok(FrameTransform {
            x: number(0)?,
            y: number(1)?,
            sx: number(2)?,
            sy: number(3)?,
        })
    }

    pub async fn transform(
        &self,
        cdp: &CdpConnection,
        routes: &[Self],
    ) -> Result<FrameTransform, CdpError> {
        let mut transform = FrameTransform {
            x: 0.0,
            y: 0.0,
            sx: 1.0,
            sy: 1.0,
        };
        let mut current = self;
        while let Some(parent) = current.parent_idx {
            let outer = current.local_transform(cdp).await?;
            (transform.x, transform.y) = outer.point(transform.x, transform.y);
            transform.sx *= outer.sx;
            transform.sy *= outer.sy;
            current = routes
                .iter()
                .find(|route| route.frame_idx == parent)
                .ok_or_else(|| detached_frame(parent))?;
        }
        Ok(transform)
    }

    pub async fn verify_document(&self, cdp: &CdpConnection) -> Result<(), CdpError> {
        let tree = cdp
            .send(Some(&self.session_id), "Page.getFrameTree", json!({}))
            .await?;
        let mut frames = Vec::new();
        collect_tree(&tree["frameTree"], &self.session_id, None, &mut frames);
        if frames
            .iter()
            .any(|frame| frame.id == self.protocol_id && frame.loader_id == self.loader_id)
        {
            Ok(())
        } else {
            Err(detached_frame(self.frame_idx))
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct FrameTransform {
    pub x: f64,
    pub y: f64,
    pub sx: f64,
    pub sy: f64,
}

impl FrameTransform {
    pub fn point(self, x: f64, y: f64) -> (f64, f64) {
        (self.x + x * self.sx, self.y + y * self.sy)
    }
}

fn checked_eval(result: Value) -> Result<Value, CdpError> {
    if let Some(exception) = result.get("exceptionDetails") {
        return Err(CdpError::Protocol {
            code: -1,
            message: exception["exception"]["description"]
                .as_str()
                .or_else(|| exception["text"].as_str())
                .unwrap_or("JS evaluation error")
                .into(),
        });
    }
    Ok(result)
}

pub(crate) fn detached_frame(frame_id: u64) -> CdpError {
    CdpError::Protocol {
        code: -1,
        message: format!("Detached frame {frame_id}"),
    }
}

pub async fn ensure_preload_installed(
    cdp: &CdpConnection,
    session_id: &str,
) -> Result<(), CdpError> {
    FrameRoute::main(session_id)
        .evaluate(cdp, PRELOAD_SCRIPT, false)
        .await?;
    Ok(())
}

#[derive(Clone)]
struct ProtocolFrame {
    id: String,
    loader_id: String,
    parent: Option<String>,
    session: String,
}

fn collect_tree(
    node: &Value,
    session: &str,
    parent: Option<&str>,
    frames: &mut Vec<ProtocolFrame>,
) {
    let frame = &node["frame"];
    let Some(id) = frame["id"].as_str() else {
        return;
    };
    frames.push(ProtocolFrame {
        id: id.to_owned(),
        loader_id: frame["loaderId"].as_str().unwrap_or_default().to_owned(),
        parent: parent
            .or_else(|| frame["parentId"].as_str())
            .map(str::to_owned),
        session: session.to_owned(),
    });
    if let Some(children) = node["childFrames"].as_array() {
        for child in children {
            collect_tree(child, session, Some(id), frames);
        }
    }
}

pub async fn collect_page_snapshot(
    cdp: &CdpConnection,
    main_session_id: &str,
    child_frames: &[ChildFrameSession],
    generation: u64,
    active_dialog: Option<String>,
) -> Result<PageSnapshot, CdpError> {
    let (snapshot, _, _) = collect_page_snapshot_with_routes(
        cdp,
        main_session_id,
        child_frames,
        generation,
        active_dialog,
        &[],
        &mut 1,
    )
    .await?;
    Ok(snapshot)
}

pub(crate) async fn collect_page_snapshot_with_routes(
    cdp: &CdpConnection,
    main_session_id: &str,
    child_frames: &[ChildFrameSession],
    generation: u64,
    active_dialog: Option<String>,
    previous: &[FrameRoute],
    next_idx: &mut u64,
) -> Result<(PageSnapshot, Vec<FrameRoute>, Option<String>), CdpError> {
    let main = FrameRoute::main(main_session_id);
    let mut main_payload = match eval_frame_snapshot(cdp, &main, 0.0, 0.0, generation).await {
        Ok(payload) => payload,
        Err(_) => {
            ensure_preload_installed(cdp, main_session_id).await?;
            eval_frame_snapshot(cdp, &main, 0.0, 0.0, generation).await?
        }
    };
    let tree = cdp
        .send(Some(main_session_id), "Page.getFrameTree", json!({}))
        .await?;
    let mut frames = Vec::new();
    collect_tree(&tree["frameTree"], main_session_id, None, &mut frames);
    let mut main = main;
    if let Some(root) = frames.first() {
        main.protocol_id = root.id.clone();
        main.loader_id = root.loader_id.clone();
    }

    // A remote iframe has its own Page tree. Merge by protocol frame ID, preserving its parent.
    for child in child_frames {
        let Ok(tree) = cdp
            .send(Some(&child.session_id), "Page.getFrameTree", json!({}))
            .await
        else {
            continue;
        };
        let mut remote = Vec::new();
        collect_tree(&tree["frameTree"], &child.session_id, None, &mut remote);
        for frame in remote {
            if let Some(existing) = frames.iter_mut().find(|f| f.id == frame.id) {
                existing.session = frame.session;
                existing.loader_id = frame.loader_id;
                if frame.parent.is_some() {
                    existing.parent = frame.parent;
                }
            } else {
                frames.push(frame);
            }
        }
    }
    // The target ID is the frame ID for out-of-process iframes. Missing owners are omitted.
    for child in child_frames {
        let parent_root = frames
            .iter()
            .find(|f| {
                f.session == child.parent_session_id
                    && f.parent.as_ref().is_none_or(|id| {
                        !frames.iter().any(|p| p.id == *id && p.session == f.session)
                    })
            })
            .map(|f| f.id.clone());
        if let Some(frame) = frames
            .iter_mut()
            .find(|f| f.id == child.target_id && f.parent.is_none())
        {
            frame.parent = parent_root;
        }
    }

    let mut routes = vec![main];
    let mut children: Vec<(u64, f32, f32, FrameSnapshotPayload)> = Vec::new();
    let mut untrusted_frames = HashSet::new();
    // Resolve parents before children, independent of target attachment order.
    while let Some(index) = frames.iter().position(|f| {
        f.parent
            .as_ref()
            .is_some_and(|id| routes.iter().any(|r| &r.protocol_id == id))
    }) {
        let frame = frames.remove(index);
        let parent = routes
            .iter()
            .find(|r| Some(&r.protocol_id) == frame.parent.as_ref())
            .expect("parent route");
        let frame_idx = previous
            .iter()
            .find(|r| {
                r.protocol_id == frame.id
                    && r.session_id == frame.session
                    && r.loader_id == frame.loader_id
            })
            .map(|r| r.frame_idx)
            .unwrap_or_else(|| {
                let id = *next_idx;
                *next_idx += 1;
                id
            });
        let route = FrameRoute {
            frame_idx,
            protocol_id: frame.id,
            loader_id: frame.loader_id,
            session_id: frame.session,
            parent_idx: Some(parent.frame_idx),
            parent_session: Some(parent.session_id.clone()),
        };
        let Ok(transform) = route.transform(cdp, &routes).await else {
            continue;
        };
        let (ox, oy) = (transform.x as f32, transform.y as f32);
        if route.evaluate(cdp, PRELOAD_SCRIPT, false).await.is_err() {
            continue;
        }
        let Ok(mut payload) = eval_frame_snapshot(cdp, &route, ox, oy, generation).await else {
            continue;
        };
        // Protocol owner geometry is authoritative, including duplicate URLs and CSS scaling.
        payload.iframe_rects.clear();
        let parent_url = children.iter().find(|(id, _, _, _)| *id == parent.frame_idx)
            .map_or(main_payload.url.as_str(), |(_, _, _, payload)| payload.url.as_str());
        let untrusted = untrusted_frames.contains(&parent.frame_idx)
            || farsite_runtime::is_cross_origin(parent_url, &payload.url);
        if untrusted { untrusted_frames.insert(frame_idx); }
        for node in &mut payload.nodes {
            node.untrusted_content |= untrusted;
            if let Some(rect) = &mut node.rect {
                rect.x = ox + (rect.x - ox) * transform.sx as f32;
                rect.y = oy + (rect.y - oy) * transform.sy as f32;
                rect.width *= transform.sx as f32;
                rect.height *= transform.sy as f32;
            }
        }
        children.push((frame_idx, ox, oy, payload));
        routes.push(route);
    }
    // Only real, routable frames may produce snapshot IDs.
    let snapshot_key = main_payload.snapshot_key.take();
    main_payload.iframe_rects.clear();
    let mut snapshot = stitch_page_snapshot(
        EngineKind::Chrome,
        main_payload,
        children,
        generation,
        active_dialog,
    );
    for frame in &mut snapshot.frames {
        frame.parent_frame_id = routes
            .iter()
            .find(|r| r.frame_idx == frame.frame_id)
            .and_then(|r| r.parent_idx);
    }
    Ok((snapshot, routes, snapshot_key))
}

async fn eval_frame_snapshot(
    cdp: &CdpConnection,
    route: &FrameRoute,
    ox: f32,
    oy: f32,
    generation: u64,
) -> Result<FrameSnapshotPayload, CdpError> {
    let expression = collect_snapshot_expr(
        route.frame_idx,
        ox,
        oy,
        generation,
        route.frame_idx * FRAME_ID_STRIDE,
    );
    let res = route.evaluate(cdp, &expression, true).await?;
    let raw = res["result"]["value"]
        .as_str()
        .ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "snapshot eval returned non-string".into(),
        })?;
    decode_frame_snapshot(raw).map_err(|message| CdpError::Protocol { code: -1, message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_node_id_stride_splits_frame_and_local_ids() {
        assert_eq!(split_frame_node_id(42), (0, 42));
        assert_eq!(split_frame_node_id(2 * FRAME_ID_STRIDE + 7), (2, 7));
    }
}
