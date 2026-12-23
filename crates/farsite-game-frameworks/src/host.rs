//! Injectable host-inspection seam for window enumeration, descendant-PID resolution,
//! process liveness, and shared language-runtime inspection ([`farsite_game_runtime`]).

use farsite_game_platform::{
    NativeProcessTelemetryProvider, ProcessTelemetryProvider, WindowInfo,
    find_descendant_window_for_pid, is_descendant_pid, list_windows,
};
use farsite_game_proto::GameLanguageKind;
use farsite_game_runtime::{RuntimeInspectorRegistry, RuntimeProcessInfo};

/// Narrow seam isolating blocking OS window/process/runtime probes from [`crate::FrameworkAdapter`].
pub trait HostInspector: Send + Sync {
    fn list_windows(&self) -> Vec<WindowInfo>;
    fn find_descendant_window(&self, root_pid: u32) -> Option<WindowInfo>;
    fn is_descendant_pid(&self, root_pid: u32, candidate_pid: u32) -> bool;
    fn is_process_alive(&self, pid: u32) -> bool;
    fn launch_env(&self, language: GameLanguageKind) -> &'static [(&'static str, &'static str)];
    fn inspect_runtime(
        &self,
        pid: u32,
        language: GameLanguageKind,
    ) -> Option<RuntimeProcessInfo>;
    fn discover_runtimes(&self, language: GameLanguageKind) -> Vec<RuntimeProcessInfo>;
}

/// Default production host inspector backed by `farsite-game-platform` and `farsite-game-runtime`.
#[derive(Clone)]
pub struct OsHostInspector {
    runtime: RuntimeInspectorRegistry,
}

impl Default for OsHostInspector {
    fn default() -> Self {
        Self::new()
    }
}

impl OsHostInspector {
    pub fn new() -> Self {
        Self {
            runtime: RuntimeInspectorRegistry::default_native(),
        }
    }

    pub fn with_runtime_registry(runtime: RuntimeInspectorRegistry) -> Self {
        Self { runtime }
    }
}

impl HostInspector for OsHostInspector {
    fn list_windows(&self) -> Vec<WindowInfo> {
        list_windows()
    }

    fn find_descendant_window(&self, root_pid: u32) -> Option<WindowInfo> {
        find_descendant_window_for_pid(root_pid)
    }

    fn is_descendant_pid(&self, root_pid: u32, candidate_pid: u32) -> bool {
        is_descendant_pid(root_pid, candidate_pid)
    }

    fn is_process_alive(&self, pid: u32) -> bool {
        NativeProcessTelemetryProvider::new().is_process_alive(pid)
    }

    fn launch_env(&self, language: GameLanguageKind) -> &'static [(&'static str, &'static str)] {
        self.runtime.launch_env(language)
    }

    fn inspect_runtime(
        &self,
        pid: u32,
        language: GameLanguageKind,
    ) -> Option<RuntimeProcessInfo> {
        self.runtime.inspect_pid(pid, Some(language))
    }

    fn discover_runtimes(&self, language: GameLanguageKind) -> Vec<RuntimeProcessInfo> {
        self.runtime.discover(Some(language))
    }
}
