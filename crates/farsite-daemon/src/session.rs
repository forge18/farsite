//! Compatibility facade re-exporting [`DaemonConfig`], [`DaemonState`], [`Session`], and [`Tab`]
//! from their deepened single-responsibility modules (`daemon`, `session_state`).

pub use crate::daemon::{DaemonConfig, DaemonState};
pub use crate::session_state::Session;
