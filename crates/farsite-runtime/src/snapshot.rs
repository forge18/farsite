//! Shared multi-frame `PageSnapshot` payload decoder and top-level coordinate stitcher
//! used across Chrome (CDP), Firefox (BiDi), and WebKit (WebDriver).

use crate::{FRAME_ID_STRIDE, split_frame_node_id};
use farsite_proto::{EngineKind, FrameInfo, PageSnapshot, RawNode, Rect, SnapshotRef};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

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
    #[serde(default)]
    pub frame_path: Option<Vec<usize>>,
    #[serde(default)]
    pub parent_frame_id: Option<u64>,
    #[serde(default)]
    pub owner_node_id: Option<u64>,
    #[serde(default)]
    pub snapshot_key: Option<String>,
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
    #[serde(default)]
    pub owner_node_id: Option<u64>,
    #[serde(default)]
    pub frame_id: Option<u64>,
    #[serde(default)]
    pub frame_path: Option<Vec<usize>>,
    #[serde(default)]
    pub content_box: Option<Rect>,
    #[serde(default = "unit_scale")]
    pub scale_x: f32,
    #[serde(default = "unit_scale")]
    pub scale_y: f32,
}

fn unit_scale() -> f32 {
    1.0
}

impl IframeRect {
    fn content_origin(&self) -> (f32, f32) {
        self.content_box.map_or((self.x, self.y), |r| (r.x, r.y))
    }

    fn matches_url(&self, url: &str) -> bool {
        !self.src.is_empty()
            && !url.is_empty()
            && (url == self.src || url.ends_with(&self.src) || self.src.ends_with(url))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nested_frame_transforms_compose_even_when_children_are_out_of_order() {
        let main = serde_json::from_value(json!({
            "url": "https://root.test", "title": "", "viewport": [800, 600], "nodes": [],
            "iframe_rects": [{"src": "https://child.test", "frame_path": [0],
                "content_box": {"x": 30, "y": 40, "width": 400, "height": 300}, "scale_x": 2, "scale_y": 3}]
        })).unwrap();
        let child = serde_json::from_value(json!({
            "url": "https://child.test", "title": "", "viewport": [200, 100], "nodes": [],
            "frame_path": [0], "iframe_rects": [{"frame_path": [0, 0],
                "content_box": {"x": 40, "y": 60, "width": 100, "height": 50}, "scale_x": 0.5, "scale_y": 2}]
        })).unwrap();
        let grandchild = serde_json::from_value(json!({
            "url": "https://root.test", "title": "", "viewport": [200, 25], "frame_path": [0, 0],
            "nodes": [{"id": 2000001, "frame_id": 2, "tag": "button", "role": "button",
                "rect": {"x": 7, "y": 9, "width": 10, "height": 5}, "opacity": 1,
                "offscreen": false, "untrusted_content": false}]
        }))
        .unwrap();
        let snapshot = stitch_page_snapshot(
            EngineKind::Chrome,
            main,
            vec![(2, 0., 0., grandchild), (1, 30., 40., child)],
            1,
            None,
        );
        assert_eq!(snapshot.frames.len(), 3);
        assert_eq!(snapshot.frames[1].parent_frame_id, Some(1));
        assert_eq!(
            (snapshot.frames[1].offset_x, snapshot.frames[1].offset_y),
            (50., 100.)
        );
        let rect = snapshot.nodes[0].rect.unwrap();
        assert_eq!(
            (rect.x, rect.y, rect.width, rect.height),
            (57., 154., 10., 30.)
        );
        assert!(snapshot.nodes[0].untrusted_content);
    }

    #[test]
    fn owner_id_beats_duplicate_urls_and_legacy_offsets() {
        let main = decode_frame_snapshot(r#"{"url":"https://root.test","title":"","viewport":[800,600],"nodes":[],
            "iframe_rects":[{"src":"https://child.test","owner_node_id":11,"x":10,"y":20},
            {"src":"https://child.test","owner_node_id":12,"x":100,"y":200,"scale_x":2,"scale_y":2}]}"#).unwrap();
        let child = decode_frame_snapshot(r#"{"url":"https://child.test","title":"","viewport":[200,100],"owner_node_id":12,
            "nodes":[{"id":1000001,"frame_id":1,"tag":"button","role":"button","opacity":1,"offscreen":false,
            "untrusted_content":false,"rect":{"x":15,"y":25,"width":10,"height":10}}]}"#).unwrap();
        let snapshot = stitch_page_snapshot(
            EngineKind::Chrome,
            main,
            vec![(1, 10., 20., child)],
            1,
            None,
        );
        assert_eq!(snapshot.frames.len(), 3);
        assert_eq!(
            (snapshot.frames[1].offset_x, snapshot.frames[1].offset_y),
            (100., 200.)
        );
        assert_eq!(
            snapshot.nodes[0].rect,
            Some(Rect {
                x: 110.,
                y: 210.,
                width: 20.,
                height: 20.
            })
        );
    }

    #[test]
    fn decoder_rejects_aliased_frame_node_ids() {
        for (id, frame_id, valid) in [
            (FRAME_ID_STRIDE - 1, 0, true),
            (FRAME_ID_STRIDE, 0, false),
            (FRAME_ID_STRIDE + 1, 0, false),
            (FRAME_ID_STRIDE + 1, 1, true),
            (1_u64 << 53, (1_u64 << 53) / FRAME_ID_STRIDE, false),
        ] {
            let raw = json!({
                "url": "about:blank", "title": "", "viewport": [800, 600],
                "nodes": [{"id": id, "frame_id": frame_id, "tag": "button", "role": "button",
                    "opacity": 1, "offscreen": false, "untrusted_content": false}]
            });
            assert_eq!(decode_frame_snapshot(&raw.to_string()).is_ok(), valid, "{id} in frame {frame_id}");
        }
    }

    #[test]
    fn explicit_frame_id_matches_redirected_child() {
        let main = decode_frame_snapshot(
            r#"{"url":"https://root.test","title":"","viewport":[800,600],"nodes":[],
            "iframe_rects":[{"src":"https://redirect.test","frame_id":1,"x":50,"y":60},
            {"src":"https://child.test","x":100,"y":200}]}"#,
        )
        .unwrap();
        let child = decode_frame_snapshot(
            r#"{"url":"https://child.test","title":"","viewport":[200,100],
            "parent_frame_id":0,"nodes":[]}"#,
        )
        .unwrap();
        let snapshot = stitch_page_snapshot(
            EngineKind::Chrome,
            main,
            vec![(1, 100., 200., child)],
            1,
            None,
        );
        assert_eq!(snapshot.frames.len(), 3);
        assert_eq!(
            (snapshot.frames[1].offset_x, snapshot.frames[1].offset_y),
            (50., 60.)
        );
    }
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
    let payload = serde_json::from_str::<FrameSnapshotPayload>(raw)
        .map_err(|e| format!("decode snapshot JSON: {e}"))?;
    // A browser-side number must fit both its frame namespace and JS's exact integer range.
    const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;
    for node in &payload.nodes {
        let (frame_id, local_id) = split_frame_node_id(node.id);
        if node.id > MAX_SAFE_INTEGER || local_id == 0 || frame_id != node.frame_id {
            return Err(format!("snapshot node ID {} outside frame {} namespace (stride {FRAME_ID_STRIDE})",
                node.id, node.frame_id));
        }
    }
    Ok(payload)
}

