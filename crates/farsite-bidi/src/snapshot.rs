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
        .send(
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
    ensure_preload_in_context(bidi, root_context).await?;
    let main_payload = eval_context_snapshot(bidi, root_context, 0, 0.0, 0.0, generation, 0).await?;

    let mut children = Vec::new();
    let mut child_refs = Vec::new();

    if let Ok(tree) = bidi
        .send(
            "browsingContext.getTree",
            json!({ "root": root_context, "maxDepth": 3 }),
        )
        .await
    {
        let mut child_contexts = Vec::new();
        if let Some(ctxs) = tree["contexts"].as_array() {
            for c in ctxs {
                collect_child_contexts(c, root_context, &mut child_contexts);
            }
        }

        for (i, (child_ctx, child_url)) in child_contexts.into_iter().enumerate() {
            let fidx = (i + 1) as u64;
            let (ox, oy) = match_iframe_offset(&main_payload.iframe_rects, &child_url);
            if ensure_preload_in_context(bidi, &child_ctx).await.is_err() {
                continue;
            }
            let id_base = fidx * FRAME_ID_STRIDE;
            let Ok(c_payload) =
                eval_context_snapshot(bidi, &child_ctx, fidx, ox, oy, generation, id_base).await
            else {
                continue;
            };
            child_refs.push(BidiFrameRef {
                frame_idx: fidx,
                context_id: child_ctx,
                url: c_payload.url.clone(),
            });
            children.push((fidx, ox, oy, c_payload));
        }
    }

    let snap = stitch_page_snapshot(
        EngineKind::Firefox,
        main_payload,
        children,
        generation,
        active_dialog,
    );
    Ok((snap, child_refs))
}

fn collect_child_contexts(node: &Value, root_id: &str, out: &mut Vec<(String, String)>) {
    if let Some(id) = node["context"].as_str()
        && id != root_id
    {
        let url = node["url"].as_str().unwrap_or("").to_string();
        out.push((id.to_string(), url));
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            collect_child_contexts(child, root_id, out);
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
) -> Result<FrameSnapshotPayload, BidiError> {
    let expr = collect_snapshot_expr(frame_id, offset_x, offset_y, generation, id_base);
    let res = bidi
        .send(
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
    decode_frame_snapshot(raw).map_err(|message| BidiError::Protocol {
        error: "decode_error".into(),
        message,
    })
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
        collect_child_contexts(&tree, "root", &mut out);
        assert_eq!(
            out,
            vec![
                ("child-1".to_string(), "https://a.test/frame".to_string()),
                ("grand-1".to_string(), "https://b.test/inner".to_string()),
            ]
        );
    }
}
