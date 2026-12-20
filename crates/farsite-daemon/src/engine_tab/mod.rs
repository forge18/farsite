//! Async browser adapter seam (`EngineTab`).
//! Unifies primitive operations across Chrome (`ChromeTab`), Firefox (`FirefoxTab`),
//! and WebKit (`WebKitTab`) so high-level daemon orchestration lives once in `dispatch`.

mod capture;
mod interact;
mod net;
mod storage;

pub(crate) use self::net::{
    http_curl_for_request, http_har_json, http_network_history_json, http_network_inspect,
    http_response_body,
};

use crate::session_state::Session;
use farsite_bidi::{BidiConnection, FirefoxTab};
use farsite_cdp::{CdpConnection, ChromeTab};
use farsite_paint::RenderedFrame;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, EmulateConfig, EngineKind, PageSnapshot, Rect, RegionMap, SemanticDiff,
};
use farsite_semantic::{SemanticGraph, SemanticOptions};
use farsite_webkit::WebKitTab;
use std::time::Duration;

/// Popup handle surfaced by [`EngineTab::act`] so [`crate::dispatch`] can open it uniformly.
pub enum PopupTarget {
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
    WebKit {
        source_tab_id: u64,
        proxy_id: String,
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

/// Mutable handle to the active tab across any of the three browser adapters.
pub enum EngineTab<'a> {
    Chrome(&'a mut ChromeTab),
    Firefox(&'a mut FirefoxTab),
    WebKit(&'a mut WebKitTab),
}

impl<'a> EngineTab<'a> {
    pub fn from_session(
        session: &'a mut Session,
        engine: EngineKind,
    ) -> Result<Self, ActionDiagnostic> {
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
                    .ok_or_else(|| {
                        diag(
                            DiagnosticCode::Detached,
                            format!("Chrome tab {tid} not found"),
                        )
                    })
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
                    .ok_or_else(|| {
                        diag(
                            DiagnosticCode::Detached,
                            format!("Firefox tab {tid} not found"),
                        )
                    })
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
                    .ok_or_else(|| {
                        diag(
                            DiagnosticCode::Detached,
                            format!("WebKit tab {tid} not found"),
                        )
                    })
            }
        }
    }

    /// Resolve whichever tab is currently active in `session`, honoring `preferred_engine` first
    /// and falling back across all three adapters (WebKit, Firefox, Chrome).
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
        }
    }

    pub fn engine_kind(&self) -> EngineKind {
        match self {
            Self::Chrome(_) => EngineKind::Chrome,
            Self::Firefox(_) => EngineKind::Firefox,
            Self::WebKit(_) => EngineKind::Webkit,
        }
    }

