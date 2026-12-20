//! Shared Core Providers composed into `GameDaemonState` when adapters return `UseCoreDefault`.

use farsite_game_platform::{
    AccessibilityProvider, AudioCaptureProvider, CompositorCaptureProvider, OsInputProvider,
    ProcessTelemetryProvider, native_accessibility_provider, native_audio_provider,
    native_compositor_provider, native_os_input_provider, native_process_telemetry_provider,
};
use std::sync::Arc;

#[derive(Clone, Default)]
pub struct CoreProviders {
    pub accessibility: Option<Arc<dyn AccessibilityProvider>>,
    pub audio: Option<Arc<dyn AudioCaptureProvider>>,
    pub os_input: Option<Arc<dyn OsInputProvider>>,
    pub compositor: Option<Arc<dyn CompositorCaptureProvider>>,
    pub telemetry: Option<Arc<dyn ProcessTelemetryProvider>>,
}

impl CoreProviders {
    /// Construct the default set of zero-injection native OS Core Providers.
    pub fn native_default() -> Self {
        Self {
            accessibility: Some(native_accessibility_provider()),
            audio: Some(native_audio_provider()),
            os_input: Some(native_os_input_provider()),
            compositor: Some(native_compositor_provider()),
            telemetry: Some(native_process_telemetry_provider()),
        }
    }
}
