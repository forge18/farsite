#![allow(dead_code)]
use farsite_proto::{EngineKind, PageSnapshot, RawNode, Rect};

pub fn node(id: u64, parent_id: Option<u64>, tag: &str, role: &str, text: &str) -> RawNode {
    RawNode {
        id,
        parent_id,
        frame_id: 0,
        tag: tag.into(),
        role: role.into(),
        name: (!text.is_empty()).then(|| text.into()),
        value: None,
        attrs: Vec::new(),
        text: text.into(),
        states: Vec::new(),
        rect: Some(Rect {
            x: 10.0,
            y: 10.0,
            width: 80.0,
            height: 30.0,
        }),
        occluded_by: None,
        listeners: Vec::new(),
        opacity: 1.0,
        offscreen: false,
        untrusted_content: false,
    }
}
pub fn snapshot(nodes: Vec<RawNode>) -> PageSnapshot {
    PageSnapshot {
        url: "https://example.test/".into(),
        title: "Example".into(),
        generation: 1,
        engine: EngineKind::Chrome,
        viewport: (1280, 720),
        frames: Vec::new(),
        nodes,
        dirty_ids: Vec::new(),
        removed_refs: Vec::new(),
        active_dialog: None,
    }
}
