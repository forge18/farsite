//! Linux OS synthetic input provider via a persistent kernel `/dev/uinput` device
//! (keyboard, chords, absolute mouse click, relative 3D deltas, and virtual gamepad with
//! configured `UI_ABS_SETUP` ranges).
#![allow(unsafe_code)]

use crate::keymap::{MouseButton, key_to_linux_evdev};
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, InputEvent};
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::unix::io::AsRawFd;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const EV_ABS: u16 = 0x03;
const SYN_REPORT: u16 = 0;

const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;
const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;

// Linux <linux/uinput.h> ioctl request codes (x86_64 & aarch64).
const UI_DEV_CREATE: usize = 0x5501;
const UI_DEV_DESTROY: usize = 0x5502;
const UI_DEV_SETUP: usize = 0x405c_5503;
const UI_ABS_SETUP: usize = 0x401c_5504;
const UI_SET_EVBIT: usize = 0x4004_5564;
const UI_SET_KEYBIT: usize = 0x4004_5565;
const UI_SET_RELBIT: usize = 0x4004_5566;
const UI_SET_ABSBIT: usize = 0x4004_5567;
const BUS_VIRTUAL: u16 = 0x06;
const MAX_HOLD_MS: u64 = 5_000;

#[repr(C)]
struct InputId {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
}

#[repr(C)]
struct UinputSetup {
    id: InputId,
    name: [u8; 80],
    ff_effects_max: u32,
}

#[repr(C)]
struct InputAbsInfo {
    value: i32,
    minimum: i32,
    maximum: i32,
    fuzz: i32,
    flat: i32,
    resolution: i32,
}

#[repr(C)]
struct UinputAbsSetup {
    code: u16,
    _pad: u16,
    absinfo: InputAbsInfo,
}

#[repr(C)]
struct LinuxInputEvent {
    tv_sec: isize,
    tv_usec: isize,
    ev_type: u16,
    code: u16,
    value: i32,
}

unsafe extern "C" {
    fn ioctl(fd: i32, request: usize, ...) -> i32;
}

struct PersistentUinput {
    file: File,
}

impl Drop for PersistentUinput {
    fn drop(&mut self) {
        // SAFETY: Destroys our persistent virtual uinput device cleanly on process exit.
        unsafe {
            let _ = ioctl(self.file.as_raw_fd(), UI_DEV_DESTROY);
        }
    }
}

static SHARED_UINPUT: OnceLock<Mutex<Option<PersistentUinput>>> = OnceLock::new();

fn input_err(code: DiagnosticCode, msg: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: msg.into(),
        target: None,
    }
}

fn write_ev(file: &mut File, ev_type: u16, code: u16, value: i32) -> Result<(), GameDiagnostic> {
    let ev = LinuxInputEvent {
        tv_sec: 0,
        tv_usec: 0,
        ev_type,
        code,
        value,
    };
    // SAFETY: `LinuxInputEvent` is a plain C-layout struct; `bytes` views its initialized memory.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&ev as *const LinuxInputEvent).cast::<u8>(),
            std::mem::size_of::<LinuxInputEvent>(),
        )
    };
    file.write_all(bytes)
        .map_err(|e| input_err(DiagnosticCode::EngineError, format!("uinput write: {e}")))
}

fn sync_ev(file: &mut File) -> Result<(), GameDiagnostic> {
    write_ev(file, EV_SYN, SYN_REPORT, 0)
}

fn setup_abs_axis(fd: i32, code: u16, min: i32, max: i32) {
    let abs = UinputAbsSetup {
        code,
        _pad: 0,
        absinfo: InputAbsInfo {
            value: 0,
            minimum: min,
            maximum: max,
            fuzz: 0,
            flat: 0,
            resolution: 0,
        },
    };
    // SAFETY: Standard Linux `UI_SET_ABSBIT` + `UI_ABS_SETUP` ioctl sequence.
    unsafe {
        let _ = ioctl(fd, UI_SET_ABSBIT, usize::from(code));
        let _ = ioctl(fd, UI_ABS_SETUP, (&abs as *const UinputAbsSetup).cast::<c_void>());
    }
}

