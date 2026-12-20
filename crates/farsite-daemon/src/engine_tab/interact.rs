//! Unified cross-engine interaction, pointer/keyboard dispatch, scrolling, window ops, and DOM lookup.

use super::{ActOutcome, EngineTab, PopupTarget, diag};
use crate::session_state::Session;
use crate::external_bridge::{check_tab_capacity, register_chrome_tab, register_firefox_tab, register_webkit_tab};
use farsite_bidi::FirefoxTab;
use farsite_cdp::ChromeTab;
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, IpcResponse, MouseOp, SemanticDiff, SnapshotRef,
    FileChooserOp, TouchOp, WindowOp,
};
use farsite_runtime::KeyDispatchMode;
use farsite_semantic::{SemanticOptions, compute_diff_from_snapshot};
use serde_json::{Value, json};
use std::time::Duration;

impl<'a> EngineTab<'a> {
    pub async fn close_by_id(session: &mut Session, engine: farsite_proto::EngineKind, id: u64) -> bool {
        match engine {
            farsite_proto::EngineKind::Chrome => {
                let Some(tab) = session.chrome_tabs.remove(&id) else { return false; };
                session.borrowed_chrome_tabs.remove(&id);
                tab.close().await;
            }
            farsite_proto::EngineKind::Firefox => {
                let Some(tab) = session.firefox_tabs.remove(&id) else { return false; };
                tab.close().await;
            }
            farsite_proto::EngineKind::Webkit => {
                let Some(tab) = session.webkit_tabs.remove(&id) else { return false; };
                tab.close().await;
            }
        }
        session.masked_tabs.remove(&id);
        true
    }

