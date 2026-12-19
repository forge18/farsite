//! Multi-session local daemon, settling engine, composite widgets, guardrails,
//! checkpoints/forking, trace replay, and IPC server for farsite.

pub mod api_tools;
pub mod assertions;
pub mod capture;
pub mod checkpoint;
pub mod chrome_bridge;
pub mod crawl;
pub mod crypto;
pub mod daemon;
pub mod dispatch;
pub mod downloads;
pub mod engine_tab;
pub mod external_bridge;
pub mod firefox_bridge;
pub mod guardrails;
pub mod har;
pub mod ipc;
pub mod js_shims;
pub mod listen;
pub mod middleware;
pub mod native_bridge;
pub mod native_tab;
pub mod page_audit;
pub mod profiles;
pub mod resources;
pub mod session;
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
