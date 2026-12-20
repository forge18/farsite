//! Cross-OS Accessibility UI provider (`AXUIElement` on macOS, `UIA` on Windows, `AT-SPI2` on Linux).

use farsite_game_proto::{GameDiagnostic, UiActionOp, UiNode};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod linux;

/// Platform accessibility provider interface.
pub trait AccessibilityProvider: Send + Sync {
    fn read_ui_tree(&self, pid: u32) -> Result<Vec<UiNode>, GameDiagnostic>;
    fn invoke_ui_action(&self, pid: u32, ui_id: u64, op: &UiActionOp) -> Result<(), GameDiagnostic>;
}

/// Native OS accessibility provider selected at compile time.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeAccessibilityProvider;

impl AccessibilityProvider for NativeAccessibilityProvider {
    fn read_ui_tree(&self, pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::read_ui_tree(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::read_ui_tree(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::read_ui_tree(pid)
        }
    }

    fn invoke_ui_action(&self, pid: u32, ui_id: u64, op: &UiActionOp) -> Result<(), GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::invoke_ui_action(pid, ui_id, op)
        }
        #[cfg(target_os = "windows")]
        {
            windows::invoke_ui_action(pid, ui_id, op)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::invoke_ui_action(pid, ui_id, op)
        }
    }
}
