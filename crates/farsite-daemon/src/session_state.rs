//! Isolated multi-engine session state container (`Session`) holding per-session tabs,
//! checkpoints, network client, clipboard, downloads, trace recorder, and vault/env state.

use crate::capture::VideoRecorder;
use crate::downloads::DownloadRecord;
use crate::page_audit::MemorySnapshot;
use crate::trace::RecordedStep;
use crate::trace_bundle::TraceRecorder;
use farsite_bidi::{FirefoxCheckpoint, FirefoxTab};
use farsite_cache::RegionHashCache;
use farsite_cdp::{ChromeCheckpoint, ChromeTab};
use farsite_net::NetClient;
use farsite_semantic::A11yReport;
use farsite_webkit::{WebKitCheckpoint, WebKitTab};
use farsite_proto::EngineKind;
use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;
use tokio::sync::Mutex;

use crate::chrome_bridge::ChromeHost;
use crate::firefox_bridge::FirefoxHost;
use crate::webkit_bridge::WebKitHost;

pub struct Session {
    pub id: String,
    pub owner: Option<String>,
    pub net: NetClient,
    pub(crate) chrome_hosts: HashMap<String, Arc<Mutex<ChromeHost>>>,
    pub(crate) firefox_hosts: HashMap<String, Arc<Mutex<FirefoxHost>>>,
    pub(crate) webkit_host: Option<Arc<Mutex<WebKitHost>>>,
    pub chrome_external: Option<(String, farsite_cdp::CdpConnection)>,
    pub firefox_external: Option<(String, farsite_bidi::BidiConnection)>,
    pub webkit_external: Option<(String, farsite_webkit::WebDriverClient)>,
    pub borrowed_chrome_tabs: std::collections::HashSet<u64>,
    pub chrome_tabs: BTreeMap<u64, ChromeTab>,
    pub active_chrome_tab: Option<u64>,
    pub chrome_checkpoints: HashMap<String, ChromeCheckpoint>,
    pub firefox_tabs: BTreeMap<u64, FirefoxTab>,
    pub active_firefox_tab: Option<u64>,
    pub firefox_checkpoints: HashMap<String, FirefoxCheckpoint>,
    pub webkit_tabs: BTreeMap<u64, WebKitTab>,
    pub active_webkit_tab: Option<u64>,
    pub webkit_checkpoints: HashMap<String, WebKitCheckpoint>,
    pub popup_openers: HashMap<(u8, u64), u64>,
    next_tab_id: u64,
    pub last_active: Instant,
    pub env_vars: BTreeMap<String, String>,
    pub trace: Vec<RecordedStep>,
    pub region_cache: RegionHashCache,
    pub masked_tabs: std::collections::HashSet<u64>,
    pub clipboard: String,
    pub downloads: Vec<DownloadRecord>,
    next_download_id: u64,
    pub last_a11y: Option<A11yReport>,
    pub trace_recording: Option<TraceRecorder>,
    pub video_recorder: Option<VideoRecorder>,
    pub init_scripts: Vec<String>,
    active_frames: HashMap<u64, (u64, u64)>,
    pub coverage_active: bool,
    pub(crate) coverage_modes: (bool, bool),
    pub(crate) trace_events: crate::trace::TraceEvents,
    pub(crate) tab_emulation: HashMap<u64, farsite_proto::EmulateConfig>,
    pub(crate) tab_dialog_policy: HashMap<u64, (farsite_proto::DialogAction, Option<String>)>,
    pub(crate) tab_clock: HashMap<u64, i64>,
    pub memory_baseline: Option<MemorySnapshot>,
}

