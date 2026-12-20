//! Thin W3C WebDriver BiDi `PageSnapshot` adapter delegating payload decoding and multi-frame
//! coordinate stitching to [`farsite_runtime::snapshot`].

use crate::transport::{BidiConnection, BidiError};
use farsite_proto::{EngineKind, PageSnapshot};
use farsite_runtime::{
    FRAME_ID_STRIDE, FrameSnapshotPayload, PRELOAD_SCRIPT, collect_snapshot_expr,
    decode_frame_snapshot, match_iframe_offset, stitch_page_snapshot,
};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
pub struct BidiFrameRef {
    pub frame_idx: u64,
    pub context_id: String,
    pub url: String,
    pub parent_idx: u64,
    pub owner_node_id: Option<u64>,
}

/// Register the shared preload observer script across all Firefox realms in `context_id`.
pub async fn install_preload_script(
    bidi: &BidiConnection,
    context_id: &str,
) -> Result<(), BidiError> {
    let func_decl = format!("() => {{ {PRELOAD_SCRIPT} }}");
    let _ = bidi
        .send(
            "script.addPreloadScript",
            json!({
                "functionDeclaration": func_decl,
                "contexts": [context_id]
            }),
        )
        .await?;
    Ok(())
}

/// Ensure the preload observer is loaded in the current realm (handles already-loaded frames).
pub async fn ensure_preload_in_context(
    bidi: &BidiConnection,
    context_id: &str,
) -> Result<(), BidiError> {
    let _ = bidi
        .send_context_retry(
            "script.evaluate",
            json!({
                "expression": PRELOAD_SCRIPT,
                "target": { "context": context_id },
                "awaitPromise": false,
                "resultOwnership": "none"
            }),
        )
        .await?;
    Ok(())
}

/// Collect a unified [`PageSnapshot`] (`EngineKind::Firefox`) across the root browsing context
/// and any child iframe browsing contexts returned by `browsingContext.getTree`.
pub async fn collect_bidi_snapshot(
    bidi: &BidiConnection,
    root_context: &str,
    generation: u64,
    active_dialog: Option<String>,
) -> Result<(PageSnapshot, Vec<BidiFrameRef>), BidiError> {
    let (snapshot, routes, _) = collect_bidi_snapshot_with_routes(
        bidi,
        root_context,
        generation,
        active_dialog,
        &[],
        &mut 1,
    )
    .await?;
    Ok((snapshot, routes))
}