fn create_kb_mouse_uinput() -> Result<PersistentUinput, GameDiagnostic> {
    let file = OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| {
            input_err(
                DiagnosticCode::Unsupported,
                format!("cannot open /dev/uinput ({e}); add user to input/uinput udev group"),
            )
        })?;
    let fd = file.as_raw_fd();
    // UI_SET_PROPBIT = _IOW('U', 110, int) = 0x4004_556e, INPUT_PROP_DIRECT = 0x01
    const UI_SET_PROPBIT: usize = 0x4004_556e;
    const INPUT_PROP_DIRECT: usize = 0x01;

    // SAFETY: Dedicated keyboard + pointer uinput device (separate from virtual gamepad axes).
    unsafe {
        let _ = ioctl(fd, UI_SET_EVBIT, usize::from(EV_KEY));
        let _ = ioctl(fd, UI_SET_EVBIT, usize::from(EV_REL));
        let _ = ioctl(fd, UI_SET_EVBIT, usize::from(EV_ABS));
        let _ = ioctl(fd, UI_SET_PROPBIT, INPUT_PROP_DIRECT);
        for code in 1usize..=127 {
            let _ = ioctl(fd, UI_SET_KEYBIT, code);
        }
        for btn in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
            let _ = ioctl(fd, UI_SET_KEYBIT, usize::from(btn));
        }
        let _ = ioctl(fd, UI_SET_RELBIT, usize::from(REL_X));
        let _ = ioctl(fd, UI_SET_RELBIT, usize::from(REL_Y));
        let _ = ioctl(fd, UI_SET_RELBIT, usize::from(REL_WHEEL));
        let _ = ioctl(fd, UI_SET_RELBIT, usize::from(REL_HWHEEL));
    }
    setup_abs_axis(fd, ABS_X, 0, 65535);
    setup_abs_axis(fd, ABS_Y, 0, 65535);

    let mut name = [0u8; 80];
    let label = b"farsite-game virtual keyboard/pointer";
    name[..label.len()].copy_from_slice(label);
    let setup = UinputSetup {
        id: InputId {
            bustype: BUS_VIRTUAL,
            vendor: 0x1234,
            product: 0x5678,
            version: 1,
        },
        name,
        ff_effects_max: 0,
    };
    unsafe {
        if ioctl(fd, UI_DEV_SETUP, (&setup as *const UinputSetup).cast::<c_void>()) < 0 {
            return Err(input_err(DiagnosticCode::EngineError, "uinput UI_DEV_SETUP failed"));
        }
        if ioctl(fd, UI_DEV_CREATE) < 0 {
            return Err(input_err(DiagnosticCode::EngineError, "uinput UI_DEV_CREATE failed"));
        }
    }
    std::thread::sleep(Duration::from_millis(50));
    Ok(PersistentUinput { file })
}

fn create_gamepad_uinput() -> Result<PersistentUinput, GameDiagnostic> {
    let file = OpenOptions::new()
        .write(true)
        .open("/dev/uinput")
        .map_err(|e| {
            input_err(
                DiagnosticCode::Unsupported,
                format!("cannot open /dev/uinput ({e}); add user to input/uinput udev group"),
            )
        })?;
    let fd = file.as_raw_fd();

    // SAFETY: Dedicated virtual gamepad uinput device so thumbstick axes never collide with pointer.
    unsafe {
        let _ = ioctl(fd, UI_SET_EVBIT, usize::from(EV_KEY));
        let _ = ioctl(fd, UI_SET_EVBIT, usize::from(EV_ABS));
        for btn in [
            BTN_SOUTH, BTN_EAST, BTN_NORTH, BTN_WEST, BTN_TL, BTN_TR, BTN_SELECT, BTN_START,
        ] {
            let _ = ioctl(fd, UI_SET_KEYBIT, usize::from(btn));
        }
    }
    setup_abs_axis(fd, ABS_X, -32767, 32767);
    setup_abs_axis(fd, ABS_Y, -32767, 32767);
    setup_abs_axis(fd, ABS_Z, 0, 32767);
    setup_abs_axis(fd, ABS_RX, -32767, 32767);
    setup_abs_axis(fd, ABS_RY, -32767, 32767);
    setup_abs_axis(fd, ABS_RZ, 0, 32767);

    let mut name = [0u8; 80];
    let label = b"farsite-game virtual gamepad";
    name[..label.len()].copy_from_slice(label);
    let setup = UinputSetup {
        id: InputId {
            bustype: BUS_VIRTUAL,
            vendor: 0x045e,
            product: 0x028e,
            version: 1,
        },
        name,
        ff_effects_max: 0,
    };
    unsafe {
        if ioctl(fd, UI_DEV_SETUP, (&setup as *const UinputSetup).cast::<c_void>()) < 0 {
            return Err(input_err(DiagnosticCode::EngineError, "uinput gamepad UI_DEV_SETUP failed"));
        }
        if ioctl(fd, UI_DEV_CREATE) < 0 {
            return Err(input_err(DiagnosticCode::EngineError, "uinput gamepad UI_DEV_CREATE failed"));
        }
    }
    std::thread::sleep(Duration::from_millis(50));
    Ok(PersistentUinput { file })
}