impl Session {
    pub(crate) fn new(id: String) -> Result<Self, String> {
        let net = NetClient::new().map_err(|e| format!("failed to init NetClient: {e}"))?;
        Ok(Self {
            id,
            owner: None,
            net,
            chrome_hosts: HashMap::new(),
            firefox_hosts: HashMap::new(),
            webkit_host: None,
            chrome_external: None,
            firefox_external: None,
            webkit_external: None,
            borrowed_chrome_tabs: Default::default(),
            chrome_tabs: BTreeMap::new(),
            active_chrome_tab: None,
            chrome_checkpoints: HashMap::new(),
            firefox_tabs: BTreeMap::new(),
            active_firefox_tab: None,
            firefox_checkpoints: HashMap::new(),
            webkit_tabs: BTreeMap::new(),
            active_webkit_tab: None,
            webkit_checkpoints: HashMap::new(),
            popup_openers: HashMap::new(),
            next_tab_id: 1,
            last_active: Instant::now(),
            env_vars: BTreeMap::new(),
            trace: Vec::new(),
            region_cache: RegionHashCache::new(),
            masked_tabs: Default::default(),
            clipboard: String::new(),
            downloads: Vec::new(),
            next_download_id: 1,
            last_a11y: None,
            trace_recording: None,
            video_recorder: None,
            init_scripts: Vec::new(),
            active_frames: HashMap::new(),
            coverage_active: false,
            coverage_modes: (false, false),
            trace_events: Default::default(),
            tab_emulation: HashMap::new(),
            tab_dialog_policy: HashMap::new(),
            tab_clock: HashMap::new(),
            memory_baseline: None,
        })
    }

    pub(crate) fn release_unused_hosts(&mut self) {
        self.chrome_hosts.retain(|url, _| {
            self.chrome_tabs
                .values()
                .any(|tab| tab.cdp_connection().ws_url() == url)
        });
        self.firefox_hosts.retain(|url, _| {
            self.firefox_tabs
                .values()
                .any(|tab| tab.bidi_connection().ws_url() == url)
        });
        if self.webkit_tabs.is_empty() {
            self.webkit_host = None;
            self.webkit_external = None;
        }
    }

    pub(crate) async fn prune_dead_tabs(&mut self) {
        let mut dead = Vec::new();
        for (&id, tab) in &self.chrome_tabs {
            let cdp = tab.cdp_connection();
            let result = cdp
                .send_with_timeout(
                    Some(tab.session_id()),
                    "Target.getTargetInfo",
                    serde_json::json!({}),
                    std::time::Duration::from_millis(500),
                )
                .await;
            if matches!(
                &result,
                Err(farsite_cdp::CdpError::Closed | farsite_cdp::CdpError::WebSocket(_) | farsite_cdp::CdpError::Timeout { .. })
            ) || matches!(&result, Err(farsite_cdp::CdpError::Protocol { message, .. })
                    if message.contains("Session with given id not found")
                        || message.contains("No target with given id")
                        || message.contains("Target closed")
                        || message.contains("Target crashed"))
            {
                dead.push(id);
            }
        }
        for id in dead {
            self.chrome_tabs.remove(&id);
            self.borrowed_chrome_tabs.remove(&id);
            self.masked_tabs.remove(&id);
        }
        if self
            .active_chrome_tab
            .is_some_and(|id| !self.chrome_tabs.contains_key(&id))
        {
            self.active_chrome_tab = self.chrome_tabs.keys().next_back().copied();
        }

        let mut dead = Vec::new();
        for (&id, tab) in &self.firefox_tabs {
            let result = tab
                .bidi_connection()
                .send_with_timeout(
                    "browsingContext.getTree",
                    serde_json::json!({"root": tab.context_id(), "maxDepth": 0}),
                    std::time::Duration::from_millis(500),
                )
                .await;
            if matches!(
                &result,
                Err(farsite_bidi::BidiError::Closed | farsite_bidi::BidiError::WebSocket(_) | farsite_bidi::BidiError::Timeout { .. })
            ) || matches!(&result, Err(farsite_bidi::BidiError::Protocol { error, .. })
                    if error == "no such frame" || error == "invalid session id")
                || result.is_ok_and(|tree| tree["contexts"].as_array().is_some_and(Vec::is_empty))
            {
                dead.push(id);
            }
        }
        for id in dead {
            self.firefox_tabs.remove(&id);
            self.masked_tabs.remove(&id);
        }
        if self
            .active_firefox_tab
            .is_some_and(|id| !self.firefox_tabs.contains_key(&id))
        {
            self.active_firefox_tab = self.firefox_tabs.keys().next_back().copied();
        }
        let mut dead = Vec::new();
        for (&id, tab) in &mut self.webkit_tabs {
            if !tokio::time::timeout(std::time::Duration::from_millis(500), tab.eval("location.href"))
                .await
                .is_ok_and(|result| result.is_ok()) {
                dead.push(id);
            }
        }
        for id in dead {
            self.webkit_tabs.remove(&id);
            self.masked_tabs.remove(&id);
        }
        if self.active_webkit_tab.is_some_and(|id| !self.webkit_tabs.contains_key(&id)) {
            self.active_webkit_tab = self.webkit_tabs.keys().next_back().copied();
        }
        let alive = |id: &u64| self.chrome_tabs.contains_key(id)
            || self.firefox_tabs.contains_key(id) || self.webkit_tabs.contains_key(id);
        self.tab_emulation.retain(|id, _| alive(id));
        self.tab_dialog_policy.retain(|id, _| alive(id));
        self.tab_clock.retain(|id, _| alive(id));
        self.active_frames.retain(|id, _| alive(id));
        self.release_unused_hosts();
    }

