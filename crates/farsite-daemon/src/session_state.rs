//! Isolated multi-engine session state container (`Session`) holding per-session tabs,
//! checkpoints, network client, clipboard, downloads, trace recorder, and vault/env state.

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
use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

pub struct Session {
    pub id: String,
    pub net: NetClient,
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
    pub init_scripts: Vec<String>,
    pub active_frame: Option<u64>,
    pub coverage_active: bool,
    pub memory_baseline: Option<MemorySnapshot>,
}

impl Session {
    pub(crate) fn new(id: String) -> Result<Self, String> {
        let net = NetClient::new().map_err(|e| format!("failed to init NetClient: {e}"))?;
        Ok(Self {
            id,
            net,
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
            init_scripts: Vec::new(),
            active_frame: None,
            coverage_active: false,
            memory_baseline: None,
        })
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
        let browser_est = (self.chrome_tabs.len() + self.firefox_tabs.len() + self.webkit_tabs.len())
            .saturating_mul(24 * 1024 * 1024);
        let net_mem: usize = self.net.history_body_bytes();
        browser_est + net_mem
    }

    pub fn total_tab_count(&self) -> usize {
        self.chrome_tabs.len() + self.firefox_tabs.len() + self.webkit_tabs.len()
    }

}
