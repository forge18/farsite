//! Cross-OS Core Providers for `farsite-game` (Phase 3):
//! - Accessibility UI (`AXUIElement` on macOS, `UIA` on Windows, `AT-SPI2` on Linux)
//! - OS Input (`CGEvent` on macOS, `SendInput` on Windows, `uinput` on Linux)
//! - Compositor Window Capture (`CGWindowList` on macOS, `PrintWindow` on Windows, PipeWire/X11 on Linux)

pub mod accessibility;
pub mod audio;
pub mod capture;
pub mod gamepad_read;
pub mod input;
pub mod keymap;
pub mod permissions;
pub mod telemetry;

#[cfg(target_os = "windows")]
mod win_hwnd;

pub use accessibility::{AccessibilityProvider, NativeAccessibilityProvider};
pub use audio::{AudioCaptureProvider, NativeAudioCaptureProvider};
pub use capture::{
    CompositorCaptureProvider, GpuFrameHandle, NativeCompositorCaptureProvider, WindowInfo,
    find_descendant_window_for_pid, is_descendant_pid, list_windows,
};
pub use input::{NativeOsInputProvider, OsInputProvider};
pub use permissions::{
    OsEnvironment, PermissionCheck, PermissionStatus, check_os_permissions, detect_os_environment,
    open_settings_url, recheck_permission,
};
pub use telemetry::{
    NativeProcessTelemetryProvider, ProcessTelemetryProvider, resolve_localhost_peer_pid,
};

use std::sync::Arc;

/// Instantiate the default native OS Accessibility UI provider.
pub fn native_accessibility_provider() -> Arc<dyn AccessibilityProvider> {
    Arc::new(NativeAccessibilityProvider)
}

/// Instantiate the default native OS per-process audio loopback provider.
pub fn native_audio_provider() -> Arc<dyn AudioCaptureProvider> {
    Arc::new(NativeAudioCaptureProvider)
}

/// Instantiate the default native OS synthetic input provider.
pub fn native_os_input_provider() -> Arc<dyn OsInputProvider> {
    Arc::new(NativeOsInputProvider)
}

/// Instantiate the default native OS compositor window capture provider.
pub fn native_compositor_provider() -> Arc<dyn CompositorCaptureProvider> {
    Arc::new(NativeCompositorCaptureProvider)
}

/// Instantiate the default native OS process telemetry & log buffer provider.
pub fn native_process_telemetry_provider() -> Arc<dyn ProcessTelemetryProvider> {
    Arc::new(NativeProcessTelemetryProvider::new())
}
