//! Linux OS input provider (`/dev/uinput` validation + structured diagnostics).

use crate::keymap::{MouseButton, key_to_linux_evdev};
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, InputEvent};
use std::path::Path;

pub fn send_input(_pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic> {
    match event {
        InputEvent::KeyPress { key, .. } if key_to_linux_evdev(key).is_none() => {
            return Err(GameDiagnostic {
                code: DiagnosticCode::InvalidQuery,
                message: format!("unknown key '{key}'"),
                target: None,
            });
        }
        InputEvent::MouseClick { button, .. } if MouseButton::parse(button).is_none() => {
            return Err(GameDiagnostic {
                code: DiagnosticCode::InvalidQuery,
                message: format!("unknown mouse button '{button}'"),
                target: None,
            });
        }
        _ => {}
    }

    let uinput_exists = Path::new("/dev/uinput").exists();
    let msg = if uinput_exists {
        "Linux /dev/uinput device present; grant udev write access or use engine-native/SDK input"
    } else {
        "Linux /dev/uinput unavailable; load the uinput kernel module or use engine-native/SDK input"
    };
    Err(GameDiagnostic {
        code: DiagnosticCode::Unsupported,
        message: msg.into(),
        target: None,
    })
}
