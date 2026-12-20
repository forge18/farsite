//! Cross-OS synthetic input provider (`CGEvent` on macOS, `SendInput` on Windows, `uinput` on Linux).

use farsite_game_proto::{GameDiagnostic, InputEvent};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod linux;

/// Platform OS input provider interface.
pub trait OsInputProvider: Send + Sync {
    fn send_input(&self, pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic>;
}

/// Native OS synthetic input provider selected at compile time.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeOsInputProvider;

impl OsInputProvider for NativeOsInputProvider {
    fn send_input(&self, pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::send_input(pid, event)
        }
        #[cfg(target_os = "windows")]
        {
            windows::send_input(pid, event)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::send_input(pid, event)
        }
    }
}