/// Resolve the top-level viewport `(offset_x, offset_y)` for a child iframe URL.
pub fn match_iframe_offset(rects: &[IframeRect], child_url: &str) -> (f32, f32) {
    rects
        .iter()
        .find(|r| r.matches_url(child_url))
        .map_or((0.0, 0.0), IframeRect::content_origin)
}

#[derive(Clone, Copy)]
struct Transform {
    x: f32,
    y: f32,
    scale_x: f32,
    scale_y: f32,
    untrusted: bool,
}

impl Transform {
    fn at(x: f32, y: f32) -> Self {
        Self {
            x,
            y,
            scale_x: 1.0,
            scale_y: 1.0,
            untrusted: false,
        }
    }

    fn compose(self, child: Self) -> Self {
        Self {
            x: self.x + child.x * self.scale_x,
            y: self.y + child.y * self.scale_y,
            scale_x: self.scale_x * child.scale_x,
            scale_y: self.scale_y * child.scale_y,
            untrusted: self.untrusted || child.untrusted,
        }
    }
}

fn resolve_transform(
    id: u64,
    placements: &HashMap<u64, (u64, Transform)>,
    resolved: &mut HashMap<u64, Transform>,
    visiting: &mut HashSet<u64>,
) -> Option<Transform> {
    if let Some(transform) = resolved.get(&id) {
        return Some(*transform);
    }
    if !visiting.insert(id) {
        return None;
    }
    let (parent, local) = *placements.get(&id)?;
    let result = resolve_transform(parent, placements, resolved, visiting)?.compose(local);
    visiting.remove(&id);
    resolved.insert(id, result);
    Some(result)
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
/// inline iframes from the collected owner rectangles.
pub fn stitch_page_snapshot(
    engine: EngineKind,
    main: FrameSnapshotPayload,
    children: Vec<(u64, f32, f32, FrameSnapshotPayload)>,
    generation: u64,
    active_dialog: Option<String>,
) -> PageSnapshot {
    // Owner rectangles and node rectangles already carry the offsets passed to the collector.
    // Undo those offsets before composing each frame's local transform through its parents.
    let payloads: HashMap<_, _> = std::iter::once((0, (0.0, 0.0, &main)))
        .chain(
            children
                .iter()
                .map(|(id, x, y, payload)| (*id, (*x, *y, payload))),
        )
        .collect();
    let owners: Vec<_> = std::iter::once((0, &main))
        .chain(children.iter().map(|(id, _, _, payload)| (*id, payload)))
        .flat_map(|(parent, payload)| payload.iframe_rects.iter().map(move |r| (parent, r)))
        .collect();

    let mut matched = HashMap::new();
    let mut used = HashSet::new();
    for (id, _, _, child) in &children {
        let exact = owners
            .iter()
            .enumerate()
            .filter(|(index, (parent, rect))| {
                *parent != *id
                    && child.parent_frame_id.is_none_or(|p| p == *parent)
                    && rect.frame_id.is_none_or(|fid| fid == *id)
                    && !used.contains(index)
            })
            .filter_map(|(index, (_, rect))| {
                let rank = if rect.frame_id == Some(*id) {
                    0
                } else if child.owner_node_id.is_some() && rect.owner_node_id == child.owner_node_id
                {
                    1
                } else if child.frame_path.is_some() && rect.frame_path == child.frame_path {
                    2
                } else {
                    return None;
                };
                Some((index, rank))
            })
            .min_by_key(|&(_, rank)| rank);
        if let Some((index, _)) = exact {
            matched.insert(*id, index);
            used.insert(index);
        }
    }
    for (id, _, _, child) in &children {
        if matched.contains_key(id) {
            continue;
        }
        if let Some((index, _)) = owners.iter().enumerate().find(|(index, (parent, rect))| {
            *parent != *id
                && child.parent_frame_id.is_none_or(|p| p == *parent)
                && !used.contains(index)
                && rect.frame_id.is_none()
                && (child.frame_path.is_none() || rect.frame_path.is_none())
                && (child.owner_node_id.is_none() || rect.owner_node_id.is_none())
                && rect.matches_url(&child.url)
        }) {
            matched.insert(*id, index);
            used.insert(index);
        }
    }

    let mut placements = HashMap::new();
    for (id, ox, oy, child) in &children {
        let (parent, mut local) = if let Some(&index) = matched.get(id) {
            let (parent, rect) = owners[index];
            let (px, py, _) = payloads[&parent];
            let (x, y) = rect.content_origin();
            (
                parent,
                Transform {
                    x: x - px,
                    y: y - py,
                    scale_x: rect.scale_x,
                    scale_y: rect.scale_y,
                    untrusted: false,
                },
            )
        } else {
            (0, Transform::at(*ox, *oy))
        };
        local.untrusted = is_cross_origin(&main.url, &child.url)
            || is_cross_origin(&payloads[&parent].2.url, &child.url);
        placements.insert(*id, (parent, local));
    }
    let mut resolved = HashMap::from([(0, Transform::at(0.0, 0.0))]);
    for (id, ox, oy, child) in &children {
        if resolve_transform(*id, &placements, &mut resolved, &mut HashSet::new()).is_none() {
            let mut fallback = Transform::at(*ox, *oy);
            fallback.untrusted = is_cross_origin(&main.url, &child.url);
            resolved.insert(*id, fallback);
            placements.insert(*id, (0, fallback));
        }
    }

    let mut inline_frames = Vec::new();
    let mut next_inline_fid = children.iter().map(|c| c.0).max().unwrap_or(0) + 1;
    for (index, &(parent, rect)) in owners.iter().enumerate() {
        if used.contains(&index) {
            continue;
        }
        let (px, py, _) = payloads[&parent];
        let (x, y) = rect.content_origin();
        let transform = resolved[&parent].compose(Transform::at(x - px, y - py));
        inline_frames.push(FrameInfo {
            frame_id: next_inline_fid,
            parent_frame_id: Some(parent),
            url: rect.src.clone(),
            offset_x: transform.x,
            offset_y: transform.y,
        });
        next_inline_fid += 1;
    }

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
        let transform = resolved[&frame_idx];
        for node in &mut child.nodes {
            if transform.untrusted {
                node.untrusted_content = true;
            }
            if let Some(rect) = &mut node.rect {
                rect.x = transform.x + (rect.x - ox) * transform.scale_x;
                rect.y = transform.y + (rect.y - oy) * transform.scale_y;
                rect.width *= transform.scale_x;
                rect.height *= transform.scale_y;
            }
        }
        frames.push(FrameInfo {
            frame_id: frame_idx,
            parent_frame_id: Some(placements[&frame_idx].0),
            url: child.url,
            offset_x: transform.x,
            offset_y: transform.y,
        });
        all_nodes.extend(child.nodes);
        all_dirty.extend(child.dirty_ids);
        all_removed.extend(child.removed_refs);
    }

    frames.extend(inline_frames);

    PageSnapshot {
        url: main.url,
        title: main.title,
        generation,
        tab_id: 0,
        doc_epoch: 0,
        engine,
        viewport: main.viewport,
        frames,
        nodes: all_nodes,
        dirty_ids: all_dirty,
        removed_refs: all_removed,
        active_dialog,
    }
}
