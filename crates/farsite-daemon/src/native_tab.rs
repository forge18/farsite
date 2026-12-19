//! Native in-process browser tab adapter (`Tab`), trusted DOM action execution,
//! XPath evaluation, and Canvas2D pixel compositing.

use crate::profiles::ResolvedProfile;
use farsite_dom::{DomNodeId, SimDocument};
use farsite_js::{EventInit, JsEngine, QuickJsEngine};
use farsite_layout::{bounding_rect, to_page_snapshot};
use farsite_net::NetClient;
use farsite_paint::{
    PaintBackend, RenderedFrame, frames_differ_significantly, render_rgba_with_height,
};
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, DialogAction, EmulateConfig, PageSnapshot,
};
use farsite_semantic::{LoopDetector, SemanticGraph, SemanticOptions, validate_action_target};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct FormSubmission {
    pub method: String,
    pub action_url: String,
    pub fields: Vec<(String, String)>,
}

pub struct Tab {
    pub id: u64,
    pub doc: Rc<RefCell<SimDocument>>,
    pub js: QuickJsEngine,
    pub graph: SemanticGraph,
    pub attached: bool,
    pub loop_detector: LoopDetector,
    pub profile: ResolvedProfile,
    pub history: Vec<String>,
    pub history_idx: usize,
    pub dialog_policy: (DialogAction, Option<String>),
    pub keyframes: Vec<(u64, RenderedFrame)>,
    pub created_at: Instant,
    pub window_state: String,
    pub window_pos: (i32, i32),
    pub last_http_status: Option<u16>,
    pub pending_form: Option<FormSubmission>,
}

impl Tab {
    pub fn new(
        id: u64,
        doc: Rc<RefCell<SimDocument>>,
        js: QuickJsEngine,
        graph: SemanticGraph,
        attached: bool,
        profile: ResolvedProfile,
    ) -> Self {
        let initial_url = doc.borrow().url().to_string();
        Self {
            id,
            doc,
            js,
            graph,
            attached,
            loop_detector: LoopDetector::default(),
            profile,
            history: vec![initial_url],
            history_idx: 0,
            dialog_policy: (DialogAction::Dismiss, None),
            keyframes: Vec::new(),
            created_at: Instant::now(),
            window_state: "normal".to_string(),
            window_pos: (0, 0),
            last_http_status: None,
            pending_form: None,
        }
    }

    pub fn estimated_mem_bytes(&self) -> usize {
        self.doc.borrow().all_element_ids().len().saturating_mul(1024) + 128 * 1024
    }

