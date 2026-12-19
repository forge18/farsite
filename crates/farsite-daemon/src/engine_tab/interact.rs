//! Unified cross-engine interaction, pointer/keyboard dispatch, scrolling, window ops, and DOM lookup.

use super::{ActOutcome, EngineTab, PopupTarget, diag};
use crate::downloads::resolve_href;
use crate::native_tab::{Tab, execute_trusted_action, native_xpath_query};
use crate::session_state::Session;
use farsite_bidi::FirefoxTab;
use farsite_cdp::ChromeTab;
use farsite_dom::SimDocument;
use farsite_js::{JsEngine, QuickJsEngine};
use farsite_layout::{bounding_rect, to_page_snapshot};
use farsite_paint::PaintBackend;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, IpcResponse, MouseOp, SemanticDiff, SnapshotRef,
    WindowOp,
};
use farsite_runtime::KeyDispatchMode;
use farsite_semantic::{
    SemanticGraph, SemanticOptions, compute_diff_from_snapshot, inspect_dom_node,
    validate_action_target,
};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

impl<'a> EngineTab<'a> {
    pub async fn act(
        &mut self,
        target: SnapshotRef,
        action: &ActionOp,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
        paint_backend: PaintBackend,
    ) -> Result<ActOutcome, ActionDiagnostic> {
        let _ = paint_backend;
        match self {
            Self::Native(t) => {
                let node_id = validate_action_target(&t.doc.borrow(), target)?;
                let blank_anchor_href = if matches!(
                    action,
                    ActionOp::Click | ActionOp::ClickAt { .. } | ActionOp::Tap
                ) {
                    let d = t.doc.borrow();
                    if d.tag_name(node_id).as_deref() == Some("a")
                        && d.attr_value(node_id, "target") == Some("_blank")
                    {
                        d.attr_value(node_id, "href")
                            .map(|h| resolve_href(d.url(), h))
                    } else {
                        None
                    }
                } else {
                    None
                };
                let before_graph = t.graph.clone();
                let prev_url = t.doc.borrow().url().to_string();
                let profile_clone = t.profile.clone();
                let attached_clone = t.attached;
                t.doc.borrow_mut().clear_dirty();

                let action_key = execute_trusted_action(t, node_id, action)?;
                let settle_err = if let Some(form_sub) = t.pending_form.take() {
                    t.submit_form(form_sub, settle_timeout, sem_opts).await?;
                    None
                } else {
                    let err = t.settle(settle_timeout).await.err();
                    t.doc.borrow_mut().resolve();
                    let snap = to_page_snapshot(&t.doc.borrow());
                    t.graph = SemanticGraph::from_snapshot(&snap, sem_opts);
                    if let Some(status) = t.last_http_status {
                        t.graph.set_page_health(farsite_semantic::classify_page_health(
                            &snap,
                            Some(status),
                        ));
                    }
                    err
                };
                let snap = to_page_snapshot(&t.doc.borrow());
                let diff = compute_diff_from_snapshot(&snap, &before_graph, &t.graph, &prev_url);
                let warning = t.loop_detector.record_and_diagnose(
                    &t.doc.borrow(),
                    action_key,
                    node_id,
                    target,
                    &diff,
                );
                let mut popup_urls: Vec<String> = t
                    .js
                    .eval("globalThis.__farsiteDrainPopups ? globalThis.__farsiteDrainPopups() : '[]'")
                    .ok()
                    .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|u| !u.trim().is_empty())
                    .map(|u| resolve_href(&prev_url, &u))
                    .collect();
                if let Some(href) = blank_anchor_href
                    && !popup_urls.contains(&href)
                {
                    popup_urls.push(href);
                }
                let popups = popup_urls
                    .into_iter()
                    .map(|url| PopupTarget::NativeUrl {
                        url,
                        profile: Box::new(profile_clone.clone()),
                        attached: attached_clone,
                    })
                    .collect();
                Ok(ActOutcome {
                    diff,
                    diagnostic: settle_err.or(warning),
                    popups,
                })
            }
            Self::Chrome(t) => {
                let diff = t.act(target, action, settle_timeout, sem_opts).await?;
                let cdp = t.cdp_connection();
                let ctx_id = t.browser_context_id().to_string();
                let attached = t.attached;
                let popups = t
                    .drain_popups()
                    .await
                    .into_iter()
                    .map(|target_id| PopupTarget::Chrome {
                        cdp: cdp.clone(),
                        ctx_id: ctx_id.clone(),
                        target_id,
                        attached,
                    })
                    .collect();
                Ok(ActOutcome {
                    diff,
                    diagnostic: None,
                    popups,
                })
            }
            Self::Firefox(t) => {
                let diff = t.act(target, action, settle_timeout, sem_opts).await?;
                let bidi = t.bidi_connection();
                let user_context = t.user_context().to_string();
                let attached = t.attached;
                let popups = t
                    .drain_popups()
                    .await
                    .into_iter()
                    .map(|ctx_id| PopupTarget::Firefox {
                        bidi: bidi.clone(),
                        user_context: user_context.clone(),
                        ctx_id,
                        attached,
                    })
                    .collect();
                Ok(ActOutcome {
                    diff,
                    diagnostic: None,
                    popups,
                })
            }
            Self::WebKit(t) => {
                let diff = t.act(target, action, settle_timeout, sem_opts).await?;
                Ok(ActOutcome {
                    diff,
                    diagnostic: None,
                    popups: Vec::new(),
                })
            }
        }
    }

    pub async fn open_popup_targets(
        session: &mut Session,
        popups: Vec<PopupTarget>,
        max_tabs: usize,
        default_viewport: (u32, u32),
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Option<u64> {
        let mut last_id = None;
        for popup in popups {
            if session.total_tab_count() >= max_tabs {
                break;
            }
            match popup {
                PopupTarget::NativeUrl {
                    url,
                    profile,
                    attached,
                } => {
                    if let Ok(resp) = session.net.get(&url).await {
                        let new_id = session.alloc_tab_id();
                        let doc = Rc::new(RefCell::new(SimDocument::from_html_with_dpr(
                            &resp.text(),
                            &resp.final_url,
                            profile.viewport.0,
                            profile.viewport.1,
                            profile.dpr,
                            Some(profile.ua_css),
                        )));
                        if let Ok(mut js) =
                            QuickJsEngine::new(Rc::clone(&doc), session.net.clone())
                        {
                            let _ = js.eval(&profile.bootstrap_js());
                            let _ = js.run_inline_scripts();
                            let graph = SemanticGraph::build_with_options(&doc.borrow(), sem_opts);
                            let mut popup_tab =
                                Tab::new(new_id, doc, js, graph, attached, *profile);
                            let _ = popup_tab.settle(settle_timeout).await;
                            popup_tab.refresh_graph_with_options(sem_opts);
                            session.tabs.insert(new_id, popup_tab);
                            session.active_tab = Some(new_id);
                            last_id = Some(new_id);
                        }
                    }
                }
                PopupTarget::Chrome {
                    cdp,
                    ctx_id,
                    target_id,
                    attached,
                } => {
                    let new_id = session.alloc_tab_id();
                    if let Ok(ptab) = ChromeTab::attach_existing_target(
                        cdp,
                        new_id,
                        ctx_id,
                        target_id,
                        default_viewport,
                        attached,
                        session.net.policy(),
                        session.net.mocks(),
                    )
                    .await
                    {
                        session.chrome_tabs.insert(new_id, ptab);
                        session.active_chrome_tab = Some(new_id);
                        last_id = Some(new_id);
                    }
                }
                PopupTarget::Firefox {
                    bidi,
                    user_context,
                    ctx_id,
                    attached,
                } => {
                    let new_id = session.alloc_tab_id();
                    if let Ok(ptab) = FirefoxTab::attach_existing_context(
                        bidi,
                        new_id,
                        user_context,
                        ctx_id,
                        default_viewport,
                        attached,
                        session.net.policy(),
                        session.net.mocks(),
                    )
                    .await
                    {
                        session.firefox_tabs.insert(new_id, ptab);
                        session.active_firefox_tab = Some(new_id);
                        last_id = Some(new_id);
                    }
                }
            }
        }
        last_id
    }

    pub async fn press_page_key(
        &mut self,
        key: &str,
        mode: KeyDispatchMode,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<(SemanticDiff, Option<ActionDiagnostic>), ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let target_node = {
                    let d = t.doc.borrow();
                    d.base()
                        .get_focussed_node_id()
                        .or_else(|| d.query_selector("body").ok().flatten())
                        .unwrap_or_else(|| d.base().root_node().id)
                };
                let op = match mode {
                    KeyDispatchMode::Press => ActionOp::Press { key: key.into() },
                    KeyDispatchMode::Down => ActionOp::KeyDown { key: key.into() },
                    KeyDispatchMode::Up => ActionOp::KeyUp { key: key.into() },
                };
                let before_graph = t.graph.clone();
                let prev_url = t.doc.borrow().url().to_string();
                t.doc.borrow_mut().clear_dirty();
                execute_trusted_action(t, target_node, &op)?;
                let settle_diag = t.settle(settle_timeout).await.err();
                t.doc.borrow_mut().resolve();
                let snap = to_page_snapshot(&t.doc.borrow());
                t.graph = SemanticGraph::from_snapshot(&snap, sem_opts);
                let diff = compute_diff_from_snapshot(&snap, &before_graph, &t.graph, &prev_url);
                Ok((diff, settle_diag))
            }
            Self::Chrome(t) => t
                .press_page_key(key, mode, settle_timeout, sem_opts)
                .await
                .map(|d| (d, None)),
            Self::Firefox(t) => t
                .press_page_key(key, mode, settle_timeout, sem_opts)
                .await
                .map(|d| (d, None)),
            Self::WebKit(t) => {
                let before = t.graph().clone();
                let prev_url = t.url().to_string();
                let res = match mode {
                    KeyDispatchMode::Press => t.press_key(key).await,
                    KeyDispatchMode::Down => t.key_event("keyDown", key).await,
                    KeyDispatchMode::Up => t.key_event("keyUp", key).await,
                };
                res.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let _ = t.refresh_snapshot(sem_opts).await;
                let diff = compute_diff_from_snapshot(t.snapshot(), &before, t.graph(), &prev_url);
                Ok((diff, None))
            }
        }
    }

    pub async fn type_focused(
        &mut self,
        text: &str,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<IpcResponse, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let target_node = {
                    let d = t.doc.borrow();
                    d.base()
                        .get_focussed_node_id()
                        .or_else(|| d.query_selector("body").ok().flatten())
                        .unwrap_or_else(|| d.base().root_node().id)
                };
                let before_graph = t.graph.clone();
                let prev_url = t.doc.borrow().url().to_string();
                t.doc.borrow_mut().clear_dirty();
                execute_trusted_action(
                    t,
                    target_node,
                    &ActionOp::Type {
                        text: text.to_string(),
                        clear: false,
                    },
                )?;
                let settle_diag = t.settle(settle_timeout).await.err();
                t.doc.borrow_mut().resolve();
                let snap = to_page_snapshot(&t.doc.borrow());
                t.graph = SemanticGraph::from_snapshot(&snap, sem_opts);
                let diff = compute_diff_from_snapshot(&snap, &before_graph, &t.graph, &prev_url);
                Ok(IpcResponse::Diff {
                    diff,
                    diagnostic: settle_diag,
                })
            }
            Self::Chrome(t) => {
                t.type_focused(text)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let _ = t.settle(settle_timeout).await;
                let _ = t.refresh_snapshot(sem_opts).await;
                Ok(IpcResponse::Json {
                    value: json!({ "typed": true }),
                })
            }
            Self::Firefox(t) => {
                t.type_focused(text)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let _ = t.settle(settle_timeout).await;
                let _ = t.refresh_snapshot(sem_opts).await;
                Ok(IpcResponse::Json {
                    value: json!({ "typed": true }),
                })
            }
            Self::WebKit(t) => {
                t.type_focused(text)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let _ = t.refresh_snapshot(sem_opts).await;
                Ok(IpcResponse::Json {
                    value: json!({ "typed": true }),
                })
            }
        }
    }

    pub async fn mouse(&mut self, op: &MouseOp) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(_) => Ok(json!({ "ok": true, "op": op, "engine": "native" })),
            Self::Chrome(t) => t
                .mouse(op)
                .await
                .map(|()| json!({ "ok": true, "op": op, "engine": "chrome" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .mouse(op)
                .await
                .map(|()| json!({ "ok": true, "op": op, "engine": "firefox" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .mouse(op)
                .await
                .map(|()| json!({ "ok": true, "op": op, "engine": "webkit" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn scroll_page(&mut self, dx: i32, dy: i32) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let _ = t.js.eval(&format!("window.scrollBy({dx}, {dy}); true"));
                Ok(json!({ "scrolled": true, "dx": dx, "dy": dy, "engine": "native" }))
            }
            Self::Chrome(t) => t
                .scroll_page(dx, dy)
                .await
                .map(|()| json!({ "scrolled": true, "dx": dx, "dy": dy, "engine": "chrome" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .scroll_page(dx, dy)
                .await
                .map(|()| json!({ "scrolled": true, "dx": dx, "dy": dy, "engine": "firefox" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .scroll_page(dx, dy)
                .await
                .map(|()| json!({ "scrolled": true, "dx": dx, "dy": dy, "engine": "webkit" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn scroll_into_view(&mut self, target: SnapshotRef) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(_) => Ok(json!({ "scrolled": true, "target": target, "engine": "native" })),
            Self::Chrome(t) => t
                .scroll_into_view(target)
                .await
                .map(|()| json!({ "scrolled": true, "target": target, "engine": "chrome" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .scroll_into_view(target)
                .await
                .map(|()| json!({ "scrolled": true, "target": target, "engine": "firefox" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .scroll_into_view(target)
                .await
                .map(|()| json!({ "scrolled": true, "target": target, "engine": "webkit" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn highlight(&mut self, target: SnapshotRef) -> Result<Value, ActionDiagnostic> {
        let (_, local_id) = farsite_runtime::split_frame_node_id(target.node_id);
        let js = format!(
            "globalThis.__farsiteHighlight ? globalThis.__farsiteHighlight({local_id}) : JSON.stringify({{highlighted:false}})"
        );
        match self {
            Self::Native(t) => {
                let snap = to_page_snapshot(&t.doc.borrow());
                let rect = snap
                    .nodes
                    .iter()
                    .find(|n| n.id == target.node_id)
                    .and_then(|n| n.rect);
                Ok(json!({ "highlighted": rect.is_some(), "target": target, "rect": rect }))
            }
            Self::Chrome(t) => {
                let raw = t
                    .eval(&js)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "highlighted": false })))
            }
            Self::Firefox(t) => {
                let raw = t
                    .eval(&js)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "highlighted": false })))
            }
            Self::WebKit(t) => {
                let raw = t
                    .eval(&js)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "highlighted": false })))
            }
        }
    }

    pub async fn window_op(&mut self, op: &WindowOp) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                match op {
                    WindowOp::Get => {}
                    WindowOp::Maximize => {
                        t.window_state = "maximized".into();
                        t.profile.viewport = (1920, 1080);
                        let dpr = t.profile.dpr;
                        t.doc.borrow_mut().set_viewport(1920, 1080, dpr);
                        t.refresh_graph();
                    }
                    WindowOp::Minimize => {
                        t.window_state = "minimized".into();
                    }
                    WindowOp::Fullscreen => {
                        t.window_state = "fullscreen".into();
                        t.profile.viewport = (1920, 1080);
                        let dpr = t.profile.dpr;
                        t.doc.borrow_mut().set_viewport(1920, 1080, dpr);
                        t.refresh_graph();
                    }
                    WindowOp::Restore => {
                        t.window_state = "normal".into();
                        t.profile.viewport = (1280, 720);
                        let dpr = t.profile.dpr;
                        t.doc.borrow_mut().set_viewport(1280, 720, dpr);
                        t.refresh_graph();
                    }
                    WindowOp::SetRect {
                        x,
                        y,
                        width,
                        height,
                    } => {
                        t.window_state = "normal".into();
                        if let Some(nx) = x {
                            t.window_pos.0 = *nx;
                        }
                        if let Some(ny) = y {
                            t.window_pos.1 = *ny;
                        }
                        let nw = width.unwrap_or(t.profile.viewport.0);
                        let nh = height.unwrap_or(t.profile.viewport.1);
                        let dpr = t.profile.dpr;
                        t.profile.viewport = (nw, nh);
                        t.doc.borrow_mut().set_viewport(nw, nh, dpr);
                        t.refresh_graph();
                    }
                }
                Ok(json!({
                    "engine": "native",
                    "state": t.window_state,
                    "x": t.window_pos.0,
                    "y": t.window_pos.1,
                    "width": t.profile.viewport.0,
                    "height": t.profile.viewport.1,
                }))
            }
            Self::Chrome(t) => t
                .window_op(op)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .window_op(op)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .window_op(op)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn find_by_selector(
        &mut self,
        selector: &str,
        xpath: bool,
        limit: usize,
        frame: Option<u64>,
        pierce_shadow: bool,
    ) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                if let Some(fid) = frame
                    && fid > 0
                {
                    return Err(diag(
                        DiagnosticCode::Detached,
                        format!(
                            "frame {fid} not found in native engine (use `frames` or `--engine chrome`/`firefox` for nested iframe documents)"
                        ),
                    ));
                }
                let d = t.doc.borrow();
                let gen_id = d.generation();
                let matched_ids = if xpath {
                    native_xpath_query(&d, selector, limit)
                } else {
                    let effective_sel = if selector.contains(">>>") {
                        selector
                            .split(">>>")
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .collect::<Vec<_>>()
                            .join(" ")
                    } else {
                        selector.to_string()
                    };
                    d.query_selector_all(&effective_sel)
                        .map(|v| v.into_iter().take(limit).collect())
                        .map_err(|e| {
                            diag(
                                DiagnosticCode::Detached,
                                format!("invalid CSS selector '{selector}': {e}"),
                            )
                        })?
                };
                let hits: Vec<Value> = matched_ids
                    .into_iter()
                    .map(|nid| {
                        let tag = d.tag_name(nid).unwrap_or_default();
                        let text = d.text_content(nid);
                        let rect = bounding_rect(&d, nid);
                        json!({
                            "ref": SnapshotRef::new(gen_id, nid.as_u64()).to_string(),
                            "id": nid.as_u64(),
                            "tag": tag,
                            "text": text.trim().chars().take(160).collect::<String>(),
                            "frame_id": 0,
                            "rect": rect,
                        })
                    })
                    .collect();
                Ok(json!({
                    "selector": selector,
                    "xpath": xpath,
                    "pierce_shadow": pierce_shadow,
                    "generation": gen_id,
                    "hits": hits,
                }))
            }
            Self::Chrome(t) => {
                let mut val = t
                    .find_by_selector(selector, xpath, limit, frame, pierce_shadow)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                val["selector"] = json!(selector);
                val["xpath"] = json!(xpath);
                val["pierce_shadow"] = json!(pierce_shadow);
                val["generation"] = json!(t.generation());
                Ok(val)
            }
            Self::Firefox(t) => {
                let mut val = t
                    .find_by_selector(selector, xpath, limit, frame, pierce_shadow)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                val["selector"] = json!(selector);
                val["xpath"] = json!(xpath);
                val["pierce_shadow"] = json!(pierce_shadow);
                val["generation"] = json!(t.generation());
                Ok(val)
            }
            Self::WebKit(t) => {
                let mut val = t
                    .find_by_selector(selector, xpath, limit, frame, pierce_shadow)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                val["selector"] = json!(selector);
                val["xpath"] = json!(xpath);
                val["pierce_shadow"] = json!(pierce_shadow);
                val["generation"] = json!(t.generation());
                Ok(val)
            }
        }
    }

    pub async fn inspect_node(
        &mut self,
        target: SnapshotRef,
        styles: bool,
        html: bool,
        listeners: bool,
    ) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(t) => inspect_dom_node(&t.doc.borrow(), target, styles, html, listeners)
                .and_then(|v| serde_json::to_value(v).map_err(|_| farsite_semantic::SemanticError::UnknownRegion(farsite_proto::RegionId(0))))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Chrome(t) => t.inspect_node(target, styles, html, listeners).await,
            Self::Firefox(t) => t.inspect_node(target, styles, html, listeners).await,
            Self::WebKit(t) => t.inspect_node(target, styles, html, listeners).await,
        }
    }
}