    pub(crate) fn set_tab_emulation(&mut self, tab_id: u64, cfg: &farsite_proto::EmulateConfig) {
        let effective = self.tab_emulation.entry(tab_id).or_default();
        // Emulation requests are incremental; only supplied fields replace prior values.
        let mut current = serde_json::to_value(&*effective).expect("emulation configuration");
        let patch = serde_json::to_value(cfg).expect("emulation configuration");
        if let (Some(current), Some(patch)) = (current.as_object_mut(), patch.as_object()) {
            for (key, value) in patch {
                if !value.is_null() && key != "clear_permissions" && key != "grant_permissions" {
                    current.insert(key.clone(), value.clone());
                }
            }
        }
        let mut merged: farsite_proto::EmulateConfig =
            serde_json::from_value(current).expect("emulation configuration");
        if cfg.clear_permissions {
            merged.grant_permissions.clear();
        }
        for permission in &cfg.grant_permissions {
            if !merged.grant_permissions.contains(permission) {
                merged.grant_permissions.push(permission.clone());
            }
        }
        merged.clear_permissions = false;
        *effective = merged;
    }

    pub(crate) fn set_tab_dialog_policy(
        &mut self, tab_id: u64, action: farsite_proto::DialogAction, prompt: Option<String>,
    ) {
        self.tab_dialog_policy.insert(tab_id, (action, prompt));
    }

    pub(crate) async fn apply_clock_operation(
        &mut self, engine: farsite_proto::EngineKind, op: &farsite_proto::ClockOp,
        settle_timeout: std::time::Duration,
    ) -> Result<serde_json::Value, farsite_proto::ActionDiagnostic> {
        use crate::{engine_tab::EngineTab, external_bridge::bridge_diag};
        use farsite_proto::{ClockOp, DiagnosticCode};
        let scripts = self.init_scripts.clone();
        let mut tab = EngineTab::from_session(self, engine)?;
        let id = tab.tab_id();
        let raw = tab.eval_js(&crate::js_shims::clock_js_expression(op), None, settle_timeout).await?;
        let result: serde_json::Value = serde_json::from_str(&raw)
            .map_err(|e| bridge_diag(DiagnosticCode::Detached, format!("invalid clock response: {e}")))?;
        if !matches!(op, ClockOp::Pending) {
            let frozen = result["frozen"].as_bool()
                .ok_or_else(|| bridge_diag(DiagnosticCode::Detached, "clock response omitted frozen state"))?;
            let ts = if frozen {
                Some(result["now_ms"].as_f64().ok_or_else(|| bridge_diag(
                    DiagnosticCode::Detached, "clock response omitted timestamp"))? as i64)
            } else {
                None
            };
            tab.clear_init_scripts_checked().await?;
            for script in &scripts {
                tab.add_init_script_checked(script).await?;
            }
            let expression = if let Some(ts) = ts {
                let script = format!("globalThis.__farsiteInitialClock={{frozen:true,nowMs:{ts}}};globalThis.__farsiteClock?.freeze({ts});");
                tab.add_init_script_checked(&script).await?;
                script
            } else {
                "globalThis.__farsiteClock.resume();".into()
            };
            for frame in tab.snapshot().frames {
                if frame.frame_id != 0 {
                    tab.eval_js(&expression, Some(frame.frame_id), settle_timeout).await?;
                }
            }
            if let Some(ts) = ts {
                self.tab_clock.insert(id, ts);
            } else {
                self.tab_clock.remove(&id);
            }
        }
        Ok(result)
    }

