//! Shared, zero-injection language-runtime inspection services for `farsite-game`.
//!
//! Reusable across framework adapters (`farsite-game-frameworks`), engine adapters
//! (`Godot` .NET, `Unity`, JVM engines), and daemon diagnostics (`farsite-game-daemon`).
//!
//! Built-in runtime inspectors:
//! - `.NET Diagnostics IPC` (`DOTNET_IPC_V1`) for C# / .NET CoreCLR processes
//! - HotSpot JVM `hsperfdata` v2 read-only shared performance counters for Java / JVM processes
//! - Go `.go.buildinfo` binary metadata inspection for Go processes
//! - Official zero-injection launch environment defaults per [`GameLanguageKind`]

pub mod cdp;
pub mod dotnet;
pub mod go_buildinfo;
pub mod jvm;
pub mod launch_env;
pub mod project_detection;

pub use cdp::{
    CdpSession, CdpTargetUrl, build_dom_action_js, discover_cdp_ws_url, dispatch_cdp_input,
    find_chromium_binary, parse_devtools_ws_line, parse_loopback_cdp_target, read_devtools_ws_url,
    validate_loopback_http_url,
};
pub use dotnet::{DotnetProcessInfo, DotnetRuntimeInspector, discover_dotnet_processes, query_dotnet_process};
pub use go_buildinfo::{GoBuildInfo, GoRuntimeInspector, inspect_go_binary, inspect_go_pid};
pub use jvm::{JvmProcessInfo, JvmRuntimeInspector, discover_jvm_processes, query_jvm_process};
pub use launch_env::launch_env_for_language;
pub use project_detection::{
    ProjectDetection, detect_project, infer_engine_for_path, resolve_input_path,
};

use farsite_game_proto::GameLanguageKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

pub(crate) const MAX_RUNTIME_STRING_CHARS: usize = 512;

/// Uniform runtime-level process metadata returned by any zero-injection [`RuntimeInspector`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeProcessInfo {
    /// Short runtime identifier (`"dotnet"`, `"jvm"`, `"go"`).
    pub runtime: String,
    pub pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command_line: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub os: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub details: BTreeMap<String, Value>,
}

/// Pluggable zero-injection inspector for a specific language runtime.
pub trait RuntimeInspector: Send + Sync {
    /// Short runtime identifier (`"dotnet"`, `"jvm"`, `"go"`).
    fn id(&self) -> &'static str;

    /// Whether this inspector applies to the given [`GameLanguageKind`].
    fn supports_language(&self, language: GameLanguageKind) -> bool;

    /// Inspect a running process by PID without injecting code.
    fn inspect_pid(&self, pid: u32) -> Option<RuntimeProcessInfo>;

    /// Discover live local processes advertising this runtime's diagnostic interface.
    fn discover(&self) -> Vec<RuntimeProcessInfo> {
        Vec::new()
    }
}

/// Registry composing zero-injection [`RuntimeInspector`] services across adapters.
#[derive(Clone, Default)]
pub struct RuntimeInspectorRegistry {
    inspectors: Vec<Arc<dyn RuntimeInspector>>,
}

impl RuntimeInspectorRegistry {
    /// Construct the default zero-injection runtime registry (`.NET`, JVM, Go).
    pub fn default_native() -> Self {
        Self {
            inspectors: vec![
                Arc::new(DotnetRuntimeInspector),
                Arc::new(JvmRuntimeInspector),
                Arc::new(GoRuntimeInspector),
            ],
        }
    }

    /// Construct a custom registry from explicit inspector implementations.
    pub fn with_inspectors(inspectors: Vec<Arc<dyn RuntimeInspector>>) -> Self {
        Self { inspectors }
    }

    /// Official zero-injection launch environment variables for `language`.
    pub fn launch_env(&self, language: GameLanguageKind) -> &'static [(&'static str, &'static str)] {
        launch_env_for_language(language)
    }

    /// Whether any registered inspector supports `language`.
    pub fn has_inspector_for(&self, language: GameLanguageKind) -> bool {
        self.inspectors
            .iter()
            .any(|insp| insp.supports_language(language))
    }

    /// Inspect a live process by PID, scoped to `language_hint` when known or probing all
    /// registered runtimes when `None`.
    pub fn inspect_pid(
        &self,
        pid: u32,
        language_hint: Option<GameLanguageKind>,
    ) -> Option<RuntimeProcessInfo> {
        if pid == 0 {
            return None;
        }
        for inspector in &self.inspectors {
            if let Some(lang) = language_hint
                && !inspector.supports_language(lang)
            {
                continue;
            }
            if let Some(info) = inspector.inspect_pid(pid) {
                return Some(info);
            }
        }
        None
    }

    /// Discover live local runtime processes, optionally filtered by `language_hint`.
    pub fn discover(&self, language_hint: Option<GameLanguageKind>) -> Vec<RuntimeProcessInfo> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for inspector in &self.inspectors {
            if let Some(lang) = language_hint
                && !inspector.supports_language(lang)
            {
                continue;
            }
            for info in inspector.discover() {
                if seen.insert((info.runtime.clone(), info.pid)) {
                    out.push(info);
                }
            }
        }
        out
    }
}