static SHARED_GAMEPAD_UINPUT: OnceLock<Mutex<Option<PersistentUinput>>> = OnceLock::new();

fn with_uinput<T>(f: impl FnOnce(&mut File) -> Result<T, GameDiagnostic>) -> Result<T, GameDiagnostic> {
    let lock = SHARED_UINPUT.get_or_init(|| Mutex::new(None));
    let mut guard = lock
        .lock()
        .map_err(|_| input_err(DiagnosticCode::EngineError, "uinput mutex poisoned"))?;
    if guard.is_none() {
        *guard = Some(create_kb_mouse_uinput()?);
    }
    f(&mut guard.as_mut().unwrap().file)
}

fn with_gamepad_uinput<T>(
    f: impl FnOnce(&mut File) -> Result<T, GameDiagnostic>,
) -> Result<T, GameDiagnostic> {
    let lock = SHARED_GAMEPAD_UINPUT.get_or_init(|| Mutex::new(None));
    let mut guard = lock
        .lock()
        .map_err(|_| input_err(DiagnosticCode::EngineError, "uinput gamepad mutex poisoned"))?;
    if guard.is_none() {
        *guard = Some(create_gamepad_uinput()?);
    }
    f(&mut guard.as_mut().unwrap().file)
}

fn gamepad_button_code(name: &str) -> Option<u16> {
    match name.trim().to_ascii_lowercase().as_str() {
        "a" | "south" | "cross" => Some(BTN_SOUTH),
        "b" | "east" | "circle" => Some(BTN_EAST),
        "x" | "west" | "square" => Some(BTN_WEST),
        "y" | "north" | "triangle" => Some(BTN_NORTH),
        "lb" | "l1" | "tl" => Some(BTN_TL),
        "rb" | "r1" | "tr" => Some(BTN_TR),
        "start" | "menu" => Some(BTN_START),
        "select" | "back" | "view" => Some(BTN_SELECT),
        _ => None,
    }
}

fn gamepad_axis_code(name: &str) -> Option<u16> {
    match name.trim().to_ascii_lowercase().as_str() {
        "lx" | "left_x" | "x" => Some(ABS_X),
        "ly" | "left_y" | "y" => Some(ABS_Y),
        "lt" | "left_trigger" | "z" => Some(ABS_Z),
        "rx" | "right_x" => Some(ABS_RX),
        "ry" | "right_y" => Some(ABS_RY),
        "rt" | "right_trigger" | "rz" => Some(ABS_RZ),
        _ => None,
    }
}

fn linux_abs_coords(x: f32, y: f32) -> (i32, i32) {
    let (sw, sh) = std::env::var("FARSITE_LINUX_SCREEN_SIZE")
        .ok()
        .and_then(|s| {
            let (w, h) = s.split_once('x').or_else(|| s.split_once('X'))?;
            Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
        })
        .filter(|&(w, h)| w > 0.0 && h > 0.0)
        .unwrap_or((1920.0, 1080.0));
    let abs_x = ((x / sw) * 65535.0).clamp(0.0, 65535.0).round() as i32;
    let abs_y = ((y / sh) * 65535.0).clamp(0.0, 65535.0).round() as i32;
    (abs_x, abs_y)
}

