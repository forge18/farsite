//! Linux compositor window capture diagnostics (Wayland PipeWire portal / X11).

use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect};

pub fn window_bounds(_pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
    Ok(None)
}

pub fn capture_window_rgba(pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
    let backend = if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        "Wayland (PipeWire xdg-desktop-portal)"
    } else if std::env::var_os("DISPLAY").is_some() {
        "X11 (XComposite)"
    } else {
        "no active display session"
    };
    Err(GameDiagnostic {
        code: DiagnosticCode::Unsupported,
        message: format!(
            "Linux compositor capture ({backend}) for pid {pid} is not yet enabled; use engine-native capture or SdkAdapter frame stream"
        ),
        target: None,
    })
}
