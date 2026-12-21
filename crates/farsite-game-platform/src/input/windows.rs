//! Windows synthetic keyboard/mouse (`SendInput`) and virtual gamepad input provider
//! (built-in WinRT `InputInjector` with automatic dynamic `ViGEmClient.dll` fallback).
#![allow(unsafe_code)]

use crate::keymap::{MouseButton, key_to_windows_vk};
use crate::win_hwnd::find_hwnd_for_pid;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, InputEvent};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::Duration;
use windows::Gaming::Input::{GamepadButtons, GamepadReading};
use windows::UI::Input::Preview::Injection::{InjectedInputGamepadInfo, InputInjector};
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP,
    KEYEVENTF_UNICODE, MOUSE_EVENT_FLAGS, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_VIRTUALDESK,
    MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput, VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SetForegroundWindow,
};
use windows::core::{PCSTR, w};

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
    mouse_input_data(dx, dy, 0, flags)
}

fn mouse_input_data(dx: i32, dy: i32, mouse_data: u32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: mouse_data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn to_abs_virtual_coords(x: f32, y: f32) -> (i32, i32) {
    // SAFETY: `GetSystemMetrics` reads virtual-desktop origin and extents across all monitors.
    let virt_x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) } as f32;
    let virt_y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) } as f32;
    let virt_w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }
        .max(unsafe { GetSystemMetrics(SM_CXSCREEN) })
        .max(1) as f32;
    let virt_h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }
        .max(unsafe { GetSystemMetrics(SM_CYSCREEN) })
        .max(1) as f32;
    let abs_x = (((x - virt_x) / virt_w) * 65535.0)
        .clamp(0.0, 65535.0)
        .round() as i32;
    let abs_y = (((y - virt_y) / virt_h) * 65535.0)
        .clamp(0.0, 65535.0)
        .round() as i32;
    (abs_x, abs_y)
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
        InputEvent::KeyDown { key } => {
            let vk = key_to_windows_vk(key).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'"))
            })?;
            emit_inputs(&[key_input(vk, false)])
        }
        InputEvent::KeyUp { key } => {
            let vk = key_to_windows_vk(key).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'"))
            })?;
            emit_inputs(&[key_input(vk, true)])
        }
        InputEvent::TextType { text } => {
            let mut batch = Vec::with_capacity(text.len() * 2);
            for unit in text.encode_utf16() {
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
                batch.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                });
            }
            if batch.is_empty() {
                Ok(())
            } else {
                emit_inputs(&batch)
            }
        }
        InputEvent::MouseMove { x, y } => {
            let (abs_x, abs_y) = to_abs_virtual_coords(*x, *y);
            emit_inputs(&[mouse_input(
                abs_x,
                abs_y,
                MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE,
            )])
        }
        InputEvent::MouseDrag {
            from_x,
            from_y,
            to_x,
            to_y,
            button,
            duration_ms,
        } => {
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
            let base = MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            let (x0, y0) = to_abs_virtual_coords(*from_x, *from_y);
            emit_inputs(&[
                mouse_input(x0, y0, base | MOUSEEVENTF_MOVE),
                mouse_input(x0, y0, base | down_flag),
            ])?;
            let steps = 8usize;
            let step_ms = duration_ms.unwrap_or(160).min(MAX_HOLD_MS) / (steps as u64);
            for i in 1..=steps {
                if step_ms > 0 {
                    std::thread::sleep(Duration::from_millis(step_ms));
                }
                let t = i as f32 / steps as f32;
                let (ax, ay) = to_abs_virtual_coords(
                    *from_x + (*to_x - *from_x) * t,
                    *from_y + (*to_y - *from_y) * t,
                );
                emit_inputs(&[mouse_input(ax, ay, base | MOUSEEVENTF_MOVE)])?;
            }
            let (x1, y1) = to_abs_virtual_coords(*to_x, *to_y);
            emit_inputs(&[mouse_input(x1, y1, base | up_flag)])
        }
        InputEvent::MouseScroll { dx, dy, x, y } => {
            if let (Some(mx), Some(my)) = (*x, *y) {
                let (ax, ay) = to_abs_virtual_coords(mx, my);
                emit_inputs(&[mouse_input(
                    ax,
                    ay,
                    MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE,
                )])?;
            }
            let mut batch = Vec::new();
            if dy.abs() > f32::EPSILON {
                let delta = (*dy * 120.0).round() as i32 as u32;
                batch.push(mouse_input_data(0, 0, delta, MOUSEEVENTF_WHEEL));
            }
            if dx.abs() > f32::EPSILON {
                let delta = (*dx * 120.0).round() as i32 as u32;
                batch.push(mouse_input_data(0, 0, delta, MOUSEEVENTF_HWHEEL));
            }
            if batch.is_empty() {
                Ok(())
            } else {
                emit_inputs(&batch)
            }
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
            // SAFETY: `GetSystemMetrics` reads virtual-desktop origin and extents across all monitors.
            let virt_x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) } as f32;
            let virt_y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) } as f32;
            let virt_w = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) }
                .max(unsafe { GetSystemMetrics(SM_CXSCREEN) })
                .max(1) as f32;
            let virt_h = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) }
                .max(unsafe { GetSystemMetrics(SM_CYSCREEN) })
                .max(1) as f32;
            let abs_x = (((*x - virt_x) / virt_w) * 65535.0)
                .clamp(0.0, 65535.0)
                .round() as i32;
            let abs_y = (((*y - virt_y) / virt_h) * 65535.0)
                .clamp(0.0, 65535.0)
                .round() as i32;
            let base = MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
            emit_inputs(&[
                mouse_input(abs_x, abs_y, base | MOUSEEVENTF_MOVE),
                mouse_input(abs_x, abs_y, base | down_flag),
                mouse_input(abs_x, abs_y, base | up_flag),
            ])
        }
        InputEvent::MouseDelta { dx, dy } => {
            emit_inputs(&[mouse_input(dx.round() as i32, dy.round() as i32, MOUSEEVENTF_MOVE)])
        }
        InputEvent::GamepadButton {
            button,
            duration_ms,
        } => send_gamepad_button(button, *duration_ms),
        InputEvent::GamepadAxis {
            axis,
            value,
            duration_ms,
        } => send_gamepad_axis(axis, *value, *duration_ms),
        InputEvent::GamepadState {
            axes,
            buttons,
            duration_ms,
        } => {
            for (axis, value) in axes {
                send_gamepad_axis(axis, *value, None)?;
            }
            for button in buttons {
                send_gamepad_button(button, *duration_ms)?;
            }
            if buttons.is_empty()
                && let Some(ms) = duration_ms.filter(|&d| d > 0)
            {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            for (axis, _) in axes {
                let _ = send_gamepad_axis(axis, 0.0, None);
            }
            Ok(())
        }
    }
}

