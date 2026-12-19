//! Agent-native DOM wrapper over `blitz-dom` with monotonic generation IDs,
//! per-node dirty flags, event-listener tracking, and HTML/ARIA semantic queries.

use blitz_dom::{
    Attribute, BaseDocument, DocumentConfig, DocumentMutator, FontContext, LocalName, Node, NodeId,
    QualName, UserAgentStylesheet, local_name, ns,
};
use blitz_html::HtmlDocument;
use blitz_traits::shell::{ColorScheme, Viewport};
use farsite_proto::{NodeState, SnapshotRef};
use std::collections::{BTreeSet, HashMap};
use std::sync::OnceLock;
use thiserror::Error;

fn shared_font_context() -> FontContext {
    static SHARED_FONTS: OnceLock<FontContext> = OnceLock::new();
    SHARED_FONTS
        .get_or_init(|| {
            let mut ctx = FontContext::new();
            ctx.source_cache.make_shared();
            ctx
        })
        .clone()
}

pub use accesskit::TreeUpdate as AccessibilityTreeUpdate;
pub use blitz_dom::NodeId as DomNodeId;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum DomError {
    #[error("stale snapshot ref {provided} (current generation is g{current})")]
    StaleRef { provided: SnapshotRef, current: u64 },
    #[error("detached or missing node for ref {0}")]
    DetachedNode(SnapshotRef),
    #[error("invalid CSS selector '{0}'")]
    InvalidSelector(String),
}

/// Per-node mutation flags used by the `O(changed)` causal diff engine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirtyFlags {
    pub inserted: bool,
    pub attr_changed: bool,
    pub text_changed: bool,
    pub state_changed: bool,
}

impl DirtyFlags {
    pub const fn is_dirty(&self) -> bool {
        self.inserted || self.attr_changed || self.text_changed || self.state_changed
    }
}

#[derive(Debug, Clone, Default)]
pub struct SimNodeMeta {
    pub dirty: DirtyFlags,
    pub last_changed_gen: u64,
    pub listeners: BTreeSet<String>,
}

/// Agent-native document wrapping `blitz-dom::BaseDocument` + `Stylo`/`Taffy`/`Parley`.
pub struct SimDocument {
    inner: BaseDocument,
    url: String,
    generation: u64,
    viewport_size: (u32, u32),
    dpr: f32,
    meta: HashMap<NodeId, SimNodeMeta>,
    removed_since_clear: Vec<SnapshotRef>,
}

impl SimDocument {
    pub fn from_html(
        html: &str,
        url: impl Into<String>,
        viewport_width: u32,
        viewport_height: u32,
    ) -> Self {
        Self::from_html_with_dpr(html, url, viewport_width, viewport_height, 1.0, None)
    }

    pub fn from_html_with_dpr(
        html: &str,
        url: impl Into<String>,
        viewport_width: u32,
        viewport_height: u32,
        dpr: f32,
        ua_css: Option<&str>,
    ) -> Self {
        let url = url.into();
        let config = DocumentConfig {
            viewport: Some(Viewport::new(
                viewport_width,
                viewport_height,
                dpr,
                ColorScheme::Light,
            )),
            base_url: Some(url.clone()),
            html_parser_provider: Some(std::sync::Arc::new(blitz_html::HtmlProvider)),
            font_ctx: Some(shared_font_context()),
            ..DocumentConfig::default()
        };

        let mut inner = HtmlDocument::from_html(html, config).into_inner();
        if let Some(css) = ua_css {
            inner.add_user_agent_stylesheet(UserAgentStylesheet::parse(css));
        }
        inner.resolve_at_time_origin();

        let mut doc = Self {
            inner,
            url,
            generation: 1,
            viewport_size: (viewport_width, viewport_height),
            dpr,
            meta: HashMap::new(),
            removed_since_clear: Vec::new(),
        };
        doc.scan_inline_event_attributes();
        doc
    }

    pub const fn viewport_size(&self) -> (u32, u32) {
        self.viewport_size
    }

    pub const fn dpr(&self) -> f32 {
        self.dpr
    }