    /// Reapply an active clock to frames created since the preload was registered.
    pub(crate) async fn restore_clock_frames(
        &mut self,
        engine: farsite_proto::EngineKind,
        settle_timeout: std::time::Duration,
    ) -> Result<(), farsite_proto::ActionDiagnostic> {
        use crate::{engine_tab::EngineTab, external_bridge::bridge_diag};
        use farsite_proto::DiagnosticCode;
        let clocks = self.tab_clock.clone();
        if clocks.is_empty() {
            return Ok(());
        }
        let Ok(mut tab) = EngineTab::from_session(self, engine) else {
            return Ok(());
        };
        let Some(timestamp) = clocks.get(&tab.tab_id()) else {
            return Ok(());
        };
        let script = format!(
            "(() => {{ const clock = globalThis.__farsiteClock; if (!clock) return false; const state = JSON.parse(clock.pending()); if (!state.frozen || state.now_ms !== {timestamp}) clock.freeze({timestamp}); return true; }})()"
        );
        let frames = tab.snapshot().frames;
        for frame in std::iter::once(0).chain(frames.iter().map(|frame| frame.frame_id).filter(|id| *id != 0)) {
            if tab.eval_js(&script, Some(frame), settle_timeout).await?.trim() != "true" {
                return Err(bridge_diag(DiagnosticCode::Detached, format!("virtual clock unavailable in frame {frame}")));
            }
        }
        Ok(())
    }

    pub fn alloc_download_id(&mut self) -> u64 {
        let id = self.next_download_id;
        self.next_download_id += 1;
        id
    }

