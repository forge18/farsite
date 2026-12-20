//! Multi-session local daemon, settling engine, composite widgets, guardrails,
//! checkpoints/forking, trace replay, and IPC server for farsite.
#![allow(
    clippy::result_large_err,
    reason = "Preserve the shared ActionDiagnostic API with three fully qualified refs."
)]

pub mod api_tools;
pub mod assertions;
pub mod capture;
pub mod cassette;
pub mod chrome_bridge;
pub mod crawl;
pub mod crypto;
pub mod daemon;
pub mod daemon_log;
pub mod dispatch;
pub mod doctor;
pub mod downloads;
pub mod engine_tab;
pub mod export;
pub mod external_bridge;
pub mod firefox_bridge;
pub mod guardrails;
pub mod handoff;
pub mod har;
pub mod ipc;
pub mod js_shims;
pub mod listen;
pub mod middleware;
pub mod mtls_proxy;
pub mod page_audit;
pub mod profiles;
pub mod recipes;
pub mod redact;
pub mod resources;
pub mod session_state;
pub mod speech;
pub mod trace;
pub mod trace_bundle;
pub mod vault;
pub mod wait;
pub mod webkit_bridge;
pub mod widgets;

pub use engine_tab::EngineTab;
pub use ipc::{DaemonServer, default_socket_path};
pub use profiles::ResolvedProfile;
pub use daemon::{DaemonConfig, DaemonState};
pub use session_state::Session;