    pub fn set_viewport(&mut self, width: u32, height: u32, dpr: f32) {
        self.viewport_size = (width, height);
        self.dpr = dpr;
        self.inner
            .set_viewport(Viewport::new(width, height, dpr, ColorScheme::Light));
        self.resolve();
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn set_url(&mut self, url: impl Into<String>) {
        self.url = url.into();
        self.inner.set_base_url(&self.url);
    }

    pub const fn generation(&self) -> u64 {
        self.generation
    }

    pub fn base(&self) -> &BaseDocument {
        &self.inner
    }

    pub fn base_mut(&mut self) -> &mut BaseDocument {
        &mut self.inner
    }

    pub fn resolve(&mut self) {
        self.inner.resolve_at_frame_time();
    }

    pub fn snapshot_ref(&self, node_id: NodeId) -> SnapshotRef {
        SnapshotRef::new(self.generation, node_id.as_u64())
    }

    /// True if `node_id` exists and is connected to the document root.
    pub fn is_connected(&self, node_id: NodeId) -> bool {
        let root_id = self.inner.root_node().id;
        let mut cur = Some(node_id);
        while let Some(id) = cur {
            if id == root_id {
                return true;
            }
            cur = self.inner.get_node(id).and_then(|n| n.parent);
        }
        false
    }

    /// Fail-closed ref resolver: verifies exact generation match AND node connection to document root.
    pub fn resolve_ref(&self, sref: SnapshotRef) -> Result<NodeId, DomError> {
        if !sref.is_fresh(self.generation) {
            return Err(DomError::StaleRef {
                provided: sref,
                current: self.generation,
            });
        }
        let id = NodeId::from_u64(sref.node_id);
        if !self.is_connected(id) {
            return Err(DomError::DetachedNode(sref));
        }
        Ok(id)
    }

    pub fn get_node(&self, node_id: NodeId) -> Option<&Node> {
        self.inner.get_node(node_id)
    }

    pub fn attr_value(&self, node_id: NodeId, name: &str) -> Option<&str> {
        let attrs = self.inner.get_node(node_id)?.attrs()?;
        attrs
            .iter()
            .find(|a| {
                let local: &str = a.name.local.as_ref();
                local == name
            })
            .map(|a| a.value.as_str())
    }

    pub fn parent_id(&self, node_id: NodeId) -> Option<NodeId> {
        self.inner.get_node(node_id)?.parent
    }

    pub fn child_ids(&self, node_id: NodeId) -> Vec<NodeId> {
        self.inner
            .get_node(node_id)
            .map(|n| n.children.to_vec())
            .unwrap_or_default()
    }

    pub fn tag_name(&self, node_id: NodeId) -> Option<String> {
        let el = self.inner.get_node(node_id)?.element_data()?;
        let tag: &str = el.name.local.as_ref();
        Some(tag.to_string())
    }

    pub fn text_content(&self, node_id: NodeId) -> String {
        self.inner
            .get_node(node_id)
            .map(|n| n.text_content())
            .unwrap_or_default()
    }

    /// Return inline executable `<script>` sources in document order (skips JSON-LD / non-JS types).
    pub fn inline_scripts(&self) -> Vec<String> {
        let Ok(ids) = self.inner.query_selector_all("script") else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for id in ids {
            if self.attr_value(id, "src").is_some() {
                continue;
            }
            if let Some(ty) = self.attr_value(id, "type") {
                let low = ty.trim().to_ascii_lowercase();
                if !low.is_empty()
                    && low != "text/javascript"
                    && low != "application/javascript"
                    && low != "module"
                {
                    continue;
                }
            }
            let src = self.text_content(id);
            if !src.trim().is_empty() {
                out.push(src);
            }
        }
        out
    }

    pub fn get_element_by_id(&self, id: &str) -> Option<NodeId> {
        self.inner.get_element_by_id(id)
    }

    pub fn query_selector(&self, selector: &str) -> Result<Option<NodeId>, DomError> {
        self.inner
            .query_selector(selector)
            .map_err(|_| DomError::InvalidSelector(selector.to_string()))
    }

    pub fn query_selector_all(&self, selector: &str) -> Result<Vec<NodeId>, DomError> {
        self.inner
            .query_selector_all(selector)
            .map(|v| v.into_iter().collect())
            .map_err(|_| DomError::InvalidSelector(selector.to_string()))
    }

    pub fn title(&self) -> String {
        self.inner
            .query_selector("title")
            .ok()
            .flatten()
            .and_then(|id| self.inner.get_node(id))
            .map(|n| n.text_content().trim().to_string())
            .unwrap_or_default()
    }

    pub fn all_element_ids(&self) -> Vec<NodeId> {
        let mut ids = Vec::new();
        self.inner.visit(|id, node| {
            if node.element_data().is_some() {
                ids.push(id);
            }
        });
        ids
    }

    pub fn accessibility_tree(&self) -> AccessibilityTreeUpdate {
        self.inner.build_accessibility_tree()
    }

    pub fn register_listener(&mut self, node_id: NodeId, event_type: &str) {
        let entry = self.meta.entry(node_id).or_default();
        entry.listeners.insert(event_type.to_ascii_lowercase());
    }

    pub fn unregister_listener(&mut self, node_id: NodeId, event_type: &str) {
        if let Some(entry) = self.meta.get_mut(&node_id) {
            entry.listeners.remove(&event_type.to_ascii_lowercase());
        }
    }

    pub fn listeners(&self, node_id: NodeId) -> Vec<String> {
        self.meta
            .get(&node_id)
            .map(|m| m.listeners.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn dirty_nodes(&self) -> Vec<(NodeId, DirtyFlags)> {
        self.meta
            .iter()
            .filter(|(_, m)| m.dirty.is_dirty())
            .map(|(&id, m)| (id, m.dirty))
            .collect()
    }

    pub fn removed_nodes(&self) -> &[SnapshotRef] {
        &self.removed_since_clear
    }

    pub fn clear_dirty(&mut self) {
        for m in self.meta.values_mut() {
            m.dirty = DirtyFlags::default();
        }
        self.removed_since_clear.clear();
    }

    /// Begin a tracked mutation batch. Increments `generation` automatically if any mutation occurs.
    pub fn mutate(&mut self) -> SimMutator<'_> {
        let next_gen = self.generation + 1;
        SimMutator {
            inner: self.inner.mutate(),
            generation: &mut self.generation,
            pending_gen: next_gen,
            mutated: false,
            meta: &mut self.meta,
            removed_since_clear: &mut self.removed_since_clear,
        }
    }

    /// Infer semantic role and accessible name combining ARIA, HTML semantics, `<label for>`, and text.
    pub fn semantic_role_and_name(&self, node_id: NodeId) -> Option<(String, Option<String>)> {
        let node = self.inner.get_node(node_id)?;
        let el = node.element_data()?;
        let tag = el.name.local.as_ref();

        let role = if let Some(explicit) = el.attr(local_name!("role")) {
            explicit.to_string()
        } else {
            match tag {
                "a" if el.attr(local_name!("href")).is_some() => "link".into(),
                "button" => "button".into(),
                "input" => match el.attr(local_name!("type")).unwrap_or("text") {
                    "checkbox" => "checkbox".into(),
                    "radio" => "radio".into(),
                    "submit" | "button" | "reset" => "button".into(),
                    "search" => "searchbox".into(),
                    "hidden" => return None,
                    _ => "textbox".into(),
                },
                "textarea" => "textbox".into(),
                "select" => "combobox".into(),
                "form" => "form".into(),
                "nav" => "navigation".into(),
                "main" => "main".into(),
                "aside" => "complementary".into(),
                "header" => "banner".into(),
                "footer" => "contentinfo".into(),
                "table" => "table".into(),
                "dialog" => "dialog".into(),
                "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => "heading".into(),
                _ => {
                    if !self.listeners(node_id).is_empty() {
                        "button".into()
                    } else {
                        "generic".into()
                    }
                }
            }
        };

        let name = self.accessible_name(node_id);
        Some((role, name))
    }

    pub fn node_states(&self, node_id: NodeId) -> Vec<NodeState> {
        let Some(node) = self.inner.get_node(node_id) else {
            return Vec::new();
        };
        let Some(el) = node.element_data() else {
            return Vec::new();
        };
        let mut states = Vec::new();
        if el.attr(local_name!("disabled")).is_some()
            || el.attr(local_name!("aria-disabled")) == Some("true")
        {
            states.push(NodeState::Disabled);
        }
        if el.attr(local_name!("checked")).is_some()
            || el.attr(local_name!("aria-checked")) == Some("true")
        {
            states.push(NodeState::Checked);
        }
        if el.attr(local_name!("aria-expanded")) == Some("true") {
            states.push(NodeState::Expanded);
        }
        if el.attr(local_name!("aria-selected")) == Some("true") {
            states.push(NodeState::Selected);
        }
        if el.attr(local_name!("aria-invalid")) == Some("true") {
            states.push(NodeState::Invalid);
        }
        if el.attr(local_name!("required")).is_some()
            || el.attr(local_name!("aria-required")) == Some("true")
        {
            states.push(NodeState::Required);
        }
        if el.attr(local_name!("readonly")).is_some() {
            states.push(NodeState::Readonly);
        }
        if self.inner.get_focussed_node_id() == Some(node_id) {
            states.push(NodeState::Focused);
        }
        if el.attr(local_name!("hidden")).is_some()
            || el.attr(local_name!("aria-hidden")) == Some("true")
        {
            states.push(NodeState::Hidden);
        }
        states
    }

    fn accessible_name(&self, node_id: NodeId) -> Option<String> {
        let node = self.inner.get_node(node_id)?;
        let el = node.element_data()?;

        if let Some(label) = el.attr(local_name!("aria-label")) {
            let trimmed = label.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(ids) = el.attr(local_name!("aria-labelledby")) {
            let parts: Vec<String> = ids
                .split_ascii_whitespace()
                .filter_map(|id| self.inner.get_element_by_id(id))
                .filter_map(|nid| self.inner.get_node(nid))
                .map(|n| n.text_content().trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !parts.is_empty() {
                return Some(parts.join(" "));
            }
        }
        if let Some(dom_id) = el.attr(local_name!("id"))
            && let Ok(labels) = self.inner.query_selector_all("label[for]")
        {
            for lbl_id in labels {
                if let Some(lbl_node) = self.inner.get_node(lbl_id)
                    && lbl_node.attr(local_name!("for")) == Some(dom_id)
                {
                    let text = lbl_node.text_content().trim().to_string();
                    if !text.is_empty() {
                        return Some(text);
                    }
                }
            }
        }
        if let Some(title) = el.attr(local_name!("title")) {
            let trimmed = title.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        if let Some(placeholder) = el.attr(local_name!("placeholder")) {
            let trimmed = placeholder.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
        let text = node.text_content();
        let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
        if !collapsed.is_empty() {
            Some(collapsed)
        } else {
            None
        }
    }

    fn scan_inline_event_attributes(&mut self) {
        let mut found: Vec<(NodeId, String)> = Vec::new();
        self.inner.visit(|id, node| {
            if let Some(attrs) = node.attrs() {
                for attr in attrs {
                    let name: &str = attr.name.local.as_ref();
                    if let Some(ev) = name.strip_prefix("on")
                        && !ev.is_empty()
                    {
                        found.push((id, ev.to_ascii_lowercase()));
                    }
                }
            }
        });
        for (id, ev) in found {
            self.register_listener(id, &ev);
        }
    }
}

/// Tracked DOM mutator wrapping `blitz-dom::DocumentMutator`.
pub struct SimMutator<'a> {
    inner: DocumentMutator<'a>,
    generation: &'a mut u64,
    pending_gen: u64,
    mutated: bool,
    meta: &'a mut HashMap<NodeId, SimNodeMeta>,
    removed_since_clear: &'a mut Vec<SnapshotRef>,
}

impl<'a> SimMutator<'a> {
    fn mark(&mut self, node_id: NodeId, apply: impl FnOnce(&mut DirtyFlags)) {
        self.mutated = true;
        let entry = self.meta.entry(node_id).or_default();
        apply(&mut entry.dirty);
        entry.last_changed_gen = self.pending_gen;
    }

    pub fn create_element(&mut self, tag: &str, attrs: Vec<(String, String)>) -> NodeId {
        let qual = QualName::new(None, ns!(html), LocalName::from(tag));
        let blitz_attrs = attrs
            .into_iter()
            .map(|(k, v)| Attribute {
                name: QualName::new(None, ns!(), LocalName::from(k.as_str())),
                value: v,
            })
            .collect();
        let id = self.inner.create_element(qual, blitz_attrs);
        self.mark(id, |d| d.inserted = true);
        id
    }

    pub fn create_text_node(&mut self, text: &str) -> NodeId {
        let id = self.inner.create_text_node(text);
        self.mark(id, |d| d.inserted = true);
        id
    }

    pub fn append_children(&mut self, parent_id: NodeId, child_ids: &[NodeId]) {
        self.inner.append_children(parent_id, child_ids);
        for &cid in child_ids {
            self.mark(cid, |d| d.inserted = true);
        }
    }

    pub fn remove_node(&mut self, node_id: NodeId) {
        self.mutated = true;
        let prev_gen = *self.generation;
        self.removed_since_clear
            .push(SnapshotRef::new(prev_gen, node_id.as_u64()));
        self.meta.remove(&node_id);
        self.inner.remove_node(node_id);
    }

    pub fn set_attribute(&mut self, node_id: NodeId, name: &str, value: &str) {
        let qual = QualName::new(None, ns!(), LocalName::from(name));
        self.inner.set_attribute(node_id, qual, value);
        self.mark(node_id, |d| d.attr_changed = true);
        if let Some(ev) = name.strip_prefix("on")
            && !ev.is_empty()
        {
            self.meta
                .entry(node_id)
                .or_default()
                .listeners
                .insert(ev.to_ascii_lowercase());
        }
    }

    pub fn clear_attribute(&mut self, node_id: NodeId, name: &str) {
        let qual = QualName::new(None, ns!(), LocalName::from(name));
        self.inner.clear_attribute(node_id, qual);
        self.mark(node_id, |d| d.attr_changed = true);
    }

    pub fn set_node_text(&mut self, node_id: NodeId, value: &str) {
        self.inner.set_node_text(node_id, value);
        self.mark(node_id, |d| d.text_changed = true);
    }

    /// Replace all child nodes of an element with a single text node (standard `el.textContent = ...`).
    pub fn set_element_text_content(&mut self, node_id: NodeId, value: &str) {
        let existing = self.inner.child_ids(node_id);
        for cid in existing {
            self.remove_node(cid);
        }
        if !value.is_empty() {
            let tid = self.inner.create_text_node(value);
            self.inner.append_children(node_id, &[tid]);
        }
        self.mark(node_id, |d| d.text_changed = true);
    }

    /// Parse an HTML fragment and replace an element's children (standard `el.innerHTML = ...`).
    pub fn set_inner_html(&mut self, node_id: NodeId, html: &str) {
        let existing = self.inner.child_ids(node_id);
        for cid in existing {
            let prev_gen = *self.generation;
            self.removed_since_clear
                .push(SnapshotRef::new(prev_gen, cid.as_u64()));
            self.meta.remove(&cid);
        }
        self.inner.set_inner_html(node_id, html);
        self.mark(node_id, |d| d.attr_changed = true);
        for cid in self.inner.child_ids(node_id) {
            self.mark(cid, |d| d.inserted = true);
        }
    }

    pub fn set_style_property(&mut self, node_id: NodeId, name: &str, value: &str) {
        self.inner.set_style_property(node_id, name, value);
        self.mark(node_id, |d| d.attr_changed = true);
    }

    pub fn mark_state_changed(&mut self, node_id: NodeId) {
        self.mark(node_id, |d| d.state_changed = true);
    }
}

impl Drop for SimMutator<'_> {
    fn drop(&mut self) {
        self.inner.flush();
        if self.mutated {
            *self.generation = self.pending_gen;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOGIN_HTML: &str = r#"<!doctype html><html><head><title>Login Page</title></head><body>
        <form aria-label="Sign In">
            <label for="email">Email Address</label>
            <input id="email" type="email" required />
            <button id="submit" disabled>Go</button>
            <div id="custom" onclick="save()">Save</div>
        </form>
    </body></html>"#;

    #[test]
    fn computes_semantic_roles_names_listeners_and_ax_tree() {
        let doc = SimDocument::from_html(LOGIN_HTML, "https://example.test/login", 1280, 720);
        assert_eq!((doc.title().as_str(), doc.generation()), ("Login Page", 1));

        let email_id = doc.get_element_by_id("email").unwrap();
        assert_eq!(doc.semantic_role_and_name(email_id).unwrap(), ("textbox".into(), Some("Email Address".into())));
        assert!(doc.node_states(email_id).contains(&NodeState::Required));

        let custom_id = doc.get_element_by_id("custom").unwrap();
        assert_eq!(doc.listeners(custom_id), vec!["click".to_string()]);
        assert_eq!(doc.semantic_role_and_name(custom_id).unwrap(), ("button".into(), Some("Save".into())));
        assert!(!doc.accessibility_tree().nodes.is_empty());
    }

    #[test]
    fn mutation_advances_generation_invalidates_stale_refs_and_marks_dirty() {
        let mut doc = SimDocument::from_html(LOGIN_HTML, "https://example.test/login", 1280, 720);
        let submit_id = doc.get_element_by_id("submit").unwrap();
        let old_ref = doc.snapshot_ref(submit_id);
        assert_eq!(doc.resolve_ref(old_ref).unwrap(), submit_id);

        doc.mutate().clear_attribute(submit_id, "disabled");
        assert_eq!(doc.generation(), 2);
        assert!(matches!(doc.resolve_ref(old_ref), Err(DomError::StaleRef { current: 2, .. })));
        assert!(doc.dirty_nodes().iter().any(|(id, f)| *id == submit_id && f.attr_changed));
        assert!(!doc.node_states(submit_id).contains(&NodeState::Disabled));
    }
}
