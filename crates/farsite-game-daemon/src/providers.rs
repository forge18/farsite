//! Shared Core Providers composed into `GameDaemonState` when adapters return `UseCoreDefault`.

use farsite_game_platform::{
    AccessibilityProvider, AudioCaptureProvider, CompositorCaptureProvider, OsInputProvider,
    ProcessTelemetryProvider, native_accessibility_provider, native_audio_provider,
    native_compositor_provider, native_os_input_provider, native_process_telemetry_provider,
};
use farsite_game_runtime::RuntimeInspectorRegistry;
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct CoreProviders {
    pub accessibility: Option<Arc<dyn AccessibilityProvider>>,
    pub audio: Option<Arc<dyn AudioCaptureProvider>>,
    pub os_input: Option<Arc<dyn OsInputProvider>>,
    pub compositor: Option<Arc<dyn CompositorCaptureProvider>>,
    pub telemetry: Option<Arc<dyn ProcessTelemetryProvider>>,
    pub runtime: Option<Arc<RuntimeInspectorRegistry>>,
}

impl CoreProviders {
    /// Construct the default set of zero-injection native OS & runtime Core Providers.
    pub fn native_default() -> Self {
        Self {
            accessibility: Some(native_accessibility_provider()),
            audio: Some(native_audio_provider()),
            os_input: Some(native_os_input_provider()),
            compositor: Some(native_compositor_provider()),
            telemetry: Some(native_process_telemetry_provider()),
            runtime: Some(Arc::new(RuntimeInspectorRegistry::default_native())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AdapterRegistry, GameDaemonState};
    use farsite_game_proto::{
        GameEngineKind, GameIpcCommand, GameIpcRequest, GameIpcResponse, GameLanguageKind,
        GameRequestOptions,
    };
    use farsite_game_runtime::{RuntimeInspector, RuntimeProcessInfo};
    use farsite_game_testkit::MockEngineAdapter;
    use std::collections::BTreeMap;

    struct StubRuntimeInspector;
    impl RuntimeInspector for StubRuntimeInspector {
        fn id(&self) -> &'static str {
            "jvm"
        }
        fn supports_language(&self, _language: GameLanguageKind) -> bool {
            true
        }
        fn inspect_pid(&self, pid: u32) -> Option<RuntimeProcessInfo> {
            Some(RuntimeProcessInfo {
                runtime: "jvm".into(),
                pid,
                runtime_version: Some("21.0.5".into()),
                entrypoint: Some("EngineGame.jar".into()),
                command_line: Some("java -jar EngineGame.jar".into()),
                os: None,
                arch: None,
                details: BTreeMap::new(),
            })
        }
    }

    #[tokio::test]
    async fn daemon_diag_enriches_engine_adapters_via_shared_runtime_registry() {
        let providers = CoreProviders {
            runtime: Some(Arc::new(RuntimeInspectorRegistry::with_inspectors(vec![
                Arc::new(StubRuntimeInspector),
            ]))),
            ..CoreProviders::default()
        };
        let registry = AdapterRegistry::new()
            .register(GameEngineKind::Godot, || Box::new(MockEngineAdapter::new("Main")));
        let state = GameDaemonState::with_registry(providers, registry);
        let opts = GameRequestOptions {
            session: Some("godot-rt".into()),
            engine: Some(GameEngineKind::Godot),
            ..Default::default()
        };
        let attach = state
            .dispatch(GameIpcRequest { command: GameIpcCommand::Attach { target: "mock-1".into() }, options: opts })
            .await;
        assert!(!matches!(attach, GameIpcResponse::Error { .. }));

        let diag = state
            .dispatch(GameIpcRequest {
                command: GameIpcCommand::Diag,
                options: GameRequestOptions { session: Some("godot-rt".into()), ..Default::default() },
            })
            .await;
        let GameIpcResponse::Json { value } = diag else {
            panic!("expected diag json, got {diag:?}");
        };
        assert_eq!(value["runtime_metadata"]["runtime"], "jvm");
        assert_eq!(value["runtime_metadata"]["runtime_version"], "21.0.5");
        assert_eq!(value["runtime_metadata"]["entrypoint"], "EngineGame.jar");
    }
}