    pub async fn act(
        &mut self,
        target: SnapshotRef,
        action: &ActionOp,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<ActOutcome, ActionDiagnostic> {
        let diff = match self {
            Self::Chrome(t) => t.act(target, action, settle_timeout, sem_opts).await?,
            Self::Firefox(t) => t.act(target, action, settle_timeout, sem_opts).await?,
            Self::WebKit(t) => t.act(target, action, settle_timeout, sem_opts).await?,
        };
        Ok(ActOutcome {
            diff,
            diagnostic: None,
            popups: self.drain_popups().await,
        })
    }

    pub async fn drain_popups(&mut self) -> Vec<PopupTarget> {
        match self {
            Self::Chrome(t) => t
                .drain_popups()
                .await
                .into_iter()
                .map(|target_id| PopupTarget::Chrome {
                    cdp: t.cdp_connection(),
                    ctx_id: t.browser_context_id().to_string(),
                    target_id,
                    attached: t.attached,
                })
                .collect(),
            Self::Firefox(t) => t
                .drain_popups()
                .await
                .into_iter()
                .map(|ctx_id| PopupTarget::Firefox {
                    bidi: t.bidi_connection(),
                    user_context: t.user_context().to_string(),
                    ctx_id,
                    attached: t.attached,
                })
                .collect(),
            Self::WebKit(t) => {
                let source_tab_id = t.id;
                t.drain_popups()
                    .await
                    .into_iter()
                    .map(|proxy_id| PopupTarget::WebKit {
                        source_tab_id,
                        proxy_id,
                    })
                    .collect()
            }
        }
    }

    pub async fn open_popup_targets(
        session: &mut Session,
        popups: Vec<PopupTarget>,
        max_tabs: usize,
        default_viewport: (u32, u32),
    ) -> Option<u64> {
        Self::adopt_popup_targets(session, popups, max_tabs, default_viewport).await.into_iter().last()
    }

    pub async fn adopt_popup_targets(
        session: &mut Session,
        popups: Vec<PopupTarget>,
        max_tabs: usize,
        default_viewport: (u32, u32),
    ) -> Vec<u64> {
        let mut adopted = Vec::new();
        let chrome_source = session.active_chrome_tab;
        let firefox_source = session.active_firefox_tab;
        for popup in popups {
            if check_tab_capacity(session, max_tabs).is_err() {
                break;
            }
            match popup {
                PopupTarget::Chrome {
                    cdp,
                    ctx_id,
                    target_id,
                    attached,
                } => {
                    let new_id = session.alloc_tab_id();
                    if let Ok(mut ptab) = ChromeTab::attach_existing_target(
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
                        if configure_popup(session, EngineTab::Chrome(&mut ptab), chrome_source, false).await.is_err() {
                            ptab.close().await;
                            continue;
                        }
                        copy_popup_config(session, new_id, chrome_source);
                        register_chrome_tab(session, new_id, ptab, false);
                        adopted.push(new_id);
                    }
                }
                PopupTarget::Firefox {
                    bidi,
                    user_context,
                    ctx_id,
                    attached,
                } => {
                    let new_id = session.alloc_tab_id();
                    if let Ok(mut ptab) = FirefoxTab::attach_existing_context(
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
                        if configure_popup(session, EngineTab::Firefox(&mut ptab), firefox_source, false).await.is_err() {
                            ptab.close().await;
                            continue;
                        }
                        copy_popup_config(session, new_id, firefox_source);
                        register_firefox_tab(session, new_id, ptab);
                        adopted.push(new_id);
                    }
                }
                PopupTarget::WebKit {
                    source_tab_id,
                    proxy_id,
                } => {
                    let new_id = session.alloc_tab_id();
                    let popup_tab = if let Some(src) = session.webkit_tabs.get(&source_tab_id) {
                        src.adopt_popup(new_id, &proxy_id).await.ok()
                    } else {
                        None
                    };
                    if let Some(mut ptab) = popup_tab {
                        if configure_popup(session, EngineTab::WebKit(&mut ptab), Some(source_tab_id), true).await.is_err() {
                            ptab.close().await;
                            continue;
                        }
                        copy_popup_config(session, new_id, Some(source_tab_id));
                        register_webkit_tab(session, new_id, ptab);
                        adopted.push(new_id);
                    }
                }
            }
        }
        adopted
    }

    pub async fn press_page_key(
        &mut self,
        key: &str,
        mode: KeyDispatchMode,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<(SemanticDiff, Option<ActionDiagnostic>), ActionDiagnostic> {
        match self {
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
                t.refresh_snapshot(sem_opts).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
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
            Self::Chrome(t) => {
                t.type_focused(text)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                t.settle(settle_timeout).await?;
                t.refresh_snapshot(sem_opts).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(IpcResponse::Json {
                    value: json!({ "typed": true }),
                })
            }
            Self::Firefox(t) => {
                t.type_focused(text)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                t.settle(settle_timeout).await?;
                t.refresh_snapshot(sem_opts).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(IpcResponse::Json {
                    value: json!({ "typed": true }),
                })
            }
            Self::WebKit(t) => {
                t.type_focused(text)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                t.settle(settle_timeout).await?;
                t.refresh_snapshot(sem_opts).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(IpcResponse::Json {
                    value: json!({ "typed": true }),
                })
            }
        }
    }

    pub async fn mouse(&mut self, op: &MouseOp) -> Result<Value, ActionDiagnostic> {
        match self {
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

    pub async fn touch(&mut self, op: &TouchOp) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t.touch(op).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t.touch(op).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t.touch(op).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn file_chooser(&mut self, op: &FileChooserOp) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t.file_chooser(op).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t.file_chooser(op).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t.file_chooser(op).await.map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn scroll_page(&mut self, dx: i32, dy: i32) -> Result<Value, ActionDiagnostic> {
        match self {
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

    pub async fn scroll_into_view(
        &mut self,
        target: SnapshotRef,
    ) -> Result<Value, ActionDiagnostic> {
        let snapshot = self.snapshot();
        let (frame_id, _) = farsite_runtime::split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&snapshot)
            || !snapshot.nodes.iter().any(|node| node.id == target.node_id && node.frame_id == frame_id) {
            return Err(diag(DiagnosticCode::StaleRef, format!("ref {target} not found in current snapshot")));
        }
        match self {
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
        let snapshot = self.snapshot();
        let (frame_id, local_id) = farsite_runtime::split_frame_node_id(target.node_id);
        if !target.matches_snapshot(&snapshot)
            || !snapshot.nodes.iter().any(|node| node.id == target.node_id && node.frame_id == frame_id) {
            return Err(diag(DiagnosticCode::StaleRef, format!("ref {target} not found in current snapshot")));
        }
        let js = format!(
            "globalThis.__farsiteHighlight ? globalThis.__farsiteHighlight({local_id}) : JSON.stringify({{highlighted:false}})"
        );
        let raw = self.eval_js(&js, Some(frame_id), Duration::from_millis(500)).await?;
        serde_json::from_str(&raw).map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))
    }

    pub async fn window_op(&mut self, op: &WindowOp) -> Result<Value, ActionDiagnostic> {
        match self {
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
        if let Some(id) = frame
            && id != 0
            && !self.snapshot().frames.iter().any(|f| f.frame_id == id)
        {
            return Err(diag(
                DiagnosticCode::Detached,
                format!("frame {id} not found"),
            ));
        }
        match self {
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
            Self::Chrome(t) => t.inspect_node(target, styles, html, listeners).await,
            Self::Firefox(t) => t.inspect_node(target, styles, html, listeners).await,
            Self::WebKit(t) => t.inspect_node(target, styles, html, listeners).await,
        }
    }
}


async fn configure_popup(
    session: &Session, mut tab: EngineTab<'_>, source: Option<u64>, inherited_scripts: bool,
) -> Result<(), ActionDiagnostic> {
    let options = SemanticOptions {
        mask_untrusted: source.is_some_and(|id| session.masked_tabs.contains(&id)),
        ..Default::default()
    };
    let headers = crate::har::merged_tab_extra_headers(&session.net, &tab.url());
    tab.set_extra_headers(headers).await?;
    if !inherited_scripts {
        for script in &session.init_scripts {
            tab.add_init_script_checked(script).await?;
            // The popup document may already exist by the time it is adopted.
            tab.eval_js(script, None, Duration::from_secs(2)).await?;
        }
        if let Some(clock) = source.and_then(|id| session.tab_clock.get(&id)) {
            let script = format!("globalThis.__farsiteInitialClock={{frozen:true,nowMs:{clock}}};globalThis.__farsiteClock?.freeze({clock});");
            tab.add_init_script_checked(&script).await?;
            tab.eval_js(&script, None, Duration::from_secs(2)).await?;
        }
    }
    if let Some((action, prompt)) = source.and_then(|id| session.tab_dialog_policy.get(&id)) {
        tab.set_dialog_policy(*action, prompt.clone()).await;
    }
    if let Some(cfg) = source.and_then(|id| session.tab_emulation.get(&id)) {
        tab.emulate(cfg, options).await?;
    }
    tab.refresh_snapshot_checked(options).await?;
    Ok(())
}

fn copy_popup_config(session: &mut Session, new_id: u64, source: Option<u64>) {
    let Some(source) = source else { return };
    if session.masked_tabs.contains(&source) {
        session.masked_tabs.insert(new_id);
    }
    if let Some(cfg) = session.tab_emulation.get(&source).cloned() {
        session.tab_emulation.insert(new_id, cfg);
    }
    if let Some(dialog) = session.tab_dialog_policy.get(&source).cloned() {
        session.tab_dialog_policy.insert(new_id, dialog);
    }
    if let Some(clock) = session.tab_clock.get(&source).copied() {
        session.tab_clock.insert(new_id, clock);
    }
}
