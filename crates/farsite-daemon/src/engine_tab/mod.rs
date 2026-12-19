//! Real async 4-adapter browser **seam** (`EngineTab`) replacing the dead sync `BrowserBackend`.
//! Unifies primitive operations across Native (`Tab`), Chrome (`ChromeTab`), Firefox (`FirefoxTab`),
//! and WebKit (`WebKitTab`) so high-level daemon orchestration lives once in `dispatch`.

mod capture;
mod interact;
mod net;
mod storage;

pub(crate) use self::net::{
    native_curl_for_request, native_har_json, native_network_history_json, native_network_inspect,
    native_response_body,
};
pub(crate) use self::storage::native_storage_op;

use crate::native_tab::Tab;
use crate::profiles::ResolvedProfile;
use crate::session_state::Session;
use farsite_bidi::{BidiConnection, FirefoxTab};
use farsite_cdp::{CdpConnection, ChromeTab};
use farsite_dom::SimDocument;
use farsite_js::{JsEngine, QuickJsEngine};
use farsite_layout::to_page_snapshot;
use farsite_net::NetClient;
use farsite_paint::RenderedFrame;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EngineKind, PageSnapshot, Rect, RegionMap, SemanticDiff,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use farsite_webkit::WebKitTab;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

/// Popup handle surfaced by [`EngineTab::act`] so [`crate::dispatch`] can open it uniformly.
pub enum PopupTarget {
    NativeUrl {
        url: String,
        profile: Box<ResolvedProfile>,
        attached: bool,
    },
    Chrome {
        cdp: CdpConnection,
        ctx_id: String,
        target_id: String,
        attached: bool,
    },
    Firefox {
        bidi: BidiConnection,
        user_context: String,
        ctx_id: String,
        attached: bool,
    },
}

/// Outcome of executing a single action through [`EngineTab::act`].
pub struct ActOutcome {
    pub diff: SemanticDiff,
    pub diagnostic: Option<ActionDiagnostic>,
    pub popups: Vec<PopupTarget>,
}

/// Raw captured frame + metadata returned by [`EngineTab::capture_shot`].
pub struct ShotCapture {
    pub frame: RenderedFrame,
    pub crop_rect: Option<Rect>,
    pub annotated_count: usize,
    pub generation: u64,
    pub frame_count: usize,
    pub tab_id: u64,
}

