//! Pure-Rust W3C WebDriver backend for real WebKit / Safari (`--engine webkit`).
//! Speaks standard W3C WebDriver HTTP JSON directly to `safaridriver` (macOS),
//! `WebKitWebDriver` (Linux/Windows), or any remote WebDriver URL (`--connect`).

pub mod launcher;
pub mod session;
pub mod transport;

pub use launcher::{WebKitLaunchOptions, WebKitProcess, find_webkit_driver};
pub use session::{WebKitCheckpoint, WebKitNetworkEntry, WebKitStorageState, WebKitTab};
pub use transport::{WebDriverClient, WebKitError};