#[derive(Default, Clone, Copy)]
struct PadState {
    buttons: u32,
    left_x: f64,
    left_y: f64,
    right_x: f64,
    right_y: f64,
    left_trigger: f64,
    right_trigger: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct XusbReport {
    w_buttons: u16,
    b_left_trigger: u8,
    b_right_trigger: u8,
    s_thumb_lx: i16,
    s_thumb_ly: i16,
    s_thumb_rx: i16,
    s_thumb_ry: i16,
}

type VigemAllocFn = unsafe extern "C" fn() -> *mut c_void;
type VigemFreeFn = unsafe extern "C" fn(*mut c_void);
type VigemConnectFn = unsafe extern "C" fn(*mut c_void) -> u32;
type VigemDisconnectFn = unsafe extern "C" fn(*mut c_void);
type VigemTargetAllocFn = unsafe extern "C" fn() -> *mut c_void;
type VigemTargetFreeFn = unsafe extern "C" fn(*mut c_void);
type VigemTargetAddFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
type VigemTargetRemoveFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
type VigemTargetX360UpdateFn = unsafe extern "C" fn(*mut c_void, *mut c_void, XusbReport) -> u32;

struct VigemBackend {
    lib: HMODULE,
    client: *mut c_void,
    target: *mut c_void,
    update_fn: VigemTargetX360UpdateFn,
    remove_fn: Option<VigemTargetRemoveFn>,
    target_free_fn: Option<VigemTargetFreeFn>,
    disconnect_fn: Option<VigemDisconnectFn>,
    free_fn: Option<VigemFreeFn>,
}

// SAFETY: Access is serialized through the process-global `Mutex<WindowsVirtualGamepad>`.
unsafe impl Send for VigemBackend {}

impl Drop for VigemBackend {
    fn drop(&mut self) {
        unsafe {
            if !self.client.is_null()
                && !self.target.is_null()
                && let Some(rm) = self.remove_fn
            {
                let _ = rm(self.client, self.target);
            }
            if !self.target.is_null()
                && let Some(tf) = self.target_free_fn
            {
                tf(self.target);
            }
            if !self.client.is_null() {
                if let Some(disc) = self.disconnect_fn {
                    disc(self.client);
                }
                if let Some(fr) = self.free_fn {
                    fr(self.client);
                }
            }
            let _ = FreeLibrary(self.lib);
        }
    }
}

impl VigemBackend {
    fn try_init() -> Result<Self, String> {
        // SAFETY: Dynamic runtime load of optional ViGEmClient.dll; no hard link dependency.
        let lib = unsafe { LoadLibraryW(w!("ViGEmClient.dll")) }
            .map_err(|e| format!("ViGEmClient.dll not available: {e}"))?;

        unsafe fn load_sym<T>(lib: HMODULE, name: PCSTR) -> Result<T, String> {
            let ptr = unsafe { GetProcAddress(lib, name) }
                .ok_or_else(|| format!("missing symbol {:?}", name))?;
            Ok(unsafe { std::mem::transmute_copy(&ptr) })
        }

        let load_all = || -> Result<Self, String> {
            let alloc: VigemAllocFn =
                unsafe { load_sym(lib, PCSTR(c"vigem_alloc".as_ptr().cast())) }?;
            let connect: VigemConnectFn =
                unsafe { load_sym(lib, PCSTR(c"vigem_connect".as_ptr().cast())) }?;
            let target_alloc: VigemTargetAllocFn =
                unsafe { load_sym(lib, PCSTR(c"vigem_target_x360_alloc".as_ptr().cast())) }?;
            let target_add: VigemTargetAddFn =
                unsafe { load_sym(lib, PCSTR(c"vigem_target_add".as_ptr().cast())) }?;
            let update_fn: VigemTargetX360UpdateFn =
                unsafe { load_sym(lib, PCSTR(c"vigem_target_x360_update".as_ptr().cast())) }?;
            let remove_fn: Option<VigemTargetRemoveFn> =
                unsafe { load_sym(lib, PCSTR(c"vigem_target_remove".as_ptr().cast())) }.ok();
            let target_free_fn: Option<VigemTargetFreeFn> =
                unsafe { load_sym(lib, PCSTR(c"vigem_target_free".as_ptr().cast())) }.ok();
            let disconnect_fn: Option<VigemDisconnectFn> =
                unsafe { load_sym(lib, PCSTR(c"vigem_disconnect".as_ptr().cast())) }.ok();
            let free_fn: Option<VigemFreeFn> =
                unsafe { load_sym(lib, PCSTR(c"vigem_free".as_ptr().cast())) }.ok();

            let client = unsafe { alloc() };
            if client.is_null() {
                return Err("vigem_alloc returned null".into());
            }
            let err = unsafe { connect(client) };
            if err != 0x2000_0000 {
                if let Some(fr) = free_fn {
                    unsafe { fr(client) };
                }
                return Err(format!("vigem_connect failed with 0x{err:08x}"));
            }
            let target = unsafe { target_alloc() };
            if target.is_null() {
                if let Some(disc) = disconnect_fn {
                    unsafe { disc(client) };
                }
                if let Some(fr) = free_fn {
                    unsafe { fr(client) };
                }
                return Err("vigem_target_x360_alloc returned null".into());
            }
            let add_err = unsafe { target_add(client, target) };
            if add_err != 0x2000_0000 {
                if let Some(tf) = target_free_fn {
                    unsafe { tf(target) };
                }
                if let Some(disc) = disconnect_fn {
                    unsafe { disc(client) };
                }
                if let Some(fr) = free_fn {
                    unsafe { fr(client) };
                }
                return Err(format!("vigem_target_add failed with 0x{add_err:08x}"));
            }
            Ok(Self {
                lib,
                client,
                target,
                update_fn,
                remove_fn,
                target_free_fn,
                disconnect_fn,
                free_fn,
            })
        };

        match load_all() {
            Ok(v) => Ok(v),
            Err(e) => {
                unsafe {
                    let _ = FreeLibrary(lib);
                }
                Err(e)
            }
        }
    }