pub fn send_input(_pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic> {
    match event {
        InputEvent::KeyPress { key, duration_ms } => {
            let code = key_to_linux_evdev(key)
                .ok_or_else(|| input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'")))?;
            with_uinput(|dev| {
                write_ev(dev, EV_KEY, code, 1)?;
                sync_ev(dev)
            })?;
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            with_uinput(|dev| {
                write_ev(dev, EV_KEY, code, 0)?;
                sync_ev(dev)
            })
        }
        InputEvent::KeyDown { key } => {
            let code = key_to_linux_evdev(key)
                .ok_or_else(|| input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'")))?;
            with_uinput(|dev| {
                write_ev(dev, EV_KEY, code, 1)?;
                sync_ev(dev)
            })
        }
        InputEvent::KeyUp { key } => {
            let code = key_to_linux_evdev(key)
                .ok_or_else(|| input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'")))?;
            with_uinput(|dev| {
                write_ev(dev, EV_KEY, code, 0)?;
                sync_ev(dev)
            })
        }
        InputEvent::TextType { text } => {
            for ch in text.chars() {
                let s = if ch == ' ' {
                    "space".to_string()
                } else if ch == '\n' {
                    "enter".to_string()
                } else if ch == '\t' {
                    "tab".to_string()
                } else {
                    ch.to_ascii_lowercase().to_string()
                };
                if let Some(code) = key_to_linux_evdev(&s) {
                    let need_shift = ch.is_ascii_uppercase();
                    with_uinput(|dev| {
                        if need_shift {
                            write_ev(dev, EV_KEY, 42, 1)?;
                        }
                        write_ev(dev, EV_KEY, code, 1)?;
                        sync_ev(dev)?;
                        write_ev(dev, EV_KEY, code, 0)?;
                        if need_shift {
                            write_ev(dev, EV_KEY, 42, 0)?;
                        }
                        sync_ev(dev)
                    })?;
                }
            }
            Ok(())
        }
        InputEvent::MouseMove { x, y } => {
            let (abs_x, abs_y) = linux_abs_coords(*x, *y);
            with_uinput(|dev| {
                write_ev(dev, EV_ABS, ABS_X, abs_x)?;
                write_ev(dev, EV_ABS, ABS_Y, abs_y)?;
                sync_ev(dev)
            })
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
                input_err(DiagnosticCode::InvalidQuery, format!("unknown mouse button '{button}'"))
            })?;
            let code = match btn {
                MouseButton::Left => BTN_LEFT,
                MouseButton::Right => BTN_RIGHT,
                MouseButton::Middle => BTN_MIDDLE,
            };
            let (x0, y0) = linux_abs_coords(*from_x, *from_y);
            with_uinput(|dev| {
                write_ev(dev, EV_ABS, ABS_X, x0)?;
                write_ev(dev, EV_ABS, ABS_Y, y0)?;
                sync_ev(dev)?;
                write_ev(dev, EV_KEY, code, 1)?;
                sync_ev(dev)
            })?;
            let steps = 8usize;
            let step_ms = duration_ms.unwrap_or(160).min(MAX_HOLD_MS) / (steps as u64);
            for i in 1..=steps {
                if step_ms > 0 {
                    std::thread::sleep(Duration::from_millis(step_ms));
                }
                let t = i as f32 / steps as f32;
                let (ax, ay) = linux_abs_coords(
                    *from_x + (*to_x - *from_x) * t,
                    *from_y + (*to_y - *from_y) * t,
                );
                with_uinput(|dev| {
                    write_ev(dev, EV_ABS, ABS_X, ax)?;
                    write_ev(dev, EV_ABS, ABS_Y, ay)?;
                    sync_ev(dev)
                })?;
            }
            with_uinput(|dev| {
                write_ev(dev, EV_KEY, code, 0)?;
                sync_ev(dev)
            })
        }
        InputEvent::MouseScroll { dx, dy, x, y } => {
            if let (Some(mx), Some(my)) = (*x, *y) {
                let (ax, ay) = linux_abs_coords(mx, my);
                with_uinput(|dev| {
                    write_ev(dev, EV_ABS, ABS_X, ax)?;
                    write_ev(dev, EV_ABS, ABS_Y, ay)?;
                    sync_ev(dev)
                })?;
            }
            with_uinput(|dev| {
                if dy.abs() > f32::EPSILON {
                    write_ev(dev, EV_REL, REL_WHEEL, dy.round() as i32)?;
                }
                if dx.abs() > f32::EPSILON {
                    write_ev(dev, EV_REL, REL_HWHEEL, dx.round() as i32)?;
                }
                sync_ev(dev)
            })
        }
        InputEvent::KeyChord { keys, duration_ms } => {
            if keys.is_empty() {
                return Err(input_err(DiagnosticCode::InvalidQuery, "empty key chord"));
            }
            let mut codes = Vec::with_capacity(keys.len());
            for k in keys {
                codes.push(key_to_linux_evdev(k).ok_or_else(|| {
                    input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{k}'"))
                })?);
            }
            with_uinput(|dev| {
                for &c in &codes {
                    write_ev(dev, EV_KEY, c, 1)?;
                }
                sync_ev(dev)
            })?;
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            with_uinput(|dev| {
                for &c in codes.iter().rev() {
                    write_ev(dev, EV_KEY, c, 0)?;
                }
                sync_ev(dev)
            })
        }
        InputEvent::MouseClick { x, y, button } => {
            let btn = MouseButton::parse(button).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown mouse button '{button}'"))
            })?;
            let code = match btn {
                MouseButton::Left => BTN_LEFT,
                MouseButton::Right => BTN_RIGHT,
                MouseButton::Middle => BTN_MIDDLE,
            };
            // Normalize against display extents (configurable via FARSITE_LINUX_SCREEN_SIZE=WxH,
            // defaulting to 1920x1080) onto the dedicated 0..=65535 INPUT_PROP_DIRECT pointer.
            let (sw, sh) = std::env::var("FARSITE_LINUX_SCREEN_SIZE")
                .ok()
                .and_then(|s| {
                    let (w, h) = s.split_once('x').or_else(|| s.split_once('X'))?;
                    Some((w.parse::<f32>().ok()?, h.parse::<f32>().ok()?))
                })
                .filter(|&(w, h)| w > 0.0 && h > 0.0)
                .unwrap_or((1920.0, 1080.0));
            let abs_x = ((*x / sw) * 65535.0).clamp(0.0, 65535.0).round() as i32;
            let abs_y = ((*y / sh) * 65535.0).clamp(0.0, 65535.0).round() as i32;
            with_uinput(|dev| {
                write_ev(dev, EV_ABS, ABS_X, abs_x)?;
                write_ev(dev, EV_ABS, ABS_Y, abs_y)?;
                sync_ev(dev)?;
                write_ev(dev, EV_KEY, code, 1)?;
                sync_ev(dev)?;
                write_ev(dev, EV_KEY, code, 0)?;
                sync_ev(dev)
            })
        }
        InputEvent::MouseDelta { dx, dy } => with_uinput(|dev| {
            write_ev(dev, EV_REL, REL_X, dx.round() as i32)?;
            write_ev(dev, EV_REL, REL_Y, dy.round() as i32)?;
            sync_ev(dev)
        }),
        InputEvent::GamepadButton { button, duration_ms } => {
            let code = gamepad_button_code(button).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown gamepad button '{button}'"))
            })?;
            with_gamepad_uinput(|dev| {
                write_ev(dev, EV_KEY, code, 1)?;
                sync_ev(dev)
            })?;
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
            }
            with_gamepad_uinput(|dev| {
                write_ev(dev, EV_KEY, code, 0)?;
                sync_ev(dev)
            })
        }
        InputEvent::GamepadAxis { axis, value, duration_ms } => {
            let code = gamepad_axis_code(axis).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown gamepad axis '{axis}'"))
            })?;
            let scaled = if matches!(code, ABS_Z | ABS_RZ) {
                (value.clamp(0.0, 1.0) * 32767.0).round() as i32
            } else {
                (value.clamp(-1.0, 1.0) * 32767.0).round() as i32
            };
            with_gamepad_uinput(|dev| {
                write_ev(dev, EV_ABS, code, scaled)?;
                sync_ev(dev)
            })?;
            if let Some(ms) = duration_ms.filter(|&d| d > 0) {
                std::thread::sleep(Duration::from_millis(ms.min(MAX_HOLD_MS)));
                with_gamepad_uinput(|dev| {
                    write_ev(dev, EV_ABS, code, 0)?;
                    sync_ev(dev)
                })?;
            }
            Ok(())
        }
        InputEvent::GamepadState {
            axes,
            buttons,
            duration_ms,
        } => {
            let mut axis_codes = Vec::with_capacity(axes.len());
            for (axis, value) in axes {
                let code = gamepad_axis_code(axis).ok_or_else(|| {
                    input_err(
                        DiagnosticCode::InvalidQuery,
                        format!("unknown gamepad axis '{axis}'"),
                    )
                })?;
                let scaled = if matches!(code, ABS_Z | ABS_RZ) {
                    (value.clamp(0.0, 1.0) * 32767.0).round() as i32
                } else {
                    (value.clamp(-1.0, 1.0) * 32767.0).round() as i32
                };
                axis_codes.push((code, scaled));
            }
            let mut btn_codes = Vec::with_capacity(buttons.len());
            for button in buttons {
                let code = gamepad_button_code(button).ok_or_else(|| {
                    input_err(
                        DiagnosticCode::InvalidQuery,
                        format!("unknown gamepad button '{button}'"),
                    )
                })?;
                btn_codes.push(code);
            }
            with_gamepad_uinput(|dev| {
                for &(code, scaled) in &axis_codes {
                    write_ev(dev, EV_ABS, code, scaled)?;
                }
                for &code in &btn_codes {
                    write_ev(dev, EV_KEY, code, 1)?;
                }
                sync_ev(dev)
            })?;
            let ms = duration_ms.unwrap_or(50).min(MAX_HOLD_MS);
            if ms > 0 {
                std::thread::sleep(Duration::from_millis(ms));
            }
            with_gamepad_uinput(|dev| {
                for &code in &btn_codes {
                    write_ev(dev, EV_KEY, code, 0)?;
                }
                for &(code, _) in &axis_codes {
                    write_ev(dev, EV_ABS, code, 0)?;
                }
                sync_ev(dev)
            })?;
            Ok(())
        }
    }
}
