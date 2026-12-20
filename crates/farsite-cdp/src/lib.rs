//! Native Rust Chrome DevTools Protocol (CDP) backend for real Chrome/Chromium
//! with built-in stealth, isolated execution worlds, OOPIF + closed Shadow DOM stitching,
//! and unified `PageSnapshot` IR emission.

pub mod install;
pub mod launcher;
pub mod session;
pub mod snapshot;
pub mod transport;

pub use install::{
    InstalledChrome, chrome_cache_root, chrome_headless_shell_cache_root, clean_chrome_cache,
    ensure_chrome, find_installed_chrome, find_installed_chrome_headless_shell, update_chrome,
};
pub use launcher::{
    CdpTargetInfo, ChromeLaunchOptions, ChromeProcess, acquire_profile_lock, connect_cdp_endpoint,
    find_chrome_binary, find_chrome_headless_shell_binary, list_cdp_targets,
    list_cdp_targets_via_cdp,
};
pub use session::{
    CdpDownload, CdpNetworkEntry, CdpWorker, ChromeCheckpoint, ChromeStorageState, ChromeTab,
    KeyDispatchMode, redact_headers,
};
pub use snapshot::{ChildFrameSession, FRAME_ID_STRIDE, PRELOAD_SCRIPT, split_frame_node_id};
pub use transport::{CdpConnection, CdpError, CdpEvent};
