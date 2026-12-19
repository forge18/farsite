//! Two-tier session checkpoints, parallel branching (`fork`), and rollback (`rewind`).

use crate::native_tab::Tab;
use crate::profiles::ResolvedProfile;
use crate::session_state::Session;
use farsite_dom::{DomNodeId, SimDocument};
use farsite_js::{JsEngine, QuickJsEngine};
use farsite_net::NetClient;
use farsite_proto::{ActionDiagnostic, BrowserProfile, DiagnosticCode};
use farsite_semantic::SemanticGraph;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct TabCheckpoint {
    pub name: String,
    pub url: String,
    pub html_snapshot: String,
    pub local_storage: BTreeMap<String, String>,
    pub session_storage: BTreeMap<String, String>,
    pub viewport: (u32, u32),
}

/// Capture a live tab's full client state (URL, serialized live DOM + attributes/values, storage).
pub fn capture_checkpoint(tab: &Tab, name: String) -> TabCheckpoint {
    let doc = tab.doc.borrow();
    let url = doc.url().to_string();
    let viewport = doc.base().viewport().window_size;
    let html_snapshot = serialize_document_html(&doc);
    let local_storage = tab.js.local_storage_snapshot();
    let session_storage = tab.js.session_storage_snapshot();

    TabCheckpoint {
        name,
        url,
        html_snapshot,
        local_storage,
        session_storage,
        viewport,
    }
}

/// Spawn a fresh [`Tab`] preloaded from a saved [`TabCheckpoint`] without re-fetching origin URLs.
pub async fn instantiate_from_checkpoint(
    cp: &TabCheckpoint,
    tab_id: u64,
    net: NetClient,
    settle_timeout: Duration,
) -> Result<Tab, ActionDiagnostic> {
    let (w, h) = if cp.viewport.0 == 0 || cp.viewport.1 == 0 {
        (1280, 720)
    } else {
        cp.viewport
    };
    let doc = Rc::new(RefCell::new(SimDocument::from_html(
        &cp.html_snapshot,
        &cp.url,
        w,
        h,
    )));
    let mut js = QuickJsEngine::new(Rc::clone(&doc), net).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("checkpoint JS init failed: {e}"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    for (k, v) in &cp.local_storage {
        js.set_local_storage(k.clone(), v.clone());
    }
    for (k, v) in &cp.session_storage {
        js.set_session_storage(k.clone(), v.clone());
    }
    js.run_inline_scripts();

    let graph = SemanticGraph::build(&doc.borrow());
    let profile = ResolvedProfile::for_profile(BrowserProfile::Chrome, (w, h));
    let mut tab = Tab::new(tab_id, doc, js, graph, false, profile);
    let _ = tab.settle(settle_timeout).await;
    tab.refresh_graph();
    Ok(tab)
}

/// Sync session storage caches from a checkpoint when rewinding.
pub fn sync_session_storage(session: &mut Session, cp: &TabCheckpoint) {
    session.local_storage = cp.local_storage.clone();
    session.session_storage = cp.session_storage.clone();
}

fn serialize_document_html(doc: &SimDocument) -> String {
    let root = doc.base().root_element().id;
    let mut out = String::from("<!doctype html>");
    serialize_node(doc, root, &mut out);
    out
}

fn serialize_node(doc: &SimDocument, node_id: DomNodeId, out: &mut String) {
    let Some(node) = doc.get_node(node_id) else {
        return;
    };
    if let Some(el) = node.element_data() {
        let tag: &str = el.name.local.as_ref();
        out.push('<');
        out.push_str(tag);
        for attr in node.attrs().unwrap_or(&[]) {
            let k: &str = attr.name.local.as_ref();
            let escaped = attr.value.replace('"', "&quot;");
            out.push_str(&format!(" {k}=\"{escaped}\""));
        }
        out.push('>');
        if matches!(
            tag,
            "area" | "base" | "br" | "col" | "embed" | "hr" | "img" | "input" | "link" | "meta" | "param" | "source" | "track" | "wbr"
        ) {
            return;
        }
        for &cid in &node.children {
            serialize_node(doc, cid, out);
        }
        out.push_str(&format!("</{tag}>"));
    } else if node.text_data().is_some() {
        out.push_str(&node.text_content());
    }
}