    pub fn engine_name(&self) -> &'static str {
        match self {
            Self::Chrome(_) => "chrome",
            Self::Firefox(_) => "firefox",
            Self::WebKit(_) => "webkit",
        }
    }

    /// Classify requested fields according to the active adapter's implementation.
    /// JS overrides affect observable page APIs; they do not emulate the rendering
    /// engine, CPU or network transport.
    pub fn emulation_status(&self, cfg: &EmulateConfig) -> serde_json::Value {
        let inspector = matches!(self, Self::WebKit(t) if t.client().base_url().starts_with("inspector-pipe://"));
        Self::emulation_status_for(self.engine_kind(), inspector, cfg)
    }

    fn emulation_status_for(
        engine: EngineKind,
        inspector: bool,
        cfg: &EmulateConfig,
    ) -> serde_json::Value {
        let (native, shimmed): (&[&str], &[&str]) = match engine {
            EngineKind::Chrome => (
                &["viewport", "dpr", "is_mobile", "has_touch", "user_agent", "locale",
                  "timezone", "geolocation", "offline", "landscape", "color_scheme",
                  "reduced_motion", "throttle", "grant_permissions", "clear_permissions",
                  "prefers_contrast", "forced_colors", "media", "cpu_throttle"],
                &[],
            ),
            EngineKind::Firefox => (
                &["viewport", "dpr", "landscape", "user_agent", "locale", "timezone",
                  "geolocation", "offline", "throttle", "grant_permissions", "clear_permissions"],
                &["is_mobile", "has_touch", "color_scheme", "reduced_motion",
                  "prefers_contrast", "forced_colors", "media"],
            ),
            EngineKind::Webkit if inspector => (
                &["viewport", "dpr", "is_mobile", "has_touch", "user_agent", "locale",
                  "timezone", "geolocation", "offline", "landscape", "color_scheme",
                  "reduced_motion", "grant_permissions", "clear_permissions", "media"],
                &[],
            ),
            EngineKind::Webkit => (
                &["viewport"],
                &["is_mobile", "has_touch", "offline", "color_scheme", "reduced_motion",
                  "prefers_contrast", "forced_colors", "media", "grant_permissions",
                  "clear_permissions"],
            ),
        };
        let mut applied = Vec::new();
        let mut js_shimmed = Vec::new();
        let mut unsupported = Vec::new();
        let fields = serde_json::to_value(cfg).expect("emulation serializes");
        if let Some(fields) = fields.as_object() {
            for (name, value) in fields {
                if value.is_null() || (name == "clear_permissions" && value == false) {
                    continue;
                }
                if native.contains(&name.as_str()) {
                    applied.push(name);
                } else if shimmed.contains(&name.as_str()) {
                    js_shimmed.push(name);
                } else {
                    unsupported.push(name);
                }
            }
        }
        serde_json::json!({
            "emulated": !applied.is_empty() || !js_shimmed.is_empty(),
            "engine": engine,
            "applied": applied,
            "js_shimmed": js_shimmed,
            "unsupported": unsupported,
        })
    }

    pub fn url(&self) -> String {
        match self {
            Self::Chrome(t) => t.url().to_string(),
            Self::Firefox(t) => t.url().to_string(),
            Self::WebKit(t) => t.url().to_string(),
        }
    }

    pub fn generation(&self) -> u64 {
        match self {
            Self::Chrome(t) => t.generation(),
            Self::Firefox(t) => t.generation(),
            Self::WebKit(t) => t.generation(),
        }
    }

    pub fn tab_id(&self) -> u64 {
        match self {
            Self::Chrome(t) => t.id,
            Self::Firefox(t) => t.id,
            Self::WebKit(t) => t.id,
        }
    }

    pub fn attached(&self) -> bool {
        match self {
            Self::Chrome(t) => t.attached,
            Self::Firefox(t) => t.attached,
            Self::WebKit(t) => t.attached,
        }
    }

    pub fn snapshot(&self) -> PageSnapshot {
        match self {
            Self::Chrome(t) => t.snapshot().clone(),
            Self::Firefox(t) => t.snapshot().clone(),
            Self::WebKit(t) => t.snapshot().clone(),
        }
    }

    pub fn graph(&self) -> &SemanticGraph {
        match self {
            Self::Chrome(t) => t.graph(),
            Self::Firefox(t) => t.graph(),
            Self::WebKit(t) => t.graph(),
        }
    }

    pub async fn refresh_snapshot(&mut self, sem_opts: SemanticOptions) {
        let _ = self.refresh_snapshot_checked(sem_opts).await;
    }

    pub async fn refresh_snapshot_if_changed(
        &mut self,
        sem_opts: SemanticOptions,
    ) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .refresh_snapshot_if_changed(sem_opts)
                .await
                .map(|_| ())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            _ => self.refresh_snapshot_checked(sem_opts).await,
        }
    }

    pub async fn refresh_snapshot_checked(
        &mut self,
        sem_opts: SemanticOptions,
    ) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .refresh_snapshot(sem_opts)
                .await
                .map(|_| ())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .refresh_snapshot(sem_opts)
                .await
                .map(|_| ())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .refresh_snapshot(sem_opts)
                .await
                .map(|_| ())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn settle(&mut self, timeout: Duration) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t.settle(timeout).await,
            Self::Firefox(t) => t.settle(timeout).await,
            Self::WebKit(t) => t.settle(timeout).await,
        }
    }

    pub async fn eval_js(
        &mut self,
        expression: &str,
        frame: Option<u64>,
        _settle_timeout: Duration,
    ) -> Result<String, ActionDiagnostic> {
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
            Self::WebKit(t) => match frame {
                Some(fid) if fid > 0 => t.eval_in_frame(fid, expression).await,
                _ => t.eval(expression).await,
            }.map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn navigate_to(
        &mut self,
        url: &str,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<RegionMap, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .navigate(url, settle_timeout, sem_opts)
                .await
                .map(|()| t.graph().region_map())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .navigate(url, settle_timeout, sem_opts)
                .await
                .map(|()| t.graph().region_map())
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => {
                t.navigate_to(url, sem_opts)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                Ok(t.graph().region_map())
            }
        }
    }

    pub async fn navigate_history(
        &mut self,
        delta: i8,
        settle_timeout: Duration,
        sem_opts: SemanticOptions,
    ) -> Result<RegionMap, ActionDiagnostic> {
        match self {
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
        sem_opts: SemanticOptions,
    ) -> Result<RegionMap, ActionDiagnostic> {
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


#[cfg(test)]
mod emulation_tests {
    //! Capability reports must not claim actual CPU or CSS emulation for JS-only overrides.
    use super::*;

    #[test]
    fn emulation_status_reports_native_shimmed_and_unsupported_fields() {
        let cfg = EmulateConfig {
            viewport: Some((800, 600)),
            color_scheme: Some("dark".into()),
            cpu_throttle: Some(4.0),
            ..Default::default()
        };
        let firefox = EngineTab::emulation_status_for(EngineKind::Firefox, false, &cfg);
        assert_eq!(firefox["applied"], serde_json::json!(["viewport"]));
        assert_eq!(firefox["js_shimmed"], serde_json::json!(["color_scheme"]));
        assert_eq!(firefox["unsupported"], serde_json::json!(["cpu_throttle"]));
        let webkit = EngineTab::emulation_status_for(EngineKind::Webkit, true, &cfg);
        assert_eq!(webkit["applied"].as_array().unwrap().len(), 2);
        assert!(webkit["applied"].as_array().unwrap().contains(&serde_json::json!("viewport")));
        assert_eq!(webkit["unsupported"], serde_json::json!(["cpu_throttle"]));
        let chrome = EngineTab::emulation_status_for(EngineKind::Chrome, false, &cfg);
        assert_eq!(chrome["unsupported"], serde_json::json!([]));
        assert_eq!(chrome["applied"].as_array().unwrap().len(), 3);
        assert!(chrome["applied"].as_array().unwrap().contains(&serde_json::json!("cpu_throttle")));
    }
}
