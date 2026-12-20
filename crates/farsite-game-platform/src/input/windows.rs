//! Windows synthetic keyboard/mouse input provider via Win32 `SendInput`.
#![allow(unsafe_code)]

use crate::keymap::{MouseButton, key_to_windows_vk};
use crate::win_hwnd::find_hwnd_for_pid;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, InputEvent};
use std::time::Duration;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
    MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN,
    MOUSEEVENTF_RIGHTUP, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN, SetForegroundWindow,
};

const MAX_HOLD_MS: u64 = 5_000;

fn input_err(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

fn focus_pid(pid: Option<u32>) {
    if let Some(p) = pid
        && let Some(hwnd) = find_hwnd_for_pid(p)
    {
        // SAFETY: Best-effort foreground focus before `SendInput`.
        let _ = unsafe { SetForegroundWindow(hwnd) };
    }
}

fn emit_inputs(inputs: &[INPUT]) -> Result<(), GameDiagnostic> {
    let size = std::mem::size_of::<INPUT>() as i32;
    // SAFETY: `inputs` is a valid contiguous slice of `INPUT` structs.
    let sent = unsafe { SendInput(inputs, size) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(input_err(
            DiagnosticCode::EngineError,
            format!("Win32 SendInput dispatched {sent}/{} events", inputs.len()),
        ))
    }
}

fn key_input(vk: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn mouse_input(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

pub fn send_input(pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic> {
    focus_pid(pid);
    match event {
        InputEvent::KeyPress { key, duration_ms } => {
            let vk = key_to_windows_vk(key).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'"))
            })?;
            emit_inputs(&[key_input(vk, false)])?;
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            emit_inputs(&[key_input(vk, true)])
        }
        InputEvent::KeyChord { keys, duration_ms } => {
            if keys.is_empty() {
                return Err(input_err(DiagnosticCode::InvalidQuery, "empty key chord"));
            }
            let mut vks = Vec::with_capacity(keys.len());
            for k in keys {
                vks.push(key_to_windows_vk(k).ok_or_else(|| {
                    input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{k}'"))
                })?);
            }
            let downs: Vec<INPUT> = vks.iter().map(|&vk| key_input(vk, false)).collect();
            emit_inputs(&downs)?;
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            let ups: Vec<INPUT> = vks.iter().rev().map(|&vk| key_input(vk, true)).collect();
            emit_inputs(&ups)
        }
        InputEvent::MouseClick { x, y, button } => {
            let btn = MouseButton::parse(button).ok_or_else(|| {
                input_err(
                    DiagnosticCode::InvalidQuery,
                    format!("unknown mouse button '{button}'"),
                )
            })?;
            let (down_flag, up_flag) = match btn {
                MouseButton::Left => (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP),
                MouseButton::Right => (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP),
                MouseButton::Middle => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP),
            };
            // SAFETY: `GetSystemMetrics` reads primary monitor pixel extents.
            let screen_w = unsafe { GetSystemMetrics(SM_CXSCREEN) }.max(1) as f32;
            let screen_h = unsafe { GetSystemMetrics(SM_CYSCREEN) }.max(1) as f32;
            let abs_x = ((*x / screen_w) * 65535.0).clamp(0.0, 65535.0).round() as i32;
            let abs_y = ((*y / screen_h) * 65535.0).clamp(0.0, 65535.0).round() as i32;
            emit_inputs(&[
                mouse_input(abs_x, abs_y, MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_MOVE),
                mouse_input(abs_x, abs_y, MOUSEEVENTF_ABSOLUTE | down_flag),
                mouse_input(abs_x, abs_y, MOUSEEVENTF_ABSOLUTE | up_flag),
            ])
        }
        InputEvent::MouseDelta { dx, dy } => {
            emit_inputs(&[mouse_input(dx.round() as i32, dy.round() as i32, MOUSEEVENTF_MOVE)])
        }
        InputEvent::GamepadAxis { .. } | InputEvent::GamepadButton { .. } => Err(input_err(
            DiagnosticCode::Unsupported,
            "virtual OS gamepad injection on Windows requires a virtual bus driver (e.g. ViGEmBus); use engine-native input or SdkAdapter",
        )),
    }
}