    fn send(&self, st: &PadState) -> Result<(), GameDiagnostic> {
        let mut xusb_btns: u16 = 0;
        let b = GamepadButtons(st.buttons);
        if (b & GamepadButtons::DPadUp).0 != 0 { xusb_btns |= 0x0001; }
        if (b & GamepadButtons::DPadDown).0 != 0 { xusb_btns |= 0x0002; }
        if (b & GamepadButtons::DPadLeft).0 != 0 { xusb_btns |= 0x0004; }
        if (b & GamepadButtons::DPadRight).0 != 0 { xusb_btns |= 0x0008; }
        if (b & GamepadButtons::Menu).0 != 0 { xusb_btns |= 0x0010; }
        if (b & GamepadButtons::View).0 != 0 { xusb_btns |= 0x0020; }
        if (b & GamepadButtons::LeftThumbstick).0 != 0 { xusb_btns |= 0x0040; }
        if (b & GamepadButtons::RightThumbstick).0 != 0 { xusb_btns |= 0x0080; }
        if (b & GamepadButtons::LeftShoulder).0 != 0 { xusb_btns |= 0x0100; }
        if (b & GamepadButtons::RightShoulder).0 != 0 { xusb_btns |= 0x0200; }
        if (b & GamepadButtons::A).0 != 0 { xusb_btns |= 0x1000; }
        if (b & GamepadButtons::B).0 != 0 { xusb_btns |= 0x2000; }
        if (b & GamepadButtons::X).0 != 0 { xusb_btns |= 0x4000; }
        if (b & GamepadButtons::Y).0 != 0 { xusb_btns |= 0x8000; }

        let report = XusbReport {
            w_buttons: xusb_btns,
            b_left_trigger: (st.left_trigger.clamp(0.0, 1.0) * 255.0).round() as u8,
            b_right_trigger: (st.right_trigger.clamp(0.0, 1.0) * 255.0).round() as u8,
            s_thumb_lx: (st.left_x.clamp(-1.0, 1.0) * 32767.0).round() as i16,
            s_thumb_ly: (st.left_y.clamp(-1.0, 1.0) * 32767.0).round() as i16,
            s_thumb_rx: (st.right_x.clamp(-1.0, 1.0) * 32767.0).round() as i16,
            s_thumb_ry: (st.right_y.clamp(-1.0, 1.0) * 32767.0).round() as i16,
        };
        // SAFETY: `self.client` and `self.target` are live handles from `try_init`.
        let rc = unsafe { (self.update_fn)(self.client, self.target, report) };
        if rc == 0x2000_0000 {
            Ok(())
        } else {
            Err(input_err(
                DiagnosticCode::EngineError,
                format!("ViGEmBus vigem_target_x360_update failed: 0x{rc:08x}"),
            ))
        }
    }
}

/// Dedicated WinRT MTA worker holding a process-lifetime `InputInjector` so caller threads
/// never encounter `CO_E_NOTINITIALIZED` or STA/MTA apartment affinity mismatches.
struct WinRtInjectorWorker {
    tx: mpsc::SyncSender<(PadState, mpsc::SyncSender<Result<(), String>>)>,
}

impl WinRtInjectorWorker {
    fn try_spawn() -> Result<Self, String> {
        let (init_tx, init_rx) = mpsc::sync_channel::<Result<(), String>>(1);
        let (tx, rx) =
            mpsc::sync_channel::<(PadState, mpsc::SyncSender<Result<(), String>>)>(16);
        std::thread::Builder::new()
            .name("farsite-winrt-gamepad".into())
            .spawn(move || {
                // SAFETY: Dedicated worker thread owns its WinRT MTA initialization cleanly.
                let ro_ok = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
                let inj = match InputInjector::TryCreate() {
                    Ok(i) => match i.InitializeGamepadInjection() {
                        Ok(()) => i,
                        Err(e) => {
                            let _ = init_tx.send(Err(format!(
                                "WinRT InputInjector::InitializeGamepadInjection failed: {e}"
                            )));
                            if ro_ok {
                                unsafe { RoUninitialize() };
                            }
                            return;
                        }
                    },
                    Err(e) => {
                        let _ = init_tx
                            .send(Err(format!("WinRT InputInjector::TryCreate failed: {e}")));
                        if ro_ok {
                            unsafe { RoUninitialize() };
                        }
                        return;
                    }
                };
                let _ = init_tx.send(Ok(()));
                while let Ok((st, reply)) = rx.recv() {
                    let reading = GamepadReading {
                        Timestamp: 0,
                        Buttons: GamepadButtons(st.buttons),
                        LeftTrigger: st.left_trigger,
                        RightTrigger: st.right_trigger,
                        LeftThumbstickX: st.left_x,
                        LeftThumbstickY: st.left_y,
                        RightThumbstickX: st.right_x,
                        RightThumbstickY: st.right_y,
                    };
                    let res = InjectedInputGamepadInfo::CreateInstanceFromGamepadReading(reading)
                        .map_err(|e| format!("InjectedInputGamepadInfo creation failed: {e}"))
                        .and_then(|info| {
                            inj.InjectGamepadInput(&info).map_err(|e| {
                                format!("WinRT InputInjector::InjectGamepadInput failed: {e}")
                            })
                        });
                    let _ = reply.send(res);
                }
                let _ = inj.UninitializeGamepadInjection();
                if ro_ok {
                    unsafe { RoUninitialize() };
                }
            })
            .map_err(|e| format!("spawn WinRT gamepad thread: {e}"))?;

        init_rx
            .recv()
            .map_err(|_| "WinRT gamepad worker exited during init".to_string())??;
        Ok(Self { tx })
    }

