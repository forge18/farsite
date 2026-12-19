//! Shared multi-frame `PageSnapshot` payload decoder and top-level coordinate stitcher
//! used across Chrome (CDP), Firefox (BiDi), and WebKit (WebDriver).

use farsite_proto::{EngineKind, FrameInfo, PageSnapshot, RawNode, SnapshotRef};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
pub struct FrameSnapshotPayload {
    pub url: String,
    pub title: String,
    pub viewport: (u32, u32),
    pub nodes: Vec<RawNode>,
    #[serde(default)]
    pub dirty_ids: Vec<u64>,
    #[serde(default)]
    pub removed_refs: Vec<SnapshotRef>,
    #[serde(default)]
    pub iframe_rects: Vec<IframeRect>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct IframeRect {
    #[serde(default)]
    pub src: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub x: f32,
    #[serde(default)]
    pub y: f32,
    #[serde(default)]
    pub width: f32,
    #[serde(default)]
    pub height: f32,
}

/// Build the JS expression that collects a single frame's [`FrameSnapshotPayload`] as JSON.
pub fn collect_snapshot_expr(
    frame_id: u64,
    offset_x: f32,
    offset_y: f32,
    generation: u64,
    id_base: u64,
) -> String {
    format!(
        "JSON.stringify(globalThis.__farsiteCollectSnapshot({frame_id}, {offset_x}, {offset_y}, {generation}, {id_base}))"
    )
}

/// Decode a JSON string returned by `__farsiteCollectSnapshot`.
pub fn decode_frame_snapshot(raw: &str) -> Result<FrameSnapshotPayload, String> {
    serde_json::from_str::<FrameSnapshotPayload>(raw)
        .map_err(|e| format!("decode snapshot JSON: {e}"))
}

/// Resolve the top-level viewport `(offset_x, offset_y)` for a child iframe URL.
pub fn match_iframe_offset(rects: &[IframeRect], child_url: &str) -> (f32, f32) {
    for r in rects {
        if !r.src.is_empty()
            && (child_url == r.src || child_url.ends_with(&r.src) || r.src.ends_with(child_url))
        {
            return (r.x, r.y);
        }
    }
    rects.first().map_or((0.0, 0.0), |r| (r.x, r.y))
}

/// True when `parent_url` and `child_url` belong to different web origins.
pub fn is_cross_origin(parent_url: &str, child_url: &str) -> bool {
    let Ok(p) = url::Url::parse(parent_url) else {
        return false;
    };
    let Ok(c) = url::Url::parse(child_url) else {
        return false;
    };
    p.origin() != c.origin()
}

/// Fuse a main-frame [`FrameSnapshotPayload`] with any collected child-frame payloads into a
/// unified [`PageSnapshot`], tagging cross-origin child nodes as untrusted content and surfacing
/// same-origin inline iframes from `main.iframe_rects`.
pub fn stitch_page_snapshot(
    engine: EngineKind,
    main: FrameSnapshotPayload,
    children: Vec<(u64, f32, f32, FrameSnapshotPayload)>,
    generation: u64,
    active_dialog: Option<String>,
) -> PageSnapshot {
    let mut frames = vec![FrameInfo {
        frame_id: 0,
        parent_frame_id: None,
        url: main.url.clone(),
        offset_x: 0.0,
        offset_y: 0.0,
    }];
    let mut all_nodes = main.nodes;
    let mut all_dirty = main.dirty_ids;
    let mut all_removed = main.removed_refs;

    for (frame_idx, ox, oy, mut child) in children {
        if is_cross_origin(&main.url, &child.url) {
            for n in &mut child.nodes {
                n.untrusted_content = true;
            }
        }
        frames.push(FrameInfo {
            frame_id: frame_idx,
            parent_frame_id: Some(0),
            url: child.url,
            offset_x: ox,
            offset_y: oy,
        });
        all_nodes.extend(child.nodes);
        all_dirty.extend(child.dirty_ids);
        all_removed.extend(child.removed_refs);
    }

    let mut next_inline_fid = frames.iter().map(|f| f.frame_id).max().unwrap_or(0) + 1;
    for rect in &main.iframe_rects {
        let already = !rect.src.is_empty()
            && frames.iter().skip(1).any(|f| {
                f.url == rect.src || f.url.ends_with(&rect.src) || rect.src.ends_with(&f.url)
            });
        if !already {
            frames.push(FrameInfo {
                frame_id: next_inline_fid,
                parent_frame_id: Some(0),
                url: rect.src.clone(),
                offset_x: rect.x,
                offset_y: rect.y,
            });
            next_inline_fid += 1;
        }
    }

    PageSnapshot {
        url: main.url,
        title: main.title,
        generation,
        engine,
        viewport: main.viewport,
        frames,
        nodes: all_nodes,
        dirty_ids: all_dirty,
        removed_refs: all_removed,
        active_dialog,
    }
}
