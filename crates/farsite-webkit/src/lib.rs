//! Pure-Rust WebKit inspector-pipe backend with an explicit W3C WebDriver fallback.

#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "Windows uses the explicitly selected WebDriver fallback"
    )
)]
mod inspector;
pub mod launcher;
#[cfg_attr(
    not(unix),
    allow(
        dead_code,
        reason = "Windows uses the explicitly selected WebDriver fallback"
    )
)]
mod pipe;
pub mod session;
pub mod transport;

pub use launcher::{
    WebKitLaunchOptions, WebKitProcess, clean_webkit_cache, find_webkit_binary, find_webkit_driver,
    install_webkit_binary, update_webkit_binary,
};
pub use session::{WebKitCheckpoint, WebKitNetworkEntry, WebKitStorageState, WebKitTab};
pub use transport::{WebDriverClient, WebKitError};
