//! Spatial layout, hit-testing, and occlusion query facade over `farsite-dom`.

use farsite_dom::{DomNodeId, SimDocument};
use farsite_proto::{
    EngineKind, FrameInfo, PageSnapshot, RawNode, Rect, SnapshotRef,
};
use std::collections::HashSet;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LayoutBox {
    pub node_id: DomNodeId,
    pub rect: Rect,
    pub visible: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OcclusionStatus {
    Clear,
    Hidden,
    Occluded { by: DomNodeId, by_ref: SnapshotRef },
}

/// Return the viewport-relative client bounding rect for a DOM node.
pub fn bounding_rect(doc: &SimDocument, node_id: DomNodeId) -> Option<Rect> {
    let r = doc.base().get_client_bounding_rect(node_id)?;
    Some(Rect {
        x: r.x as f32,
        y: r.y as f32,
        width: r.width as f32,
        height: r.height as f32,
    })
}

/// Return the topmost DOM element at viewport coordinates `(x, y)`.
pub fn hit_test(doc: &SimDocument, x: f32, y: f32) -> Option<DomNodeId> {
    doc.base().element_from_point(x, y)
}

/// Return all DOM elements stacked at viewport coordinates `(x, y)`, topmost first.
pub fn elements_at(doc: &SimDocument, x: f32, y: f32) -> Vec<DomNodeId> {
    doc.base().elements_from_point(x, y)
}

/// True if `candidate` is `ancestor` itself or a descendant of `ancestor`.
pub fn is_ancestor_or_self(doc: &SimDocument, ancestor: DomNodeId, candidate: DomNodeId) -> bool {
    let mut cur = Some(candidate);
    while let Some(id) = cur {
        if id == ancestor {
            return true;
        }
        cur = doc.get_node(id).and_then(|n| n.parent);
    }
    false
}

/// Check whether `node_id` is visible and unoccluded at its center point.
pub fn check_occlusion(doc: &SimDocument, node_id: DomNodeId) -> OcclusionStatus {
    let Some(rect) = bounding_rect(doc, node_id) else {
        return OcclusionStatus::Hidden;
    };
    check_occlusion_with_rect(doc, node_id, rect)
}

/// Check occlusion using an already-resolved bounding rect (avoids a duplicate layout query).
pub fn check_occlusion_with_rect(
    doc: &SimDocument,
    node_id: DomNodeId,
    rect: Rect,
) -> OcclusionStatus {
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return OcclusionStatus::Hidden;
    }

    let cx = rect.x + rect.width * 0.5;
    let cy = rect.y + rect.height * 0.5;

    match hit_test(doc, cx, cy) {
        Some(top) if is_ancestor_or_self(doc, node_id, top) => OcclusionStatus::Clear,
        Some(top) => OcclusionStatus::Occluded {
            by: top,
            by_ref: doc.snapshot_ref(top),
        },
        None => OcclusionStatus::Hidden,
    }
}

pub fn layout_box(doc: &SimDocument, node_id: DomNodeId) -> Option<LayoutBox> {
    let rect = bounding_rect(doc, node_id)?;
    let visible = rect.width > 0.0 && rect.height > 0.0;
    Some(LayoutBox {
        node_id,
        rect,
        visible,
    })
}

pub fn all_visible_boxes(doc: &SimDocument) -> Vec<LayoutBox> {
    doc.all_element_ids()
        .into_iter()
        .filter_map(|id| layout_box(doc, id))
        .filter(|b| b.visible)
        .collect()
}