/// Mutable handle to the active tab across any of the four browser adapters.
pub enum EngineTab<'a> {
    Native(&'a mut Tab),
    Chrome(&'a mut ChromeTab),
    Firefox(&'a mut FirefoxTab),
    WebKit(&'a mut WebKitTab),
}

impl<'a> EngineTab<'a> {
    pub fn from_session(session: &'a mut Session, engine: EngineKind) -> Result<Self, ActionDiagnostic> {
        match engine {
            EngineKind::Chrome => {
                let tid = session.active_chrome_tab.ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        "no open Chrome tab in session; run `farsite --engine chrome open <url>` first",
                    )
                })?;
                session
                    .chrome_tabs
                    .get_mut(&tid)
                    .map(EngineTab::Chrome)
                    .ok_or_else(|| diag(DiagnosticCode::Detached, format!("Chrome tab {tid} not found")))
            }
            EngineKind::Firefox => {
                let tid = session.active_firefox_tab.ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        "no open Firefox tab in session; run `farsite --engine firefox open <url>` first",
                    )
                })?;
                session
                    .firefox_tabs
                    .get_mut(&tid)
                    .map(EngineTab::Firefox)
                    .ok_or_else(|| diag(DiagnosticCode::Detached, format!("Firefox tab {tid} not found")))
            }
            EngineKind::Webkit => {
                let tid = session.active_webkit_tab.ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        "no open WebKit tab in session; run `farsite --engine webkit open <url>` first",
                    )
                })?;
                session
                    .webkit_tabs
                    .get_mut(&tid)
                    .map(EngineTab::WebKit)
                    .ok_or_else(|| diag(DiagnosticCode::Detached, format!("WebKit tab {tid} not found")))
            }
            EngineKind::Native | EngineKind::Auto => {
                let tid = session.active_tab.ok_or_else(|| {
                    diag(
                        DiagnosticCode::Detached,
                        "no open tab in session; run `farsite open <url>` first",
                    )
                })?;
                session
                    .tabs
                    .get_mut(&tid)
                    .map(EngineTab::Native)
                    .ok_or_else(|| diag(DiagnosticCode::Detached, format!("active tab {tid} not found")))
            }
        }
    }

    /// Resolve whichever tab is currently active in `session`, honoring `preferred_engine` first
    /// and falling back across all four adapters (WebKit, Firefox, Chrome, Native).
    pub fn from_active_session(
        session: &'a mut Session,
        preferred_engine: EngineKind,
    ) -> Option<Self> {
        let pick = match preferred_engine {
            EngineKind::Webkit
                if session
                    .active_webkit_tab
                    .is_some_and(|id| session.webkit_tabs.contains_key(&id)) =>
            {
                Some(EngineKind::Webkit)
            }
            EngineKind::Firefox
                if session
                    .active_firefox_tab
                    .is_some_and(|id| session.firefox_tabs.contains_key(&id)) =>
            {
                Some(EngineKind::Firefox)
            }
            EngineKind::Chrome
                if session
                    .active_chrome_tab
                    .is_some_and(|id| session.chrome_tabs.contains_key(&id)) =>
            {
                Some(EngineKind::Chrome)
            }
            EngineKind::Native
                if session
                    .active_tab
                    .is_some_and(|id| session.tabs.contains_key(&id)) =>
            {
                Some(EngineKind::Native)
            }
            _ => {
                if session
                    .active_webkit_tab
                    .is_some_and(|id| session.webkit_tabs.contains_key(&id))
                {
                    Some(EngineKind::Webkit)
                } else if session
                    .active_firefox_tab
                    .is_some_and(|id| session.firefox_tabs.contains_key(&id))
                {
                    Some(EngineKind::Firefox)
                } else if session
                    .active_chrome_tab
                    .is_some_and(|id| session.chrome_tabs.contains_key(&id))
                {
                    Some(EngineKind::Chrome)
                } else if session
                    .active_tab
                    .is_some_and(|id| session.tabs.contains_key(&id))
                {
                    Some(EngineKind::Native)
                } else {
                    None
                }
            }
        }?;
        Self::from_session(session, pick).ok()
    }

    pub fn set_tab_attached_by_id(
        session: &mut Session,
        engine: EngineKind,
        tab_id: u64,
        attached: bool,
    ) -> Result<String, ActionDiagnostic> {
        let verb = if attached { "attached" } else { "detached" };
        match engine {
            EngineKind::Chrome => match session.chrome_tabs.get_mut(&tab_id) {
                Some(t) => {
                    t.attached = attached;
                    Ok(format!("{verb} viewport for Chrome tab {tab_id}"))
                }
                None => Err(diag(
                    DiagnosticCode::Detached,
                    format!("Chrome tab {tab_id} not found"),
                )),
            },
            EngineKind::Firefox => match session.firefox_tabs.get_mut(&tab_id) {
                Some(t) => {
                    t.attached = attached;
                    Ok(format!("{verb} viewport for Firefox tab {tab_id}"))
                }
                None => Err(diag(
                    DiagnosticCode::Detached,
                    format!("Firefox tab {tab_id} not found"),
                )),
            },
            EngineKind::Webkit => match session.webkit_tabs.get_mut(&tab_id) {
                Some(t) => {
                    t.attached = attached;
                    Ok(format!("{verb} WebKit tab {tab_id}"))
                }
                None => Err(diag(
                    DiagnosticCode::Detached,
                    format!("WebKit tab {tab_id} not found"),
                )),
            },
            EngineKind::Native | EngineKind::Auto => match session.tabs.get_mut(&tab_id) {
                Some(t) => {
                    t.attached = attached;
                    if attached {
                        Ok(format!("attached chromeless viewport to tab {tab_id}"))
                    } else {
                        Ok(format!(
                            "detached viewport from tab {tab_id} (running headless)"
                        ))
                    }
                }
                None => Err(diag(
                    DiagnosticCode::Detached,
                    format!("tab {tab_id} not found"),
                )),
            },
        }
    }

    pub fn engine_kind(&self) -> EngineKind {
        match self {
            Self::Native(_) => EngineKind::Native,
            Self::Chrome(_) => EngineKind::Chrome,
            Self::Firefox(_) => EngineKind::Firefox,
            Self::WebKit(_) => EngineKind::Webkit,
        }
    }

    pub fn engine_name(&self) -> &'static str {
        match self {
            Self::Native(_) => "native",
            Self::Chrome(_) => "chrome",
            Self::Firefox(_) => "firefox",
            Self::WebKit(_) => "webkit",
        }
    }

    pub fn url(&self) -> String {
        match self {
            Self::Native(t) => t.doc.borrow().url().to_string(),
            Self::Chrome(t) => t.url().to_string(),
            Self::Firefox(t) => t.url().to_string(),
            Self::WebKit(t) => t.url().to_string(),
        }
    }

    pub fn generation(&self) -> u64 {
        match self {
            Self::Native(t) => t.doc.borrow().generation(),
            Self::Chrome(t) => t.generation(),
            Self::Firefox(t) => t.generation(),
            Self::WebKit(t) => t.generation(),
        }
    }

    pub fn tab_id(&self) -> u64 {
        match self {
            Self::Native(t) => t.id,
            Self::Chrome(t) => t.id,
            Self::Firefox(t) => t.id,
            Self::WebKit(t) => t.id,
        }
    }

    pub fn attached(&self) -> bool {
        match self {
            Self::Native(t) => t.attached,
            Self::Chrome(t) => t.attached,
            Self::Firefox(t) => t.attached,
            Self::WebKit(t) => t.attached,
        }
    }

    pub fn snapshot(&self) -> PageSnapshot {
        match self {
            Self::Native(t) => to_page_snapshot(&t.doc.borrow()),
            Self::Chrome(t) => t.snapshot().clone(),
            Self::Firefox(t) => t.snapshot().clone(),
            Self::WebKit(t) => t.snapshot().clone(),
        }
    }

    pub fn graph(&self) -> &SemanticGraph {
        match self {
            Self::Native(t) => &t.graph,
            Self::Chrome(t) => t.graph(),
            Self::Firefox(t) => t.graph(),
            Self::WebKit(t) => t.graph(),
        }
    }

    pub async fn refresh_snapshot(&mut self, sem_opts: SemanticOptions) {
        match self {
            Self::Native(t) => t.refresh_graph_with_options(sem_opts),
            Self::Chrome(t) => {
                let _ = t.refresh_snapshot(sem_opts).await;
            }
            Self::Firefox(t) => {
                let _ = t.refresh_snapshot(sem_opts).await;
            }
            Self::WebKit(t) => {
                let _ = t.refresh_snapshot(sem_opts).await;
            }
        }
    }

    pub fn drain_tick(&mut self) {
        if let Self::Native(t) = self {
            t.js.drain(32);
        }
    }

    pub async fn settle(&mut self, timeout: Duration) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Native(t) => t.settle(timeout).await,
            Self::Chrome(t) => t.settle(timeout).await,
            Self::Firefox(t) => t.settle(timeout).await,
            Self::WebKit(t) => t.settle(timeout).await,
        }
    }

    pub async fn eval_js(
        &mut self,
        expression: &str,
        frame: Option<u64>,
        settle_timeout: Duration,
    ) -> Result<String, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                if let Some(fid) = frame
                    && fid > 0
                {
                    return Err(diag(
                        DiagnosticCode::Detached,
                        format!("frame {fid} not found in native engine"),
                    ));
                }
                let out = t
                    .js
                    .eval(expression)
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let _ = t.settle(settle_timeout).await;
                t.refresh_graph();
                Ok(out)
            }
            Self::Chrome(t) => match frame {
                Some(fid) if fid > 0 => t
                    .eval_in_frame(fid, expression)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
                _ => t
                    .eval(expression)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            },
            Self::Firefox(t) => match frame {
                Some(fid) if fid > 0 => t
                    .eval_in_frame(fid, expression)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
                _ => t
                    .eval(expression)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            },
            Self::WebKit(t) => t
                .eval(expression)
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn navigate_history(
        &mut self,
        delta: i8,
        net: &NetClient,
        init_scripts: &[String],
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<RegionMap, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                let target_idx = if delta < 0 {
                    if t.history_idx == 0 {
                        return Err(diag(DiagnosticCode::Detached, "no previous history entry"));
                    }
                    t.history_idx - 1
                } else if delta > 0 {
                    if t.history_idx + 1 >= t.history.len() {
                        return Err(diag(DiagnosticCode::Detached, "no forward history entry"));
                    }
                    t.history_idx + 1
                } else {
                    t.history_idx
                };
                let url = t.history[target_idx].clone();
                let resp = net
                    .get(&url)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, format!("fetch failed: {e}")))?;
                let local_s = t.js.local_storage_snapshot();
                let sess_s = t.js.session_storage_snapshot();
                let doc = Rc::new(RefCell::new(SimDocument::from_html_with_dpr(
                    &resp.text(),
                    &resp.final_url,
                    t.profile.viewport.0,
                    t.profile.viewport.1,
                    t.profile.dpr,
                    Some(t.profile.ua_css),
                )));
                let mut js = QuickJsEngine::new(Rc::clone(&doc), net.clone())
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                for (k, v) in local_s {
                    js.set_local_storage(k, v);
                }
                for (k, v) in sess_s {
                    js.set_session_storage(k, v);
                }
                let _ = js.eval(&t.profile.bootstrap_js());
                for script in init_scripts {
                    let _ = js.eval(script);
                }
                js.run_inline_scripts();
                let graph = SemanticGraph::build_with_options(&doc.borrow(), sem_opts);
                t.doc = doc;
                t.js = js;
                t.graph = graph;
                t.history_idx = target_idx;
                t.apply_dialog_js();
                let _ = t.settle(settle_timeout).await;
                t.refresh_graph_with_options(sem_opts);
                Ok(t.graph.region_map())
            }
            Self::Chrome(t) => {
                let res = if delta < 0 {
                    t.back(settle_timeout, sem_opts).await
                } else if delta > 0 {
                    t.forward(settle_timeout, sem_opts).await
                } else {
                    t.reload(settle_timeout, sem_opts).await
                };
                res.map(|()| t.graph().region_map())
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))
            }
            Self::Firefox(t) => {
                let res = if delta < 0 {
                    t.back(settle_timeout, sem_opts).await
                } else if delta > 0 {
                    t.forward(settle_timeout, sem_opts).await
                } else {
                    t.reload(settle_timeout, sem_opts).await
                };
                res.map(|()| t.graph().region_map())
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))
            }
            Self::WebKit(t) => {
                let res = if delta < 0 {
                    t.back(sem_opts).await
                } else if delta > 0 {
                    t.forward(sem_opts).await
                } else {
                    t.reload(sem_opts).await
                };
                res.map(|()| t.graph().region_map())
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))
            }
        }
    }

    pub async fn set_content_in_session(
        session: &mut Session,
        engine: EngineKind,
        html: &str,
        fallback_profile: ResolvedProfile,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<RegionMap, ActionDiagnostic> {
        if matches!(engine, EngineKind::Native | EngineKind::Auto) {
            let profile = session
                .active_tab
                .and_then(|id| session.tabs.get(&id))
                .map(|t| t.profile.clone())
                .unwrap_or(fallback_profile);
            let doc = Rc::new(RefCell::new(SimDocument::from_html_with_dpr(
                html,
                "about:blank",
                profile.viewport.0,
                profile.viewport.1,
                profile.dpr,
                Some(profile.ua_css),
            )));
            let mut js = QuickJsEngine::new(Rc::clone(&doc), session.net.clone())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
            let _ = js.eval(&profile.bootstrap_js());
            for script in &session.init_scripts {
                let _ = js.eval(script);
            }
            js.run_inline_scripts();
            let graph = SemanticGraph::build_with_options(&doc.borrow(), sem_opts);
            let tid = session.active_tab.unwrap_or_else(|| session.alloc_tab_id());
            let mut tab = Tab::new(tid, doc, js, graph, false, profile);
            tab.apply_dialog_js();
            let _ = tab.settle(settle_timeout).await;
            tab.refresh_graph_with_options(sem_opts);
            let map = tab.graph.region_map();
            session.tabs.insert(tid, tab);
            session.active_tab = Some(tid);
            return Ok(map);
        }
        let mut tab = EngineTab::from_session(session, engine)?;
        match &mut tab {
            EngineTab::Chrome(t) => t
                .set_content(html, sem_opts)
                .await
                .map(|()| t.graph().region_map())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            EngineTab::Firefox(t) => t
                .set_content(html, sem_opts)
                .await
                .map(|()| t.graph().region_map())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            EngineTab::WebKit(t) => t
                .set_content(html, sem_opts)
                .await
                .map(|()| t.graph().region_map())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            EngineTab::Native(_) => unreachable!(),
        }
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> ActionDiagnostic {
    ActionDiagnostic {
        code,
        message: message.into(),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}