    pub fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        id
    }

    pub fn estimated_mem_bytes(&self) -> usize {
        let browser_est =
            (self.chrome_tabs.len() + self.firefox_tabs.len() + self.webkit_tabs.len())
                .saturating_mul(24 * 1024 * 1024);
        let net_mem: usize = self.net.history_body_bytes();
        browser_est + net_mem
    }

    pub fn total_tab_count(&self) -> usize {
        self.chrome_tabs.len() + self.firefox_tabs.len() + self.webkit_tabs.len()
    }

    pub fn record_popup_opener(
        &mut self,
        engine: farsite_proto::EngineKind,
        popup_tab_id: u64,
        opener_tab_id: u64,
    ) {
        self.popup_openers.insert((engine_key(engine), popup_tab_id), opener_tab_id);
    }

    pub fn has_popup_opener(
        &self,
        engine: farsite_proto::EngineKind,
        popup_tab_id: u64,
    ) -> bool {
        self.popup_openers.contains_key(&(engine_key(engine), popup_tab_id))
    }

    pub fn resolve_opener_after_close(
        &mut self,
        engine: farsite_proto::EngineKind,
        closed_tab_id: u64,
    ) -> Option<u64> {
        let key = engine_key(engine);
        let opener = self.popup_openers.remove(&(key, closed_tab_id));
        self.popup_openers.retain(|(e, _), opener_id| *e != key || *opener_id != closed_tab_id);
        let opener_exists = |id: &u64| match engine {
            farsite_proto::EngineKind::Chrome => self.chrome_tabs.contains_key(id),
            farsite_proto::EngineKind::Firefox => self.firefox_tabs.contains_key(id),
            farsite_proto::EngineKind::Webkit => self.webkit_tabs.contains_key(id),
        };
        opener.filter(|id| opener_exists(id))
    }

    pub async fn close_tab(
        &mut self,
        engine: farsite_proto::EngineKind,
        tab_id: Option<u64>,
    ) -> Result<serde_json::Value, farsite_proto::ActionDiagnostic> {
        use farsite_proto::{ActionDiagnostic, DiagnosticCode};
        let active = match engine {
            farsite_proto::EngineKind::Chrome => self.active_chrome_tab,
            farsite_proto::EngineKind::Firefox => self.active_firefox_tab,
            farsite_proto::EngineKind::Webkit => self.active_webkit_tab,
        };
        let id = tab_id.or(active).ok_or_else(|| ActionDiagnostic {
            code: DiagnosticCode::Detached,
            message: "no active tab to close".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        })?;
        if !crate::engine_tab::EngineTab::close_by_id(self, engine, id).await {
            return Err(close_missing_tab(engine, id));
        }
        let opener = self.resolve_opener_after_close(engine, id);
        let next = opener.or_else(|| {
            if active != Some(id) {
                return active;
            }
            match engine {
                farsite_proto::EngineKind::Chrome => self.chrome_tabs.keys().next_back().copied(),
                farsite_proto::EngineKind::Firefox => self.firefox_tabs.keys().next_back().copied(),
                farsite_proto::EngineKind::Webkit => self.webkit_tabs.keys().next().copied(),
            }
        });
        match engine {
            farsite_proto::EngineKind::Chrome => self.active_chrome_tab = next,
            farsite_proto::EngineKind::Firefox => self.active_firefox_tab = next,
            farsite_proto::EngineKind::Webkit => self.active_webkit_tab = next,
        }
        let remaining = match engine {
            farsite_proto::EngineKind::Chrome => self.chrome_tabs.len(),
            farsite_proto::EngineKind::Firefox => self.firefox_tabs.len(),
            farsite_proto::EngineKind::Webkit => self.webkit_tabs.len(),
        };
        Ok(serde_json::json!({ "closed_tab": id, "active_tab": next, "remaining_tabs": remaining }))
    }

    pub(crate) fn activate_tab(&mut self, engine: farsite_proto::EngineKind, id: u64) -> bool {
        match engine {
            farsite_proto::EngineKind::Chrome if self.chrome_tabs.contains_key(&id) => {
                self.active_chrome_tab = Some(id);
                true
            }
            farsite_proto::EngineKind::Firefox if self.firefox_tabs.contains_key(&id) => {
                self.active_firefox_tab = Some(id);
                true
            }
            farsite_proto::EngineKind::Webkit if self.webkit_tabs.contains_key(&id) => {
                self.active_webkit_tab = Some(id);
                true
            }
            _ => false,
        }
    }

    pub fn active_frame_for_tab(&self, tab_id: u64, doc_epoch: u64) -> Option<u64> {
        self.active_frames.get(&tab_id)
            .filter(|(epoch, _)| *epoch == doc_epoch)
            .map(|(_, frame_id)| *frame_id)
    }

    pub fn set_active_frame_for_tab(&mut self, tab_id: u64, doc_epoch: u64, frame_id: u64) {
        if frame_id == 0 {
            self.active_frames.remove(&tab_id);
        } else {
            self.active_frames.insert(tab_id, (doc_epoch, frame_id));
        }
    }

    pub fn active_frame_for_active_tab(&self) -> Option<u64> {
        if let Some(id) = self.active_chrome_tab
            && let Some(tab) = self.chrome_tabs.get(&id)
        {
            return self.active_frame_for_tab(id, tab.snapshot().doc_epoch);
        }
        if let Some(id) = self.active_firefox_tab
            && let Some(tab) = self.firefox_tabs.get(&id)
        {
            return self.active_frame_for_tab(id, tab.snapshot().doc_epoch);
        }
        self.active_webkit_tab.and_then(|id| self.webkit_tabs.get(&id)
            .and_then(|tab| self.active_frame_for_tab(id, tab.snapshot().doc_epoch)))
    }
}

fn engine_key(e: EngineKind) -> u8 {
    e as u8
}

fn close_missing_tab(engine: farsite_proto::EngineKind, id: u64) -> farsite_proto::ActionDiagnostic {
    farsite_proto::ActionDiagnostic {
        code: farsite_proto::DiagnosticCode::Detached,
        message: format!("{engine:?} tab {id} not found"),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    }
}

#[cfg(test)]
mod frame_context_tests {
    use super::*;

    #[test]
    fn frame_context_is_scoped_to_tab_and_document_epoch() {
        let mut session = Session::new("frame-test".into()).unwrap();
        session.set_active_frame_for_tab(1, 3, 8);
        assert_eq!(session.active_frame_for_tab(1, 3), Some(8));
        assert_eq!(session.active_frame_for_tab(2, 3), None);
        assert_eq!(session.active_frame_for_tab(1, 4), None);
    }
}

#[cfg(test)]
mod popup_opener_tests {
    use super::*;

    #[test]
    fn popup_opener_is_removed_when_its_tab_closes() {
        let mut session = Session::new("popup-test".into()).unwrap();
        session.record_popup_opener(farsite_proto::EngineKind::Chrome, 8, 3);
        assert_eq!(session.resolve_opener_after_close(farsite_proto::EngineKind::Chrome, 8), None);
        assert!(session.popup_openers.is_empty());
    }
}