/// Serialize a native [`SimDocument`] + resolved layout/occlusion into the
/// engine-agnostic [`PageSnapshot`] IR shared across Native, Chrome CDP, and Firefox BiDi.
pub fn to_page_snapshot(doc: &SimDocument) -> PageSnapshot {
    let viewport = doc.viewport_size();
    let elem_ids = doc.all_element_ids();
    let mut nodes = Vec::with_capacity(elem_ids.len());
    let mut untrusted_ancestors: HashSet<u64> = HashSet::new();

    for id in elem_ids {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        let Some(el) = node.element_data() else {
            continue;
        };
        let tag_str: &str = el.name.local.as_ref();
        if matches!(
            tag_str,
            "script" | "style" | "noscript" | "head" | "meta" | "link" | "title" | "base"
        ) {
            continue;
        }
        let tag = tag_str.to_string();
        let parent_id = node.parent.map(|p| p.as_u64());
        let (role, name) = doc
            .semantic_role_and_name(id)
            .unwrap_or_else(|| ("generic".to_string(), None));
        let is_password_input = tag_str.eq_ignore_ascii_case("input")
            && doc
                .attr_value(id, "type")
                .is_some_and(|t| t.eq_ignore_ascii_case("password"));
        let value = doc
            .attr_value(id, "value")
            .filter(|v| !v.is_empty())
            .map(|v| {
                if is_password_input {
                    "[REDACTED]".to_string()
                } else {
                    v.to_string()
                }
            });
        let attrs: Vec<(String, String)> = node
            .attrs()
            .unwrap_or(&[])
            .iter()
            .map(|a| {
                let k: &str = a.name.local.as_ref();
                let v = if is_password_input
                    && k.eq_ignore_ascii_case("value")
                    && !a.value.is_empty()
                {
                    "[REDACTED]".to_string()
                } else {
                    a.value.clone()
                };
                (k.to_string(), v)
            })
            .collect();
        let text = if matches!(tag_str, "html" | "body") {
            String::new()
        } else {
            collapse_ws_bounded(&visible_text_without_scripts(doc, id), 2048)
        };
        let states = doc.node_states(id);
        let rect = bounding_rect(doc, id);
        let listeners = doc.listeners(id);
        let is_hidden = states.contains(&farsite_proto::NodeState::Hidden);
        let is_interactive = is_interactive_node(&role, &listeners, &attrs);
        let occluded_by = if !is_hidden
            && is_interactive
            && let Some(r) = rect
        {
            match check_occlusion_with_rect(doc, id, r) {
                OcclusionStatus::Occluded { by_ref, .. } => Some(by_ref),
                _ => None,
            }
        } else {
            None
        };
        let (opacity, font_zero) = if rect.is_some() && !matches!(tag_str, "html" | "body") {
            let op = doc
                .base()
                .resolved_style_value(id, "opacity")
                .trim()
                .parse::<f32>()
                .unwrap_or(1.0);
            let fz = doc
                .base()
                .resolved_style_value(id, "font-size")
                .trim()
                .strip_suffix("px")
                .and_then(|v| v.parse::<f32>().ok())
                .is_some_and(|px| px <= 0.5);
            (op, fz)
        } else {
            (1.0, false)
        };
        let offscreen = font_zero
            || rect.is_none_or(|r| {
                r.width <= 0.0
                    || r.height <= 0.0
                    || (r.x + r.width) < -500.0
                    || (r.y + r.height) < -500.0
            });

        let self_untrusted = is_untrusted_marker(&tag, &role, &attrs);
        let parent_untrusted = parent_id.is_some_and(|p| untrusted_ancestors.contains(&p));
        let untrusted_content = self_untrusted || parent_untrusted;
        if untrusted_content {
            untrusted_ancestors.insert(id.as_u64());
        }

        nodes.push(RawNode {
            id: id.as_u64(),
            parent_id,
            frame_id: 0,
            tag,
            role,
            name,
            value,
            attrs,
            text,
            states,
            rect,
            occluded_by,
            listeners,
            opacity,
            offscreen,
            untrusted_content,
        });
    }

    let dirty_ids = doc
        .dirty_nodes()
        .into_iter()
        .map(|(id, _)| id.as_u64())
        .collect();
    let removed_refs = doc.removed_nodes().to_vec();

    PageSnapshot {
        url: doc.url().to_string(),
        title: doc.title(),
        generation: doc.generation(),
        engine: EngineKind::Native,
        viewport,
        frames: vec![FrameInfo {
            frame_id: 0,
            parent_frame_id: None,
            url: doc.url().to_string(),
            offset_x: 0.0,
            offset_y: 0.0,
        }],
        nodes,
        dirty_ids,
        removed_refs,
        active_dialog: None,
    }
}

fn is_interactive_node(role: &str, listeners: &[String], attrs: &[(String, String)]) -> bool {
    matches!(
        role,
        "button"
            | "link"
            | "textbox"
            | "searchbox"
            | "checkbox"
            | "radio"
            | "combobox"
            | "tab"
            | "option"
            | "menuitem"
    ) || listeners
        .iter()
        .any(|l| matches!(l.as_str(), "click" | "mousedown" | "pointerdown"))
        || attrs
            .iter()
            .any(|(k, v)| k.eq_ignore_ascii_case("contenteditable") && v == "true")
}