    /// Wait until pending JS microtasks, short timers, and in-flight fetches settle.
    pub async fn settle(&mut self, timeout: Duration) -> Result<(), ActionDiagnostic> {
        let deadline = Instant::now() + timeout;
        loop {
            self.js.drain(64);
            self.doc.borrow_mut().resolve();

            let pending_fetches = self.js.pending_fetch_count();
            let pending_timers = self.js.pending_timer_count();
            let has_jobs = self.js.has_pending_jobs();

            if pending_fetches == 0 && !has_jobs {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(ActionDiagnostic {
                    code: DiagnosticCode::SettleTimeout,
                    message: format!(
                        "page did not settle within {}ms (pending_fetches={pending_fetches}, pending_timers={pending_timers})",
                        timeout.as_millis()
                    ),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                });
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub fn refresh_graph(&mut self) {
        self.refresh_graph_with_options(SemanticOptions::default());
    }

    pub fn refresh_graph_with_options(&mut self, options: SemanticOptions) {
        self.doc.borrow_mut().resolve();
        let snap = to_page_snapshot(&self.doc.borrow());
        let mut graph = SemanticGraph::from_snapshot(&snap, options);
        if let Some(status) = self.last_http_status {
            graph.set_page_health(farsite_semantic::classify_page_health(&snap, Some(status)));
        }
        self.graph = graph;
    }

    pub fn render_full_frame(&mut self, backend: PaintBackend) -> Result<RenderedFrame, String> {
        self.render_full_frame_with_height(backend, false)
    }

    pub fn render_full_frame_with_height(
        &mut self,
        backend: PaintBackend,
        full_page: bool,
    ) -> Result<RenderedFrame, String> {
        let mut doc_mut = self.doc.borrow_mut();
        let full_height = if full_page {
            let (_, vp_h) = doc_mut.base().viewport().window_size;
            let max_bottom = doc_mut
                .all_element_ids()
                .into_iter()
                .filter_map(|id| bounding_rect(&doc_mut, id))
                .map(|r| (r.y + r.height).ceil() as u32)
                .max()
                .unwrap_or(vp_h);
            Some(max_bottom.max(vp_h).clamp(1, 16384))
        } else {
            None
        };
        let mut frame =
            render_rgba_with_height(&mut doc_mut, backend, full_height).map_err(|e| e.to_string())?;
        composite_canvas_surfaces(&doc_mut, &self.js.canvas_surfaces(), &mut frame);
        Ok(frame)
    }

    pub fn record_keyframe_if_changed(&mut self, backend: PaintBackend) {
        if let Ok(frame) = self.render_full_frame(backend) {
            let should_push = self
                .keyframes
                .last()
                .is_none_or(|(_, prev)| frames_differ_significantly(prev, &frame, 0.5));
            if should_push {
                let ts = self.created_at.elapsed().as_millis() as u64;
                if self.keyframes.len() >= 12 {
                    self.keyframes.remove(0);
                }
                self.keyframes.push((ts, frame));
            }
        }
    }

    pub fn apply_dialog_js(&mut self) {
        let accept = self.dialog_policy.0 == DialogAction::Accept;
        let prompt_val = match (&self.dialog_policy.0, &self.dialog_policy.1) {
            (DialogAction::Accept, Some(s)) => serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into()),
            (DialogAction::Accept, None) => "\"\"".to_string(),
            (DialogAction::Dismiss, _) => "null".to_string(),
        };
        let js = format!(
            "globalThis.__simLastDialog = null;\
             globalThis.alert = function(m) {{ globalThis.__simLastDialog = String(m || ''); }};\
             globalThis.confirm = function(m) {{ globalThis.__simLastDialog = String(m || ''); return {accept}; }};\
             globalThis.prompt = function(m) {{ globalThis.__simLastDialog = String(m || ''); return {prompt_val}; }};"
        );
        let _ = self.js.eval(&js);
    }

    pub fn page_snapshot(&self) -> PageSnapshot {
        to_page_snapshot(&self.doc.borrow())
    }

    pub fn apply_emulate(&mut self, config: &EmulateConfig) {
        self.profile.apply_emulate(config);
        let (w, h) = self.profile.viewport;
        self.doc.borrow_mut().set_viewport(w, h, self.profile.dpr);
        let _ = self.js.eval(&self.profile.bootstrap_js());
        self.refresh_graph();
    }

    pub fn set_dialog_policy(&mut self, action: DialogAction, prompt: Option<String>) {
        self.dialog_policy = (action, prompt);
        self.apply_dialog_js();
    }

    pub async fn submit_form(
        &mut self,
        sub: FormSubmission,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<(), ActionDiagnostic> {
        let net = self.js.net_client();
        let encoded = encode_form_urlencoded(&sub.fields);
        let resp = if sub.method.eq_ignore_ascii_case("POST") {
            let hdrs = vec![(
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            )];
            net.fetch("POST", &sub.action_url, &hdrs, Some(encoded.into_bytes()))
                .await
        } else {
            let sep = if sub.action_url.contains('?') { '&' } else { '?' };
            let url = if encoded.is_empty() {
                sub.action_url.clone()
            } else {
                format!("{}{sep}{encoded}", sub.action_url)
            };
            net.get(&url).await
        }
        .map_err(|e| match e {
            farsite_net::NetError::PolicyBlocked(reason) => {
                diag_err(DiagnosticCode::BlockedByGuardrail, reason)
            }
            other => diag_err(DiagnosticCode::Detached, format!("form submit failed: {other}")),
        })?;

        let html = response_to_html(&resp);
        let local_storage = self.js.local_storage_snapshot();
        let session_storage = self.js.session_storage_snapshot();
        let new_doc = Rc::new(RefCell::new(SimDocument::from_html_with_dpr(
            &html,
            &resp.final_url,
            self.profile.viewport.0,
            self.profile.viewport.1,
            self.profile.dpr,
            Some(self.profile.ua_css),
        )));
        let mut new_js = QuickJsEngine::new(Rc::clone(&new_doc), net).map_err(|e| {
            diag_err(DiagnosticCode::Detached, format!("JS runtime init failed: {e}"))
        })?;
        for (k, v) in local_storage {
            new_js.set_local_storage(k, v);
        }
        for (k, v) in session_storage {
            new_js.set_session_storage(k, v);
        }
        let _ = new_js.eval(&self.profile.bootstrap_js());
        new_js.run_inline_scripts();

        self.doc = new_doc;
        self.js = new_js;
        self.last_http_status = Some(resp.status);
        if self.history_idx + 1 < self.history.len() {
            self.history.truncate(self.history_idx + 1);
        }
        self.history.push(resp.final_url);
        self.history_idx = self.history.len().saturating_sub(1);
        self.apply_dialog_js();
        let _ = self.settle(settle_timeout).await;
        self.refresh_graph_with_options(sem_opts);
        Ok(())
    }
}


pub(crate) fn execute_trusted_action(
    tab: &mut Tab,
    node_id: DomNodeId,
    action: &ActionOp,
) -> Result<&'static str, ActionDiagnostic> {
    if !matches!(action, ActionOp::Hover | ActionOp::Blur) {
        tab.doc.borrow_mut().base_mut().set_focus_to(node_id);
    }

    match action {
        ActionOp::Click | ActionOp::ClickAt { .. } => {
            let outcome = tab
                .js
                .dispatch_event(
                    node_id,
                    "click",
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                )
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;

            if !outcome.default_prevented {
                let (tag, input_type, is_checked, enclosing_form) = {
                    let doc = tab.doc.borrow();
                    let tag = doc.tag_name(node_id).unwrap_or_default();
                    let ty = doc
                        .attr_value(node_id, "type")
                        .unwrap_or("")
                        .to_ascii_lowercase();
                    let checked = doc.attr_value(node_id, "checked").is_some();
                    let form = find_enclosing_tag(&doc, node_id, "form");
                    (tag, ty, checked, form)
                };

                if tag == "input" && input_type == "checkbox" {
                    {
                        let mut d = tab.doc.borrow_mut();
                        let mut m = d.mutate();
                        if is_checked {
                            m.clear_attribute(node_id, "checked");
                        } else {
                            m.set_attribute(node_id, "checked", "");
                        }
                    }
                    let _ = tab.js.dispatch_event(
                        node_id,
                        "change",
                        EventInit {
                            bubbles: true,
                            cancelable: false,
                            trusted: true,
                            key: None,
                        },
                    );
                } else if let Some(form_id) = enclosing_form
                    && ((tag == "button" && input_type != "button" && input_type != "reset")
                        || (tag == "input" && input_type == "submit"))
                {
                    let submit_res = tab.js.dispatch_event(
                        form_id,
                        "submit",
                        EventInit {
                            bubbles: true,
                            cancelable: true,
                            trusted: true,
                            key: None,
                        },
                    );
                    if submit_res.is_ok_and(|o| !o.default_prevented) {
                        tab.pending_form =
                            collect_form_submission(&tab.doc.borrow(), form_id, Some(node_id));
                    }
                } else {
                    let nav_href = {
                        let d = tab.doc.borrow();
                        let a_id = if tag == "a" {
                            Some(node_id)
                        } else {
                            find_enclosing_tag(&d, node_id, "a")
                        };
                        a_id.and_then(|aid| {
                            if d.attr_value(aid, "target") == Some("_blank") {
                                return None;
                            }
                            let href = d.attr_value(aid, "href")?.trim();
                            if href.is_empty()
                                || href.starts_with('#')
                                || href.to_ascii_lowercase().starts_with("javascript:")
                            {
                                return None;
                            }
                            let cur = d.url();
                            if !cur.starts_with("http://") && !cur.starts_with("https://") {
                                return None;
                            }
                            let resolved = crate::downloads::resolve_href(cur, href);
                            if resolved.starts_with("http://") || resolved.starts_with("https://") {
                                Some(resolved)
                            } else {
                                None
                            }
                        })
                    };
                    if let Some(action_url) = nav_href {
                        tab.pending_form = Some(FormSubmission {
                            method: "GET".to_string(),
                            action_url,
                            fields: Vec::new(),
                        });
                    }
                }
            }
            Ok("click")
        }
        ActionOp::DoubleClick => {
            for ev in ["mousedown", "mouseup", "click", "mousedown", "mouseup", "click", "dblclick"]
            {
                let _ = tab.js.dispatch_event(
                    node_id,
                    ev,
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("dblclick")
        }
        ActionOp::RightClick => {
            for ev in ["mousedown", "mouseup", "contextmenu"] {
                let _ = tab.js.dispatch_event(
                    node_id,
                    ev,
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("rightclick")
        }
        ActionOp::Hover => {
            for (ev, bubbles) in [
                ("pointerover", true),
                ("pointerenter", false),
                ("mouseover", true),
                ("mouseenter", false),
                ("mousemove", true),
            ] {
                let _ = tab.js.dispatch_event(
                    node_id,
                    ev,
                    EventInit {
                        bubbles,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("hover")
        }
        ActionOp::Focus => {
            let _ = tab.js.dispatch_event(
                node_id,
                "focus",
                EventInit {
                    bubbles: false,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            let _ = tab.js.dispatch_event(
                node_id,
                "focusin",
                EventInit {
                    bubbles: true,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            Ok("focus")
        }
        ActionOp::Blur => {
            tab.doc.borrow_mut().base_mut().clear_focus();
            let _ = tab.js.dispatch_event(
                node_id,
                "blur",
                EventInit {
                    bubbles: false,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            let _ = tab.js.dispatch_event(
                node_id,
                "focusout",
                EventInit {
                    bubbles: true,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            Ok("blur")
        }
        ActionOp::Check | ActionOp::Uncheck => {
            let desired = matches!(action, ActionOp::Check);
            let already = {
                let d = tab.doc.borrow();
                d.attr_value(node_id, "checked").is_some()
                    || d.attr_value(node_id, "aria-checked") == Some("true")
            };
            if already != desired {
                {
                    let mut d = tab.doc.borrow_mut();
                    let has_aria = d.attr_value(node_id, "aria-checked").is_some();
                    let mut m = d.mutate();
                    if desired {
                        m.set_attribute(node_id, "checked", "");
                        if has_aria {
                            m.set_attribute(node_id, "aria-checked", "true");
                        }
                    } else {
                        m.clear_attribute(node_id, "checked");
                        if has_aria {
                            m.set_attribute(node_id, "aria-checked", "false");
                        }
                    }
                }
                for ev in ["input", "change"] {
                    let _ = tab.js.dispatch_event(
                        node_id,
                        ev,
                        EventInit {
                            bubbles: true,
                            cancelable: false,
                            trusted: true,
                            key: None,
                        },
                    );
                }
            }
            Ok(if desired { "check" } else { "uncheck" })
        }
        ActionOp::DragTo { target: dst_ref } => {
            let dst_id = validate_action_target(&tab.doc.borrow(), *dst_ref)?;
            for (nid, ev) in [
                (node_id, "mousedown"),
                (node_id, "dragstart"),
                (dst_id, "dragenter"),
                (dst_id, "dragover"),
                (dst_id, "drop"),
                (node_id, "dragend"),
                (dst_id, "mouseup"),
            ] {
                let _ = tab.js.dispatch_event(
                    nid,
                    ev,
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("drag_to")
        }
        ActionOp::Press { key } => {
            let outcome = tab
                .js
                .dispatch_event(
                    node_id,
                    "keydown",
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: Some(key.clone()),
                    },
                )
                .map_err(|e| diag_err(DiagnosticCode::Detached, e.to_string()))?;
            if !outcome.default_prevented {
                let low = key.to_ascii_lowercase();
                if low == "tab" {
                    let _ = tab.js.eval("globalThis.__farsiteFocusNext(false)");
                } else if low == "shift+tab" {
                    let _ = tab.js.eval("globalThis.__farsiteFocusNext(true)");
                } else if low == "enter" {
                    let (tag, enclosing_form) = {
                        let d = tab.doc.borrow();
                        (
                            d.tag_name(node_id).unwrap_or_default(),
                            find_enclosing_tag(&d, node_id, "form"),
                        )
                    };
                    if tag == "button" || tag == "a" {
                        let _ = tab.js.dispatch_event(
                            node_id,
                            "click",
                            EventInit {
                                bubbles: true,
                                cancelable: true,
                                trusted: true,
                                key: None,
                            },
                        );
                    } else if let Some(form_id) = enclosing_form {
                        let submit_res = tab.js.dispatch_event(
                            form_id,
                            "submit",
                            EventInit {
                                bubbles: true,
                                cancelable: true,
                                trusted: true,
                                key: None,
                            },
                        );
                        if submit_res.is_ok_and(|o| !o.default_prevented) {
                            tab.pending_form =
                                collect_form_submission(&tab.doc.borrow(), form_id, None);
                        }
                    }
                }
            }
            let _ = tab.js.dispatch_event(
                node_id,
                "keyup",
                EventInit {
                    bubbles: true,
                    cancelable: true,
                    trusted: true,
                    key: Some(key.clone()),
                },
            );
            Ok("press")
        }
        ActionOp::KeyDown { key } => {
            let _ = tab.js.dispatch_event(
                node_id,
                "keydown",
                EventInit {
                    bubbles: true,
                    cancelable: true,
                    trusted: true,
                    key: Some(key.clone()),
                },
            );
            Ok("keydown")
        }
        ActionOp::KeyUp { key } => {
            let _ = tab.js.dispatch_event(
                node_id,
                "keyup",
                EventInit {
                    bubbles: true,
                    cancelable: true,
                    trusted: true,
                    key: Some(key.clone()),
                },
            );
            Ok("keyup")
        }
        ActionOp::Drag { .. } => {
            for ev in ["mousedown", "mousemove", "mouseup"] {
                let _ = tab.js.dispatch_event(
                    node_id,
                    ev,
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("drag")
        }
        ActionOp::Tap => {
            for ev in ["touchstart", "touchend", "click"] {
                let _ = tab.js.dispatch_event(
                    node_id,
                    ev,
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("tap")
        }
        ActionOp::Swipe { .. } => {
            for ev in ["touchstart", "touchmove", "touchend"] {
                let _ = tab.js.dispatch_event(
                    node_id,
                    ev,
                    EventInit {
                        bubbles: true,
                        cancelable: true,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("swipe")
        }
        ActionOp::Type { text, clear } => {
            let (is_editable, existing) = {
                let d = tab.doc.borrow();
                let editable = d.attr_value(node_id, "contenteditable") == Some("true");
                let prev = if editable {
                    d.text_content(node_id)
                } else {
                    d.attr_value(node_id, "value").unwrap_or("").to_string()
                };
                (editable, prev)
            };
            let next = if *clear {
                text.clone()
            } else {
                format!("{existing}{text}")
            };
            {
                let mut d = tab.doc.borrow_mut();
                let mut m = d.mutate();
                if is_editable {
                    m.set_element_text_content(node_id, &next);
                } else {
                    m.set_attribute(node_id, "value", &next);
                }
            }
            for ev in ["input", "change"] {
                let _ = tab.js.dispatch_event(
                    node_id,
                    ev,
                    EventInit {
                        bubbles: true,
                        cancelable: false,
                        trusted: true,
                        key: None,
                    },
                );
            }
            Ok("type")
        }
        ActionOp::Select { value } => {
            {
                let mut d = tab.doc.borrow_mut();
                let mut m = d.mutate();
                m.set_attribute(node_id, "value", value);
            }
            let _ = tab.js.dispatch_event(
                node_id,
                "change",
                EventInit {
                    bubbles: true,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            Ok("select")
        }
        ActionOp::Scroll { dx, dy } => {
            {
                let mut d = tab.doc.borrow_mut();
                let cur = d.base().viewport_scroll();
                d.base_mut().set_viewport_scroll(blitz_dom::util::Point {
                    x: cur.x + *dx as f64,
                    y: cur.y + *dy as f64,
                });
            }
            let _ = tab.js.dispatch_event(
                node_id,
                "scroll",
                EventInit {
                    bubbles: false,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            Ok("scroll")
        }
        ActionOp::Upload { path } => {
            {
                let mut d = tab.doc.borrow_mut();
                let mut m = d.mutate();
                m.set_attribute(node_id, "value", path);
            }
            let _ = tab.js.dispatch_event(
                node_id,
                "change",
                EventInit {
                    bubbles: true,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            Ok("upload")
        }
        ActionOp::UploadFiles { paths } => {
            let joined = paths.join(",");
            {
                let mut d = tab.doc.borrow_mut();
                let mut m = d.mutate();
                m.set_attribute(node_id, "value", &joined);
                m.set_attribute(node_id, "data-farsite-files", &joined);
            }
            let _ = tab.js.dispatch_event(
                node_id,
                "change",
                EventInit {
                    bubbles: true,
                    cancelable: false,
                    trusted: true,
                    key: None,
                },
            );
            Ok("upload_files")
        }
    }
}

/// Lightweight XPath subset evaluator for the native engine:
/// supports `//tag`, `//*[@attr='val']`, `//tag[@attr='val']`, and `//tag[contains(.,'text')]`.
pub(crate) fn native_xpath_query(doc: &SimDocument, expr: &str, limit: usize) -> Vec<DomNodeId> {
    let trimmed = expr.trim();
    let body = trimmed
        .strip_prefix("//")
        .or_else(|| trimmed.strip_prefix('/'))
        .unwrap_or(trimmed);
    let (tag_part, pred_part) = match body.find('[') {
        Some(idx) => {
            let tag = body[..idx].trim();
            let pred = body[idx + 1..].trim_end_matches(']').trim();
            (tag, Some(pred))
        }
        None => (body.trim(), None),
    };
    let want_tag = if tag_part.is_empty() || tag_part == "*" {
        None
    } else {
        Some(tag_part.to_ascii_lowercase())
    };
    let mut out = Vec::new();
    for nid in doc.all_element_ids() {
        if out.len() >= limit {
            break;
        }
        if let Some(ref wt) = want_tag
            && doc.tag_name(nid).as_deref() != Some(wt.as_str())
        {
            continue;
        }
        if let Some(pred) = pred_part {
            let matched = if let Some(rest) = pred.strip_prefix('@') {
                if let Some((attr, val_raw)) = rest.split_once('=') {
                    let val = val_raw.trim().trim_matches('\'').trim_matches('"');
                    doc.attr_value(nid, attr.trim()) == Some(val)
                } else {
                    doc.attr_value(nid, rest.trim()).is_some()
                }
            } else if pred.starts_with("contains(") && pred.ends_with(')') {
                let inner = &pred["contains(".len()..pred.len() - 1];
                if let Some((lhs, rhs)) = inner.split_once(',') {
                    let needle = rhs.trim().trim_matches('\'').trim_matches('"');
                    let lhs = lhs.trim();
                    if let Some(attr) = lhs.strip_prefix('@') {
                        doc.attr_value(nid, attr)
                            .is_some_and(|v| v.contains(needle))
                    } else {
                        doc.text_content(nid).contains(needle)
                    }
                } else {
                    false
                }
            } else {
                true
            };
            if !matched {
                continue;
            }
        }
        out.push(nid);
    }
    out
}

fn composite_canvas_surfaces(
    doc: &SimDocument,
    surfaces: &[(u64, farsite_js::CanvasSurface)],
    frame: &mut RenderedFrame,
) {
    for (nid, surface) in surfaces {
        let Some(rect) = bounding_rect(doc, DomNodeId::from_u64(*nid)) else {
            continue;
        };
        let dst_x0 = rect.x.round() as i32;
        let dst_y0 = rect.y.round() as i32;
        let draw_w = rect.width.round().max(1.0) as u32;
        let draw_h = rect.height.round().max(1.0) as u32;
        for py in 0..draw_h {
            let fy = dst_y0 + py as i32;
            if fy < 0 || fy >= frame.height as i32 {
                continue;
            }
            let sy = ((py as u64 * surface.height as u64) / draw_h as u64)
                .min(surface.height.saturating_sub(1) as u64) as usize;
            for px in 0..draw_w {
                let fx = dst_x0 + px as i32;
                if fx < 0 || fx >= frame.width as i32 {
                    continue;
                }
                let sx = ((px as u64 * surface.width as u64) / draw_w as u64)
                    .min(surface.width.saturating_sub(1) as u64) as usize;
                let sidx = (sy * surface.width as usize + sx) * 4;
                let a = surface.rgba[sidx + 3];
                if a == 0 {
                    continue;
                }
                let didx = (fy as usize * frame.width as usize + fx as usize) * 4;
                if a == 255 {
                    frame.rgba[didx..didx + 4].copy_from_slice(&surface.rgba[sidx..sidx + 4]);
                } else {
                    let sa = a as f32 / 255.0;
                    for c in 0..3 {
                        let sc = surface.rgba[sidx + c] as f32;
                        let dc = frame.rgba[didx + c] as f32;
                        frame.rgba[didx + c] =
                            (sc * sa + dc * (1.0 - sa)).round().clamp(0.0, 255.0) as u8;
                    }
                    frame.rgba[didx + 3] = 255;
                }
            }
        }
    }
}

fn find_enclosing_tag(doc: &SimDocument, start: DomNodeId, target_tag: &str) -> Option<DomNodeId> {
    let mut cur = doc.parent_id(start);
    while let Some(id) = cur {
        if doc.tag_name(id).as_deref() == Some(target_tag) {
            return Some(id);
        }
        cur = doc.parent_id(id);
    }
    None
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn create_native_tab(
    net: NetClient,
    url: &str,
    profile: ResolvedProfile,
    attached: bool,
    local_storage: BTreeMap<String, String>,
    session_storage: BTreeMap<String, String>,
    clipboard: &str,
    init_scripts: &[String],
    sem_opts: SemanticOptions,
    settle_timeout: Duration,
) -> Result<Tab, ActionDiagnostic> {
    let (html, final_url) = if url == "about:blank" || url.is_empty() {
        (
            "<!doctype html><html><head><title>about:blank</title></head><body></body></html>"
                .to_string(),
            "about:blank".to_string(),
        )
    } else {
        let resp = net
            .get(url)
            .await
            .map_err(|e| diag_err(DiagnosticCode::Detached, format!("fetch failed: {e}")))?;
        (response_to_html(&resp), resp.final_url)
    };
    let doc = Rc::new(RefCell::new(SimDocument::from_html_with_dpr(
        &html,
        &final_url,
        profile.viewport.0,
        profile.viewport.1,
        profile.dpr,
        Some(profile.ua_css),
    )));
    let mut js = QuickJsEngine::new(Rc::clone(&doc), net).map_err(|e| {
        diag_err(
            DiagnosticCode::Detached,
            format!("JS runtime init failed: {e}"),
        )
    })?;
    for (k, v) in local_storage {
        js.set_local_storage(k, v);
    }
    for (k, v) in session_storage {
        js.set_session_storage(k, v);
    }
    let _ = js.eval(&profile.bootstrap_js());
    if !clipboard.is_empty() {
        let enc = serde_json::to_string(clipboard).unwrap_or_else(|_| "\"\"".into());
        let _ = js.eval(&format!("globalThis.__farsiteClipboard = {enc};"));
    }
    for script in init_scripts {
        let _ = js.eval(script);
    }
    js.run_inline_scripts();
    let empty_snap = farsite_proto::PageSnapshot {
        url: doc.borrow().url().to_string(),
        title: String::new(),
        generation: 1,
        engine: farsite_proto::EngineKind::Native,
        viewport: profile.viewport,
        frames: Vec::new(),
        nodes: Vec::new(),
        dirty_ids: Vec::new(),
        removed_refs: Vec::new(),
        active_dialog: None,
    };
    let initial_graph = SemanticGraph::from_snapshot(&empty_snap, sem_opts);
    let mut tab = Tab::new(0, doc, js, initial_graph, attached, profile);
    tab.apply_dialog_js();
    let _ = tab.settle(settle_timeout).await;
    tab.refresh_graph_with_options(sem_opts);
    Ok(tab)
}

fn diag_err(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

pub(crate) fn response_to_html(resp: &farsite_net::NetResponse) -> String {
    let raw = resp.text();
    let is_markup = resp
        .content_type
        .as_deref()
        .map(|ct| {
            let low = ct.to_ascii_lowercase();
            low.contains("html") || low.contains("xml")
        })
        .unwrap_or(true);
    if is_markup {
        return raw;
    }
    let escaped = raw
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!("<!doctype html><html><head><title></title></head><body><pre>{escaped}</pre></body></html>")
}

fn collect_form_submission(
    doc: &SimDocument,
    form_id: DomNodeId,
    submitter: Option<DomNodeId>,
) -> Option<FormSubmission> {
    let method = doc
        .attr_value(form_id, "method")
        .unwrap_or("GET")
        .trim()
        .to_ascii_uppercase();
    let raw_action = doc.attr_value(form_id, "action").unwrap_or("").trim();
    let action_url = if raw_action.is_empty() {
        doc.url().to_string()
    } else {
        crate::downloads::resolve_href(doc.url(), raw_action)
    };
    if !action_url.starts_with("http://") && !action_url.starts_with("https://") {
        return None;
    }
    let mut fields = Vec::new();
    for id in doc.all_element_ids() {
        if find_enclosing_tag(doc, id, "form") != Some(form_id) {
            continue;
        }
        if doc.attr_value(id, "disabled").is_some() {
            continue;
        }
        let Some(name) = doc.attr_value(id, "name").map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let tag = doc.tag_name(id).unwrap_or_default();
        match tag.as_str() {
            "input" => {
                let ty = doc
                    .attr_value(id, "type")
                    .unwrap_or("text")
                    .to_ascii_lowercase();
                match ty.as_str() {
                    "button" | "reset" | "file" | "image" => continue,
                    "submit" => {
                        if submitter != Some(id) {
                            continue;
                        }
                        fields.push((
                            name.to_string(),
                            doc.attr_value(id, "value").unwrap_or("").to_string(),
                        ));
                    }
                    "checkbox" | "radio" => {
                        if doc.attr_value(id, "checked").is_some() {
                            fields.push((
                                name.to_string(),
                                doc.attr_value(id, "value").unwrap_or("on").to_string(),
                            ));
                        }
                    }
                    _ => {
                        fields.push((
                            name.to_string(),
                            doc.attr_value(id, "value").unwrap_or("").to_string(),
                        ));
                    }
                }
            }
            "textarea" => {
                let val = doc
                    .attr_value(id, "value")
                    .map(ToString::to_string)
                    .unwrap_or_else(|| doc.text_content(id));
                fields.push((name.to_string(), val));
            }
            "select" => {
                let val = doc.attr_value(id, "value").map(ToString::to_string).or_else(|| {
                    let mut first: Option<String> = None;
                    for opt in doc.all_element_ids() {
                        if doc.tag_name(opt).as_deref() == Some("option")
                            && find_enclosing_tag(doc, opt, "select") == Some(id)
                        {
                            let v = doc
                                .attr_value(opt, "value")
                                .map(ToString::to_string)
                                .unwrap_or_else(|| doc.text_content(opt).trim().to_string());
                            if doc.attr_value(opt, "selected").is_some() {
                                return Some(v);
                            }
                            if first.is_none() {
                                first = Some(v);
                            }
                        }
                    }
                    first
                });
                if let Some(v) = val {
                    fields.push((name.to_string(), v));
                }
            }
            "button" if submitter == Some(id) => {
                fields.push((
                    name.to_string(),
                    doc.attr_value(id, "value").unwrap_or("").to_string(),
                ));
            }
            _ => {}
        }
    }
    Some(FormSubmission {
        method,
        action_url,
        fields,
    })
}

fn encode_form_urlencoded(fields: &[(String, String)]) -> String {
    fn enc(s: &str) -> String {
        let mut out = String::with_capacity(s.len());
        for b in s.bytes() {
            match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'*' => {
                    out.push(b as char);
                }
                b' ' => out.push('+'),
                _ => out.push_str(&format!("%{b:02X}")),
            }
        }
        out
    }
    fields
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}
