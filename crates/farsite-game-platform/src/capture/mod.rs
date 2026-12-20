//! Cross-OS Compositor Capture provider (`CGWindowList`/Quartz on macOS, `PrintWindow` DWM on Windows,
//! PipeWire/X11 diagnostics on Linux) feeding RGBA frames into `farsite-game-visual`.

use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{GameDiagnostic, Rect};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod linux;

/// Zero-injection OS compositor window capture interface.
pub trait CompositorCaptureProvider: Send + Sync {
    fn capture_window_rgba(&self, pid: u32) -> Result<RenderedFrame, GameDiagnostic>;
    fn window_bounds(&self, _pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
        Ok(None)
    }
}

/// Native OS compositor capture provider selected at compile time.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeCompositorCaptureProvider;

impl CompositorCaptureProvider for NativeCompositorCaptureProvider {
    fn capture_window_rgba(&self, pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::capture_window_rgba(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::capture_window_rgba(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::capture_window_rgba(pid)
        }
    }

    fn window_bounds(&self, pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::window_bounds(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::window_bounds(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::window_bounds(pid)
        }
    }
}