fn visible_text_without_scripts(doc: &SimDocument, root: DomNodeId) -> String {
    let base = doc.base();
    let mut out = String::new();
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        if out.len() >= 4096 {
            break;
        }
        let Some(node) = base.get_node(id) else {
            continue;
        };
        if let Some(text) = node.text_data() {
            if !text.content.is_empty() {
                if !out.is_empty() {
                    out.push(' ');
                }
                out.push_str(&text.content);
            }
            continue;
        }
        if let Some(el) = node.element_data() {
            let tag: &str = el.name.local.as_ref();
            if matches!(tag, "script" | "style" | "noscript" | "template") {
                continue;
            }
        }
        for &child in node.children.iter().rev() {
            stack.push(child);
        }
    }
    out
}

fn collapse_ws_bounded(raw: &str, max_bytes: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_bytes));
    for word in raw.split_whitespace() {
        if !out.is_empty() {
            if out.len() + 1 >= max_bytes {
                break;
            }
            out.push(' ');
        }
        if out.len() + word.len() > max_bytes {
            let rem = max_bytes.saturating_sub(out.len());
            if let Some((idx, _)) = word.char_indices().take_while(|(i, _)| *i < rem).last() {
                out.push_str(&word[..idx]);
            }
            break;
        }
        out.push_str(word);
    }
    out
}

fn is_untrusted_marker(tag: &str, role: &str, attrs: &[(String, String)]) -> bool {
    if tag == "article" || role == "article" {
        return true;
    }
    for (k, v) in attrs {
        if k.eq_ignore_ascii_case("data-untrusted") {
            return true;
        }
        if (k.eq_ignore_ascii_case("class") || k.eq_ignore_ascii_case("id"))
            && v.to_ascii_lowercase().split(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_').any(|tok| {
                matches!(
                    tok,
                    "comment" | "comments" | "review" | "reviews" | "user-content" | "untrusted" | "ugc"
                )
            })
        {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn computes_layout_rects_and_detects_fixed_header_occlusion() {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            #sticky { position: fixed; top: 0; left: 0; right: 0; height: 64px; z-index: 50; }
            #covered { position: absolute; top: 10px; left: 10px; width: 120px; height: 32px; z-index: 1; }
            #clear { position: absolute; top: 120px; left: 10px; width: 120px; height: 32px; }
        </style></head><body>
            <header id="sticky">Header</header>
            <button id="covered">Covered</button>
            <button id="clear">Clear</button>
        </body></html>"#;

        let doc = SimDocument::from_html(html, "https://example.test/", 1024, 768);
        let sticky = doc.get_element_by_id("sticky").unwrap();
        let covered = doc.get_element_by_id("covered").unwrap();
        let clear = doc.get_element_by_id("clear").unwrap();

        let clear_rect = bounding_rect(&doc, clear).unwrap();
        assert!(clear_rect.y >= 119.0 && clear_rect.width >= 100.0);
        assert_eq!(check_occlusion(&doc, clear), OcclusionStatus::Clear);

        match check_occlusion(&doc, covered) {
            OcclusionStatus::Occluded { by, .. } => {
                assert!(is_ancestor_or_self(&doc, sticky, by));
            }
            other => panic!("expected covered button to be occluded by sticky header, got {other:?}"),
        }
    }

    #[test]
    fn detects_cookie_modal_blocking_main_button() {
        let html = r#"<!doctype html><html><head><style>
            body { margin: 0; }
            #cta { position: absolute; top: 200px; left: 200px; width: 160px; height: 40px; }
            #overlay { position: fixed; top: 0; left: 0; width: 1024px; height: 768px; z-index: 100; }
        </style></head><body>
            <button id="cta">Download</button>
            <div id="overlay" role="dialog"><button id="accept">Accept</button></div>
        </body></html>"#;

        let doc = SimDocument::from_html(html, "https://example.test/", 1024, 768);
        let cta = doc.get_element_by_id("cta").unwrap();
        let overlay = doc.get_element_by_id("overlay").unwrap();
        let accept = doc.get_element_by_id("accept").unwrap();

        assert_eq!(check_occlusion(&doc, accept), OcclusionStatus::Clear);
        match check_occlusion(&doc, cta) {
            OcclusionStatus::Occluded { by, .. } => {
                assert!(is_ancestor_or_self(&doc, overlay, by));
            }
            other => panic!("expected CTA to be occluded by cookie overlay, got {other:?}"),
        }
    }
}