pub(crate) async fn collect_bidi_snapshot_with_routes(
    bidi: &BidiConnection,
    root_context: &str,
    generation: u64,
    active_dialog: Option<String>,
    previous: &[BidiFrameRef],
    next_idx: &mut u64,
) -> Result<(PageSnapshot, Vec<BidiFrameRef>, String), BidiError> {
    ensure_preload_in_context(bidi, root_context).await?;
    let (main_payload, main_realm) =
        eval_context_snapshot(bidi, root_context, 0, 0.0, 0.0, generation, 0).await?;
    let mut children: Vec<(u64, f32, f32, FrameSnapshotPayload)> = Vec::new();
    let mut child_refs: Vec<BidiFrameRef> = Vec::new();
    let tree = bidi
        .send("browsingContext.getTree", json!({"root":root_context}))
        .await?;
    let mut child_contexts = Vec::new();
    if let Some(contexts) = tree["contexts"].as_array() {
        for context in contexts {
            collect_child_contexts(context, root_context, root_context, &mut child_contexts);
        }
    }
    for (child_ctx, child_url, parent_ctx) in child_contexts {
        let parent_idx = if parent_ctx == root_context {
            0
        } else {
            let Some(parent) = child_refs.iter().find(|c| c.context_id == parent_ctx) else {
                continue;
            };
            parent.frame_idx
        };
        let fidx = previous
            .iter()
            .find(|c| c.context_id == child_ctx)
            .map(|c| c.frame_idx)
            .unwrap_or_else(|| {
                let id = *next_idx;
                *next_idx += 1;
                id
            });
        if ensure_preload_in_context(bidi, &child_ctx).await.is_err() {
            continue;
        }
        let parent_payload = if parent_idx == 0 {
            &main_payload
        } else {
            let Some((_, _, _, parent)) = children.iter().find(|(id, _, _, _)| *id == parent_idx)
            else {
                continue;
            };
            parent
        };
        let (ox, oy) = match_iframe_offset(&parent_payload.iframe_rects, &child_url);
        let Ok((mut payload, _)) = eval_context_snapshot(
            bidi,
            &child_ctx,
            fidx,
            ox,
            oy,
            generation,
            fidx * FRAME_ID_STRIDE,
        )
        .await
        else {
            continue;
        };
        payload.parent_frame_id = Some(parent_idx);
        let owner_node_id = parent_payload
            .iframe_rects
            .iter()
            .find(|rect| rect.frame_path.is_some() && rect.frame_path == payload.frame_path)
            .and_then(|rect| rect.owner_node_id);
        payload.owner_node_id = owner_node_id;
        child_refs.push(BidiFrameRef {
            frame_idx: fidx,
            context_id: child_ctx,
            url: payload.url.clone(),
            parent_idx,
            owner_node_id,
        });
        children.push((fidx, ox, oy, payload));
    }
    let mut snap = stitch_page_snapshot(
        EngineKind::Firefox,
        main_payload,
        children,
        generation,
        active_dialog,
    );
    snap.frames.retain(|frame| {
        frame.frame_id == 0
            || child_refs
                .iter()
                .any(|child| child.frame_idx == frame.frame_id)
    });
    Ok((snap, child_refs, main_realm))
}

fn collect_child_contexts(
    node: &Value,
    root_id: &str,
    parent_id: &str,
    out: &mut Vec<(String, String, String)>,
) {
    let Some(id) = node["context"].as_str() else {
        return;
    };
    if id != root_id {
        out.push((
            id.to_string(),
            node["url"].as_str().unwrap_or("").to_string(),
            parent_id.to_string(),
        ));
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            collect_child_contexts(child, root_id, id, out);
        }
    }
}

async fn eval_context_snapshot(
    bidi: &BidiConnection,
    context_id: &str,
    frame_id: u64,
    offset_x: f32,
    offset_y: f32,
    generation: u64,
    id_base: u64,
) -> Result<(FrameSnapshotPayload, String), BidiError> {
    let expr = collect_snapshot_expr(frame_id, offset_x, offset_y, generation, id_base);
    let res = bidi
        .send_context_retry(
            "script.evaluate",
            json!({
                "expression": expr,
                "target": { "context": context_id },
                "awaitPromise": false,
                "resultOwnership": "none"
            }),
        )
        .await?;
    let raw = res["result"]["value"].as_str().ok_or_else(|| BidiError::Protocol {
        error: "invalid_result".into(),
        message: format!("snapshot eval returned non-string: {res}"),
    })?;
    let payload = decode_frame_snapshot(raw).map_err(|message| BidiError::Protocol {
        error: "decode_error".into(),
        message,
    })?;
    Ok((
        payload,
        res["realm"].as_str().unwrap_or_default().to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_child_contexts_flattens_nested_tree_and_skips_root() {
        let tree = json!({
            "context": "root",
            "url": "https://parent.test/",
            "children": [
                { "context": "child-1", "url": "https://a.test/frame", "children": [
                    { "context": "grand-1", "url": "https://b.test/inner", "children": [] }
                ] }
            ]
        });
        let mut out = Vec::new();
        collect_child_contexts(&tree, "root", "root", &mut out);
        assert_eq!(
            out,
            vec![
                (
                    "child-1".to_string(),
                    "https://a.test/frame".to_string(),
                    "root".to_string()
                ),
                (
                    "grand-1".to_string(),
                    "https://b.test/inner".to_string(),
                    "child-1".to_string()
                ),
            ]
        );
    }
}