    fn send(&self, st: PadState) -> Result<(), GameDiagnostic> {
        let (rtx, rrx) = mpsc::sync_channel(1);
        self.tx.send((st, rtx)).map_err(|_| {
            input_err(
                DiagnosticCode::EngineError,
                "WinRT gamepad worker channel closed",
            )
        })?;
        rrx.recv()
            .map_err(|_| {
                input_err(
                    DiagnosticCode::EngineError,
                    "WinRT gamepad worker dropped reply",
                )
            })?
            .map_err(|msg| input_err(DiagnosticCode::EngineError, msg))
    }
}

enum WindowsPadBackend {
    WinRt(WinRtInjectorWorker),
    Vigem(VigemBackend),
}

struct WindowsVirtualGamepad {
    backend: WindowsPadBackend,
    state: PadState,
}

impl WindowsVirtualGamepad {
    fn try_init() -> Result<Self, GameDiagnostic> {
        let winrt_err = match WinRtInjectorWorker::try_spawn() {
            Ok(worker) => {
                return Ok(Self {
                    backend: WindowsPadBackend::WinRt(worker),
                    state: PadState::default(),
                });
            }
            Err(e) => e,
        };

        match VigemBackend::try_init() {
            Ok(vigem) => Ok(Self {
                backend: WindowsPadBackend::Vigem(vigem),
                state: PadState::default(),
            }),
            Err(vigem_err) => Err(input_err(
                DiagnosticCode::Unsupported,
                format!(
                    "Windows OS gamepad synthesis unavailable ({winrt_err}; {vigem_err}). Run elevated for built-in Windows InputInjector or install ViGEmBus for unelevated XInput."
                ),
            )),
        }
    }

