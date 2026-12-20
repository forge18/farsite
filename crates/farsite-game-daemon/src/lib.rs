//! Local daemon for `farsite-game` managing sessions, adapter composition,
//! command dispatch, bookend state diffs, racing waits, assertions, and local IPC.

pub mod dispatch;
pub mod ipc;
pub mod providers;
pub mod registry;
pub mod session;

pub use dispatch::GameDaemonState;
pub use ipc::{GameDaemonServer, GameWireRequest};
pub use providers::CoreProviders;
pub use registry::{
    AdapterFactory, AdapterRegistry, EngineFactory, infer_engine_for_path, infer_engine_for_target,
};
pub use session::GameSession;

use farsite_core::{app_cache_dir, normalize_os_path};
use std::path::PathBuf;

pub fn default_game_socket_path() -> PathBuf {
    if let Ok(path) = std::env::var("FARSITE_GAME_SOCKET") {
        return normalize_os_path(&path);
    }
    app_cache_dir("farsite-game")
        .join("run")
        .join("farsite-game-daemon.sock")
}
