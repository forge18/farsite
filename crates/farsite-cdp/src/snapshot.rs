//! Thin CDP `PageSnapshot` adapter delegating payload decoding and multi-frame coordinate
//! stitching to [`farsite_runtime::snapshot`].

use crate::transport::{CdpConnection, CdpError};
use farsite_proto::{EngineKind, PageSnapshot};
use farsite_runtime::{
    FrameSnapshotPayload, collect_snapshot_expr, decode_frame_snapshot, match_iframe_offset,
    stitch_page_snapshot,
};
use serde_json::json;

pub use farsite_runtime::{FRAME_ID_STRIDE, PRELOAD_SCRIPT, split_frame_node_id};

#[derive(Debug, Clone)]
pub struct ChildFrameSession {
    pub frame_idx: u64,
    pub session_id: String,
    pub url: String,
}

/// Ensure the preload script is installed in the current execution context.
pub async fn ensure_preload_installed(
    cdp: &CdpConnection,
    session_id: &str,
) -> Result<(), CdpError> {
    let _ = cdp
        .send(
            Some(session_id),
            "Runtime.evaluate",
            json!({
                "expression": PRELOAD_SCRIPT,
                "returnByValue": false
            }),
        )
        .await?;
    Ok(())
}

/// Collect a unified [`PageSnapshot`] from the top-level CDP session plus any attached OOPIF
/// child frame sessions.
pub async fn collect_page_snapshot(
    cdp: &CdpConnection,
    main_session_id: &str,
    child_frames: &[ChildFrameSession],
    generation: u64,
    active_dialog: Option<String>,
) -> Result<PageSnapshot, CdpError> {
    ensure_preload_installed(cdp, main_session_id).await?;
    let main_payload = eval_frame_snapshot(cdp, main_session_id, 0, 0.0, 0.0, generation, 0).await?;

    let mut children = Vec::new();
    for child in child_frames {
        let (ox, oy) = match_iframe_offset(&main_payload.iframe_rects, &child.url);
        if ensure_preload_installed(cdp, &child.session_id).await.is_err() {
            continue;
        }
        let id_base = child.frame_idx * FRAME_ID_STRIDE;
        if let Ok(c_payload) = eval_frame_snapshot(
            cdp,
            &child.session_id,
            child.frame_idx,
            ox,
            oy,
            generation,
            id_base,
        )
        .await
        {
            children.push((child.frame_idx, ox, oy, c_payload));
        }
    }

    Ok(stitch_page_snapshot(
        EngineKind::Chrome,
        main_payload,
        children,
        generation,
        active_dialog,
    ))
}

async fn eval_frame_snapshot(
    cdp: &CdpConnection,
    session_id: &str,
    frame_id: u64,
    offset_x: f32,
    offset_y: f32,
    generation: u64,
    id_base: u64,
) -> Result<FrameSnapshotPayload, CdpError> {
    let expr = collect_snapshot_expr(frame_id, offset_x, offset_y, generation, id_base);
    let res = cdp
        .send(
            Some(session_id),
            "Runtime.evaluate",
            json!({
                "expression": expr,
                "returnByValue": true
            }),
        )
        .await?;
    let raw = res["result"]["value"].as_str().ok_or_else(|| CdpError::Protocol {
        code: -1,
        message: format!("snapshot eval returned non-string: {res}"),
    })?;
    decode_frame_snapshot(raw).map_err(|message| CdpError::Protocol { code: -1, message })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_node_id_stride_and_preload_probe_helpers_are_wired() {
        assert_eq!(split_frame_node_id(42), (0, 42));
        assert_eq!(split_frame_node_id(2 * FRAME_ID_STRIDE + 7), (2, 7));
        assert!(PRELOAD_SCRIPT.contains("__farsiteCollectSnapshot"));
        assert!(PRELOAD_SCRIPT.contains("__farsiteProbePoint"));
    }
}
