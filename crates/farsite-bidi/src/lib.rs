//! Native Rust W3C WebDriver BiDi backend for real Firefox/Gecko with shared preload
//! observation, multi-frame `PageSnapshot` stitching, and full Playwright Firefox parity.

pub mod install;
pub mod launcher;
pub mod session;
pub mod snapshot;
pub mod transport;

pub use install::{
    InstalledFirefox, clean_firefox_cache, ensure_firefox, find_installed_firefox,
    firefox_cache_root, resolve_firefox_download, update_firefox,
};
pub use launcher::{FirefoxLaunchOptions, FirefoxProcess, find_firefox_binary};
pub use session::{BidiNetworkEntry, FirefoxCheckpoint, FirefoxStorageState, FirefoxTab};
pub use snapshot::{BidiFrameRef, collect_bidi_snapshot, install_preload_script};
pub use transport::{BidiConnection, BidiError, BidiEvent};