/// Strip control characters (NUL, CR, LF, ANSI escapes) and cap length to prevent log/terminal
/// injection or unbounded allocations from untrusted runtime metadata.
pub(crate) fn sanitize_runtime_string(raw: &str, max_chars: usize) -> String {
    raw.trim_end_matches('\0')
        .chars()
        .filter(|c| !c.is_control())
        .take(max_chars)
        .collect()
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn current_euid() -> u32 {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    // SAFETY: `geteuid()` is thread-safe, takes no arguments, and cannot fail.
    unsafe { geteuid() }
}

#[cfg(unix)]
#[allow(unsafe_code)]
pub(crate) fn is_unix_pid_alive(pid: u32) -> bool {
    let Ok(raw_pid) = i32::try_from(pid) else {
        return false;
    };
    if raw_pid <= 0 {
        return false;
    }
    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    // SAFETY: Signal 0 checks existence/permission without delivering a signal.
    unsafe { kill(raw_pid, 0) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StubInspector {
        id: &'static str,
        lang: GameLanguageKind,
        info: RuntimeProcessInfo,
    }

    impl RuntimeInspector for StubInspector {
        fn id(&self) -> &'static str {
            self.id
        }
        fn supports_language(&self, language: GameLanguageKind) -> bool {
            language == self.lang
        }
        fn inspect_pid(&self, pid: u32) -> Option<RuntimeProcessInfo> {
            (pid == self.info.pid).then(|| self.info.clone())
        }
        fn discover(&self) -> Vec<RuntimeProcessInfo> {
            vec![self.info.clone()]
        }
    }

    fn stub_info(runtime: &str, pid: u32, ver: &str, ep: &str) -> RuntimeProcessInfo {
        RuntimeProcessInfo {
            runtime: runtime.into(),
            pid,
            runtime_version: Some(ver.into()),
            entrypoint: Some(ep.into()),
            command_line: None,
            os: None,
            arch: None,
            details: BTreeMap::new(),
        }
    }

    #[test]
    fn registry_routes_by_language_hint_and_falls_back_when_none() {
        let reg = RuntimeInspectorRegistry::with_inspectors(vec![
            Arc::new(StubInspector {
                id: "dotnet",
                lang: GameLanguageKind::Csharp,
                info: stub_info("dotnet", 1001, "10.0.5", "GameCs"),
            }),
            Arc::new(StubInspector {
                id: "jvm",
                lang: GameLanguageKind::Java,
                info: stub_info("jvm", 2002, "21.0.4", "game.jar"),
            }),
        ]);

        assert!(reg.inspect_pid(1001, Some(GameLanguageKind::Java)).is_none());
        assert_eq!(
            reg.inspect_pid(1001, Some(GameLanguageKind::Csharp))
                .unwrap()
                .entrypoint
                .as_deref(),
            Some("GameCs")
        );
        assert_eq!(reg.inspect_pid(2002, None).unwrap().runtime, "jvm");
        assert_eq!(reg.discover(Some(GameLanguageKind::Java)).len(), 1);
        assert_eq!(reg.discover(None).len(), 2);
        assert!(reg.inspect_pid(0, None).is_none());
    }

    #[test]
    fn default_native_registry_language_support_matrix() {
        let native = RuntimeInspectorRegistry::default_native();
        let supported = [
            GameLanguageKind::Csharp,
            GameLanguageKind::Java,
            GameLanguageKind::Go,
            GameLanguageKind::Haxe,
        ];
        let unsupported = [
            GameLanguageKind::C,
            GameLanguageKind::Cpp,
            GameLanguageKind::Gdscript,
            GameLanguageKind::Js,
            GameLanguageKind::Lua,
            GameLanguageKind::Odin,
            GameLanguageKind::Python,
            GameLanguageKind::Ruby,
            GameLanguageKind::Rust,
            GameLanguageKind::Ts,
            GameLanguageKind::Zig,
            GameLanguageKind::Other,
        ];
        assert!(supported.iter().all(|&l| native.has_inspector_for(l)));
        assert!(unsupported.iter().all(|&l| !native.has_inspector_for(l)));
    }

    #[test]
    fn registry_deduplicates_same_runtime_pid_and_omits_empty_json_fields() {
        let dup_a = stub_info("dotnet", 555, "10.0", "A");
        let dup_b = stub_info("jvm", 555, "21", "B");
        let reg = RuntimeInspectorRegistry::with_inspectors(vec![
            Arc::new(StubInspector { id: "d1", lang: GameLanguageKind::Haxe, info: dup_a.clone() }),
            Arc::new(StubInspector { id: "d2", lang: GameLanguageKind::Haxe, info: dup_a.clone() }),
            Arc::new(StubInspector { id: "j1", lang: GameLanguageKind::Haxe, info: dup_b }),
        ]);

        let found = reg.discover(Some(GameLanguageKind::Haxe));
        assert_eq!(found.len(), 2);
        assert_eq!((found[0].runtime.as_str(), found[1].runtime.as_str()), ("dotnet", "jvm"));

        let val = serde_json::to_value(&dup_a).unwrap();
        assert_eq!((val["runtime"].as_str(), val["pid"].as_u64()), (Some("dotnet"), Some(555)));
        assert!(val.get("command_line").is_none() && val.get("details").is_none());
    }
}