    fn flush(&self) -> Result<(), GameDiagnostic> {
        match &self.backend {
            WindowsPadBackend::WinRt(worker) => worker.send(self.state),
            WindowsPadBackend::Vigem(v) => v.send(&self.state),
        }
    }
}

fn with_windows_gamepad<F>(f: F) -> Result<(), GameDiagnostic>
where
    F: FnOnce(&mut WindowsVirtualGamepad) -> Result<(), GameDiagnostic>,
{
    static PAD: OnceLock<Mutex<Option<WindowsVirtualGamepad>>> = OnceLock::new();
    let lock = PAD.get_or_init(|| Mutex::new(None));
    let mut guard = lock
        .lock()
        .map_err(|_| input_err(DiagnosticCode::EngineError, "gamepad mutex poisoned"))?;
    if guard.is_none() {
        *guard = Some(WindowsVirtualGamepad::try_init()?);
    }
    f(guard.as_mut().unwrap())
}

fn parse_win_gamepad_button(raw: &str) -> Option<GamepadButtons> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "a" | "south" | "cross" => Some(GamepadButtons::A),
        "b" | "east" | "circle" => Some(GamepadButtons::B),
        "x" | "west" | "square" => Some(GamepadButtons::X),
        "y" | "north" | "triangle" => Some(GamepadButtons::Y),
        "lb" | "l1" | "leftshoulder" | "left_bumper" => Some(GamepadButtons::LeftShoulder),
        "rb" | "r1" | "rightshoulder" | "right_bumper" => Some(GamepadButtons::RightShoulder),
        "start" | "menu" | "options" => Some(GamepadButtons::Menu),
        "select" | "back" | "view" | "share" => Some(GamepadButtons::View),
        "ls" | "l3" | "leftstick" | "left_stick" => Some(GamepadButtons::LeftThumbstick),
        "rs" | "r3" | "rightstick" | "right_stick" => Some(GamepadButtons::RightThumbstick),
        "dpad_up" | "up" => Some(GamepadButtons::DPadUp),
        "dpad_down" | "down" => Some(GamepadButtons::DPadDown),
        "dpad_left" | "left" => Some(GamepadButtons::DPadLeft),
        "dpad_right" | "right" => Some(GamepadButtons::DPadRight),
        _ => None,
    }
}

