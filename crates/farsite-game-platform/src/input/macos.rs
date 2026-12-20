//! macOS synthetic keyboard/mouse input provider via `CoreGraphics` (`CGEvent`).
#![allow(unsafe_code)]

use crate::keymap::{MouseButton, key_to_macos_vk};
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, InputEvent};
use std::ffi::c_void;
use std::time::Duration;

type CGEventRef = *const c_void;

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_MOUSE_BUTTON_LEFT: u32 = 0;
const K_CG_MOUSE_BUTTON_RIGHT: u32 = 1;
const K_CG_MOUSE_BUTTON_CENTER: u32 = 2;
const K_CG_MOUSE_EVENT_DELTA_X: u32 = 4;
const K_CG_MOUSE_EVENT_DELTA_Y: u32 = 5;
const MAX_HOLD_MS: u64 = 5_000;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventCreateKeyboardEvent(
        source: *const c_void,
        virtual_key: u16,
        key_down: bool,
    ) -> CGEventRef;
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        mouse_type: u32,
        mouse_cursor_position: CGPoint,
        mouse_button: u32,
    ) -> CGEventRef;
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventPostToPid(pid: i32, event: CGEventRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

struct EventGuard(CGEventRef);

impl EventGuard {
    fn new(ptr: CGEventRef) -> Result<Self, GameDiagnostic> {
        if ptr.is_null() {
            Err(input_err(DiagnosticCode::EngineError, "CoreGraphics failed to allocate CGEvent"))
        } else {
            Ok(Self(ptr))
        }
    }

    fn post(&self, pid: Option<u32>) {
        if let Some(p) = pid {
            // SAFETY: `self.0` is a valid non-null `CGEventRef`.
            unsafe { CGEventPostToPid(p as i32, self.0) };
        } else {
            // SAFETY: `self.0` is a valid non-null `CGEventRef`.
            unsafe { CGEventPost(K_CG_HID_EVENT_TAP, self.0) };
        }
    }

    fn post_hid(&self) {
        // SAFETY: `self.0` is a valid non-null `CGEventRef`.
        unsafe { CGEventPost(K_CG_HID_EVENT_TAP, self.0) };
    }
}

impl Drop for EventGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null `CGEventRef`.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn input_err(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

fn post_key(pid: Option<u32>, vk: u16, down: bool) -> Result<(), GameDiagnostic> {
    // SAFETY: Creates a standalone keyboard `CGEventRef` owned by `EventGuard`.
    let ev = EventGuard::new(unsafe { CGEventCreateKeyboardEvent(std::ptr::null(), vk, down) })?;
    ev.post(pid);
    Ok(())
}

pub fn send_input(pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic> {
    match event {
        InputEvent::KeyPress { key, duration_ms } => {
            let vk = key_to_macos_vk(key).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'"))
            })?;
            post_key(pid, vk, true)?;
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            post_key(pid, vk, false)
        }
        InputEvent::KeyChord { keys, duration_ms } => {
            if keys.is_empty() {
                return Err(input_err(DiagnosticCode::InvalidQuery, "empty key chord"));
            }
            let mut vks = Vec::with_capacity(keys.len());
            for k in keys {
                vks.push(key_to_macos_vk(k).ok_or_else(|| {
                    input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{k}'"))
                })?);
            }
            for &vk in &vks {
                post_key(pid, vk, true)?;
            }
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            for &vk in vks.iter().rev() {
                post_key(pid, vk, false)?;
            }
            Ok(())
        }
        InputEvent::MouseClick { x, y, button } => {
            let btn = MouseButton::parse(button).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown mouse button '{button}'"))
            })?;
            let (down_ty, up_ty, cg_btn) = match btn {
                MouseButton::Left => (
                    K_CG_EVENT_LEFT_MOUSE_DOWN,
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_LEFT,
                ),
                MouseButton::Right => (
                    K_CG_EVENT_RIGHT_MOUSE_DOWN,
                    K_CG_EVENT_RIGHT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_RIGHT,
                ),
                MouseButton::Middle => (
                    K_CG_EVENT_OTHER_MOUSE_DOWN,
                    K_CG_EVENT_OTHER_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_CENTER,
                ),
            };
            let pt = CGPoint {
                x: f64::from(*x),
                y: f64::from(*y),
            };
            // SAFETY: Allocates mouse down/up events owned by `EventGuard`.
            let down = EventGuard::new(unsafe {
                CGEventCreateMouseEvent(std::ptr::null(), down_ty, pt, cg_btn)
            })?;
            let up = EventGuard::new(unsafe {
                CGEventCreateMouseEvent(std::ptr::null(), up_ty, pt, cg_btn)
            })?;
            down.post_hid();
            up.post_hid();
            Ok(())
        }
        InputEvent::MouseDelta { dx, dy } => {
            let pt = CGPoint { x: 0.0, y: 0.0 };
            // SAFETY: Allocates mouse-moved event with relative delta fields for 3D look input.
            let mv = EventGuard::new(unsafe {
                CGEventCreateMouseEvent(
                    std::ptr::null(),
                    K_CG_EVENT_MOUSE_MOVED,
                    pt,
                    K_CG_MOUSE_BUTTON_LEFT,
                )
            })?;
            unsafe {
                CGEventSetIntegerValueField(mv.0, K_CG_MOUSE_EVENT_DELTA_X, dx.round() as i64);
                CGEventSetIntegerValueField(mv.0, K_CG_MOUSE_EVENT_DELTA_Y, dy.round() as i64);
            }
            mv.post_hid();
            Ok(())
        }
        InputEvent::GamepadAxis { .. } | InputEvent::GamepadButton { .. } => Err(input_err(
            DiagnosticCode::Unsupported,
            "virtual OS gamepad injection is not available on macOS without a kernel driver; use engine-native input or SdkAdapter",
        )),
    }
}