fn send_gamepad_button(button: &str, duration_ms: Option<u64>) -> Result<(), GameDiagnostic> {
    let lower = button.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "lt" | "l2" | "lefttrigger" | "left_trigger") {
        with_windows_gamepad(|pad| {
            pad.state.left_trigger = 1.0;
            pad.flush()
        })?;
        std::thread::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(MAX_HOLD_MS)));
        return with_windows_gamepad(|pad| {
            pad.state.left_trigger = 0.0;
            pad.flush()
        });
    }
    if matches!(lower.as_str(), "rt" | "r2" | "righttrigger" | "right_trigger") {
        with_windows_gamepad(|pad| {
            pad.state.right_trigger = 1.0;
            pad.flush()
        })?;
        std::thread::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(MAX_HOLD_MS)));
        return with_windows_gamepad(|pad| {
            pad.state.right_trigger = 0.0;
            pad.flush()
        });
    }
    let btn = parse_win_gamepad_button(button).ok_or_else(|| {
        input_err(
            DiagnosticCode::InvalidQuery,
            format!("unknown gamepad button '{button}'"),
        )
    })?;
    with_windows_gamepad(|pad| {
        pad.state.buttons |= btn.0;
        pad.flush()
    })?;
    std::thread::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(MAX_HOLD_MS)));
    with_windows_gamepad(|pad| {
        pad.state.buttons &= !btn.0;
        pad.flush()
    })
}

fn send_gamepad_axis(
    axis: &str,
    value: f32,
    duration_ms: Option<u64>,
) -> Result<(), GameDiagnostic> {
    let key = axis.trim().to_ascii_lowercase();
    let set_val = |raw_v: f32| -> Result<(), GameDiagnostic> {
        let v = f64::from(raw_v.clamp(-1.0, 1.0));
        with_windows_gamepad(|pad| {
            match key.as_str() {
                "lx" | "left_x" | "leftx" | "left_stick_x" => pad.state.left_x = v,
                "ly" | "left_y" | "lefty" | "left_stick_y" => pad.state.left_y = v,
                "rx" | "right_x" | "rightx" | "right_stick_x" => pad.state.right_x = v,
                "ry" | "right_y" | "righty" | "right_stick_y" => pad.state.right_y = v,
                "lt" | "l2" | "left_trigger" | "lefttrigger" => {
                    pad.state.left_trigger = v.clamp(0.0, 1.0)
                }
                "rt" | "r2" | "right_trigger" | "righttrigger" => {
                    pad.state.right_trigger = v.clamp(0.0, 1.0)
                }
                _ => {
                    return Err(input_err(
                        DiagnosticCode::InvalidQuery,
                        format!("unknown gamepad axis '{axis}'"),
                    ));
                }
            }
            pad.flush()
        })
    };
    set_val(value)?;
    if let Some(ms) = duration_ms.filter(|&d| d > 0) {
        std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
        set_val(0.0)?;
    }
    Ok(())
}
