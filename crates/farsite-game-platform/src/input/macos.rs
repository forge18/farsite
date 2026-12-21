//! macOS synthetic keyboard/mouse (`CGEvent`) and virtual gamepad input provider
//! (`IOKit` `IOHIDUserDevice` with optional `FARSITE_MACOS_GAMEPAD_SOCKET` broker fallback).
#![allow(unsafe_code)]

use crate::keymap::{MouseButton, key_to_macos_vk};
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, InputEvent};
use std::ffi::{c_char, c_int, c_void};
use std::io::Write;
use std::os::unix::net::UnixStream;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

type CGEventRef = *const c_void;

const K_CG_HID_EVENT_TAP: u32 = 0;
const K_CG_EVENT_LEFT_MOUSE_DOWN: u32 = 1;
const K_CG_EVENT_LEFT_MOUSE_UP: u32 = 2;
const K_CG_EVENT_RIGHT_MOUSE_DOWN: u32 = 3;
const K_CG_EVENT_RIGHT_MOUSE_UP: u32 = 4;
const K_CG_EVENT_MOUSE_MOVED: u32 = 5;
const K_CG_EVENT_LEFT_MOUSE_DRAGGED: u32 = 6;
const K_CG_EVENT_RIGHT_MOUSE_DRAGGED: u32 = 7;
const K_CG_EVENT_OTHER_MOUSE_DOWN: u32 = 25;
const K_CG_EVENT_OTHER_MOUSE_UP: u32 = 26;
const K_CG_EVENT_OTHER_MOUSE_DRAGGED: u32 = 27;
const K_CG_SCROLL_EVENT_UNIT_PIXEL: u32 = 0;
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
    fn CGEventCreate(source: *const c_void) -> CGEventRef;
    fn CGEventGetLocation(event: CGEventRef) -> CGPoint;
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
    fn CGEventCreateScrollWheelEvent(
        source: *const c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
    ) -> CGEventRef;
    fn CGEventKeyboardSetUnicodeString(
        event: CGEventRef,
        string_length: usize,
        unicode_string: *const u16,
    );
    fn CGEventSetIntegerValueField(event: CGEventRef, field: u32, value: i64);
    fn CGEventPost(tap: u32, event: CGEventRef);
    fn CGEventPostToPid(pid: i32, event: CGEventRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFAllocatorDefault: *const c_void;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRelease(cf: *const c_void);
    fn CFDictionaryCreateMutable(
        allocator: *const c_void,
        capacity: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> *mut c_void;
    fn CFDictionarySetValue(dict: *mut c_void, key: *const c_void, value: *const c_void);
    fn CFStringCreateWithCString(
        alloc: *const c_void,
        c_str: *const c_char,
        encoding: u32,
    ) -> *const c_void;
    fn CFDataCreate(alloc: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
    fn CFNumberCreate(
        alloc: *const c_void,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> *const c_void;
}

unsafe extern "C" {
    fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> *mut c_void;
    fn dispatch_release(object: *mut c_void);
    fn mach_absolute_time() -> u64;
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
        InputEvent::KeyDown { key } => {
            let vk = key_to_macos_vk(key).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'"))
            })?;
            post_key(pid, vk, true)
        }
        InputEvent::KeyUp { key } => {
            let vk = key_to_macos_vk(key).ok_or_else(|| {
                input_err(DiagnosticCode::InvalidQuery, format!("unknown key '{key}'"))
            })?;
            post_key(pid, vk, false)
        }
        InputEvent::TextType { text } => {
            for ch in text.chars() {
                let mut u16buf = [0u16; 2];
                let encoded = ch.encode_utf16(&mut u16buf);
                let down = EventGuard::new(unsafe {
                    CGEventCreateKeyboardEvent(std::ptr::null(), 0, true)
                })?;
                unsafe {
                    CGEventKeyboardSetUnicodeString(down.0, encoded.len(), encoded.as_ptr());
                }
                down.post(pid);
                let up = EventGuard::new(unsafe {
                    CGEventCreateKeyboardEvent(std::ptr::null(), 0, false)
                })?;
                unsafe {
                    CGEventKeyboardSetUnicodeString(up.0, encoded.len(), encoded.as_ptr());
                }
                up.post(pid);
            }
            Ok(())
        }
        InputEvent::MouseMove { x, y } => {
            let pt = CGPoint {
                x: f64::from(*x),
                y: f64::from(*y),
            };
            let mv = EventGuard::new(unsafe {
                CGEventCreateMouseEvent(
                    std::ptr::null(),
                    K_CG_EVENT_MOUSE_MOVED,
                    pt,
                    K_CG_MOUSE_BUTTON_LEFT,
                )
            })?;
            mv.post_hid();
            Ok(())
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
            let (down_ty, drag_ty, up_ty, cg_btn) = match btn {
                MouseButton::Left => (
                    K_CG_EVENT_LEFT_MOUSE_DOWN,
                    K_CG_EVENT_LEFT_MOUSE_DRAGGED,
                    K_CG_EVENT_LEFT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_LEFT,
                ),
                MouseButton::Right => (
                    K_CG_EVENT_RIGHT_MOUSE_DOWN,
                    K_CG_EVENT_RIGHT_MOUSE_DRAGGED,
                    K_CG_EVENT_RIGHT_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_RIGHT,
                ),
                MouseButton::Middle => (
                    K_CG_EVENT_OTHER_MOUSE_DOWN,
                    K_CG_EVENT_OTHER_MOUSE_DRAGGED,
                    K_CG_EVENT_OTHER_MOUSE_UP,
                    K_CG_MOUSE_BUTTON_CENTER,
                ),
            };
            let p0 = CGPoint {
                x: f64::from(*from_x),
                y: f64::from(*from_y),
            };
            let down = EventGuard::new(unsafe {
                CGEventCreateMouseEvent(std::ptr::null(), down_ty, p0, cg_btn)
            })?;
            down.post_hid();
            let steps = 8usize;
            let step_ms = duration_ms.unwrap_or(160).min(MAX_HOLD_MS) / (steps as u64);
            for i in 1..=steps {
                if step_ms > 0 {
                    std::thread::sleep(Duration::from_millis(step_ms));
                }
                let t = i as f64 / steps as f64;
                let pt = CGPoint {
                    x: f64::from(*from_x) + (f64::from(*to_x) - f64::from(*from_x)) * t,
                    y: f64::from(*from_y) + (f64::from(*to_y) - f64::from(*from_y)) * t,
                };
                let dr = EventGuard::new(unsafe {
                    CGEventCreateMouseEvent(std::ptr::null(), drag_ty, pt, cg_btn)
                })?;
                dr.post_hid();
            }
            let p1 = CGPoint {
                x: f64::from(*to_x),
                y: f64::from(*to_y),
            };
            let up = EventGuard::new(unsafe {
                CGEventCreateMouseEvent(std::ptr::null(), up_ty, p1, cg_btn)
            })?;
            up.post_hid();
            Ok(())
        }
        InputEvent::MouseScroll { dx, dy, x, y } => {
            if let (Some(mx), Some(my)) = (*x, *y) {
                let pt = CGPoint {
                    x: f64::from(mx),
                    y: f64::from(my),
                };
                let mv = EventGuard::new(unsafe {
                    CGEventCreateMouseEvent(
                        std::ptr::null(),
                        K_CG_EVENT_MOUSE_MOVED,
                        pt,
                        K_CG_MOUSE_BUTTON_LEFT,
                    )
                })?;
                mv.post_hid();
            }
            let ev = EventGuard::new(unsafe {
                CGEventCreateScrollWheelEvent(
                    std::ptr::null(),
                    K_CG_SCROLL_EVENT_UNIT_PIXEL,
                    2,
                    dy.round() as i32,
                    dx.round() as i32,
                )
            })?;
            ev.post_hid();
            Ok(())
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
            // Query current cursor location so relative delta moves don't jump the pointer to (0, 0).
            let pt = unsafe {
                let probe = CGEventCreate(std::ptr::null());
                if probe.is_null() {
                    CGPoint { x: 0.0, y: 0.0 }
                } else {
                    let loc = CGEventGetLocation(probe);
                    CFRelease(probe);
                    loc
                }
            };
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

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const RTLD_LAZY: c_int = 1;

// Standard USB/HID Gamepad report descriptor matching our 12-byte report:
// [buttons: u16 LE (16 bits), lt: u8, rt: u8, lx: i16 LE, ly: i16 LE, rx: i16 LE, ry: i16 LE]
const GAMEPAD_HID_DESCRIPTOR: &[u8] = &[
    0x05, 0x01, // Usage Page (Generic Desktop)
    0x09, 0x05, // Usage (Game Pad)
    0xA1, 0x01, // Collection (Application)
    // 16 digital buttons (u16 LE)
    0x05, 0x09, //   Usage Page (Button)
    0x19, 0x01, //   Usage Minimum (Button 1)
    0x29, 0x10, //   Usage Maximum (Button 16)
    0x15, 0x00, //   Logical Minimum (0)
    0x25, 0x01, //   Logical Maximum (1)
    0x75, 0x01, //   Report Size (1)
    0x95, 0x10, //   Report Count (16)
    0x81, 0x02, //   Input (Data,Var,Abs)
    // 2 analog triggers: Z (LT), Rz (RT) (u8 each)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x32, //   Usage (Z)
    0x09, 0x35, //   Usage (Rz)
    0x15, 0x00, //   Logical Minimum (0)
    0x26, 0xFF, 0x00, // Logical Maximum (255)
    0x75, 0x08, //   Report Size (8)
    0x95, 0x02, //   Report Count (2)
    0x81, 0x02, //   Input (Data,Var,Abs)
    // 4 analog stick axes: X, Y, Rx, Ry (i16 LE each)
    0x05, 0x01, //   Usage Page (Generic Desktop)
    0x09, 0x30, //   Usage (X)
    0x09, 0x31, //   Usage (Y)
    0x09, 0x33, //   Usage (Rx)
    0x09, 0x34, //   Usage (Ry)
    0x16, 0x01, 0x80, // Logical Minimum (-32767)
    0x26, 0xFF, 0x7F, // Logical Maximum (32767)
    0x75, 0x10, //   Report Size (16)
    0x95, 0x04, //   Report Count (4)
    0x81, 0x02, //   Input (Data,Var,Abs)
    0xC0, // End Collection
];

type IoHidUserDeviceCreateFn =
    unsafe extern "C" fn(allocator: *const c_void, properties: *const c_void) -> *mut c_void;
type IoHidUserDeviceSetDispatchQueueFn =
    unsafe extern "C" fn(device: *mut c_void, queue: *mut c_void);
type IoHidUserDeviceActivateFn = unsafe extern "C" fn(device: *mut c_void);
type IoHidUserDeviceCancelFn = unsafe extern "C" fn(device: *mut c_void);
type IoHidUserDeviceHandleReportTsFn = unsafe extern "C" fn(
    device: *mut c_void,
    timestamp: u64,
    report: *const u8,
    report_len: isize,
) -> i32;

#[derive(Default, Clone, Copy)]
struct MacPadState {
    buttons: u16,
    lt: u8,
    rt: u8,
    lx: i16,
    ly: i16,
    rx: i16,
    ry: i16,
}

impl MacPadState {
    fn to_hid_report(self) -> [u8; 12] {
        let mut out = [0u8; 12];
        out[0..2].copy_from_slice(&self.buttons.to_le_bytes());
        out[2] = self.lt;
        out[3] = self.rt;
        out[4..6].copy_from_slice(&self.lx.to_le_bytes());
        out[6..8].copy_from_slice(&self.ly.to_le_bytes());
        out[8..10].copy_from_slice(&self.rx.to_le_bytes());
        out[10..12].copy_from_slice(&self.ry.to_le_bytes());
        out
    }
}

struct IoHidGamepad {
    iokit_lib: *mut c_void,
    queue: *mut c_void,
    device: *mut c_void,
    cancel_fn: Option<IoHidUserDeviceCancelFn>,
    handle_report: IoHidUserDeviceHandleReportTsFn,
}

// SAFETY: Serialized behind the process-global `Mutex<MacOsVirtualGamepad>`.
unsafe impl Send for IoHidGamepad {}

impl Drop for IoHidGamepad {
    fn drop(&mut self) {
        unsafe {
            if let Some(cancel) = self.cancel_fn
                && !self.device.is_null()
            {
                cancel(self.device);
            }
            if !self.device.is_null() {
                CFRelease(self.device.cast());
            }
            if !self.queue.is_null() {
                dispatch_release(self.queue);
            }
            if !self.iokit_lib.is_null() {
                dlclose(self.iokit_lib);
            }
        }
    }
}

impl IoHidGamepad {
    fn try_create() -> Result<Self, String> {
        // SAFETY: Dynamically opens system IOKit framework and resolves `IOHIDUserDevice` symbols.
        let iokit = unsafe {
            dlopen(
                c"/System/Library/Frameworks/IOKit.framework/IOKit".as_ptr(),
                RTLD_LAZY,
            )
        };
        if iokit.is_null() {
            return Err("failed to load IOKit.framework".into());
        }
        let create_sym = unsafe { dlsym(iokit, c"IOHIDUserDeviceCreate".as_ptr()) };
        let report_sym =
            unsafe { dlsym(iokit, c"IOHIDUserDeviceHandleReportWithTimeStamp".as_ptr()) };
        let set_q_sym = unsafe { dlsym(iokit, c"IOHIDUserDeviceSetDispatchQueue".as_ptr()) };
        let act_sym = unsafe { dlsym(iokit, c"IOHIDUserDeviceActivate".as_ptr()) };
        let cancel_sym = unsafe { dlsym(iokit, c"IOHIDUserDeviceCancel".as_ptr()) };
        if create_sym.is_null() || report_sym.is_null() || set_q_sym.is_null() || act_sym.is_null()
        {
            unsafe { dlclose(iokit) };
            return Err("IOHIDUserDevice symbols unavailable on this macOS version".into());
        }
        let create_fn: IoHidUserDeviceCreateFn = unsafe { std::mem::transmute(create_sym) };
        let handle_report: IoHidUserDeviceHandleReportTsFn =
            unsafe { std::mem::transmute(report_sym) };
        let set_queue_fn: IoHidUserDeviceSetDispatchQueueFn =
            unsafe { std::mem::transmute(set_q_sym) };
        let activate_fn: IoHidUserDeviceActivateFn = unsafe { std::mem::transmute(act_sym) };
        let cancel_fn: Option<IoHidUserDeviceCancelFn> = if cancel_sym.is_null() {
            None
        } else {
            Some(unsafe {
                std::mem::transmute::<*mut c_void, IoHidUserDeviceCancelFn>(cancel_sym)
            })
        };

        let props = unsafe {
            CFDictionaryCreateMutable(
                kCFAllocatorDefault,
                0,
                &kCFTypeDictionaryKeyCallBacks,
                &kCFTypeDictionaryValueCallBacks,
            )
        };
        if props.is_null() {
            unsafe { dlclose(iokit) };
            return Err("CFDictionaryCreateMutable failed".into());
        }

        let set_str = |key: &std::ffi::CStr, val: &std::ffi::CStr| unsafe {
            let k = CFStringCreateWithCString(
                kCFAllocatorDefault,
                key.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            let v = CFStringCreateWithCString(
                kCFAllocatorDefault,
                val.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            if !k.is_null() && !v.is_null() {
                CFDictionarySetValue(props, k, v);
            }
            if !k.is_null() {
                CFRelease(k);
            }
            if !v.is_null() {
                CFRelease(v);
            }
        };
        let set_i32 = |key: &std::ffi::CStr, val: i32| unsafe {
            let k = CFStringCreateWithCString(
                kCFAllocatorDefault,
                key.as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            let v = CFNumberCreate(
                kCFAllocatorDefault,
                K_CF_NUMBER_SINT32_TYPE,
                (&val as *const i32).cast(),
            );
            if !k.is_null() && !v.is_null() {
                CFDictionarySetValue(props, k, v);
            }
            if !k.is_null() {
                CFRelease(k);
            }
            if !v.is_null() {
                CFRelease(v);
            }
        };

        set_str(c"Product", c"Farsite Virtual Gamepad");
        set_str(c"Manufacturer", c"Farsite");
        set_i32(c"VendorID", 0x045e);
        set_i32(c"ProductID", 0x028e);

        unsafe {
            let k_desc = CFStringCreateWithCString(
                kCFAllocatorDefault,
                c"ReportDescriptor".as_ptr(),
                K_CF_STRING_ENCODING_UTF8,
            );
            let v_desc = CFDataCreate(
                kCFAllocatorDefault,
                GAMEPAD_HID_DESCRIPTOR.as_ptr(),
                GAMEPAD_HID_DESCRIPTOR.len() as isize,
            );
            if !k_desc.is_null() && !v_desc.is_null() {
                CFDictionarySetValue(props, k_desc, v_desc);
            }
            if !k_desc.is_null() {
                CFRelease(k_desc);
            }
            if !v_desc.is_null() {
                CFRelease(v_desc);
            }
        }

        let device = unsafe { create_fn(kCFAllocatorDefault, props.cast()) };
        unsafe { CFRelease(props.cast()) };
        if device.is_null() {
            unsafe { dlclose(iokit) };
            return Err(
                "IOHIDUserDeviceCreate returned null (requires com.apple.developer.hid.virtual.device entitlement)"
                    .into(),
            );
        }
        let queue =
            unsafe { dispatch_queue_create(c"dev.farsite.hid.gamepad".as_ptr(), std::ptr::null()) };
        if queue.is_null() {
            unsafe {
                CFRelease(device.cast());
                dlclose(iokit);
            }
            return Err("dispatch_queue_create failed for IOHIDUserDevice".into());
        }
        // SAFETY: Schedules the virtual HID device on a serial GCD queue and activates it so
        // `IOHIDUserDeviceHandleReportWithTimeStamp` publishes reports into IOKit.
        unsafe {
            set_queue_fn(device, queue);
            activate_fn(device);
        }
        Ok(Self {
            iokit_lib: iokit,
            queue,
            device,
            cancel_fn,
            handle_report,
        })
    }

    fn send(&self, state: MacPadState) -> Result<(), GameDiagnostic> {
        let report = state.to_hid_report();
        // SAFETY: `self.device` is a live `IOHIDUserDeviceRef` and `report` is a valid 12-byte buffer.
        let kr = unsafe {
            (self.handle_report)(
                self.device,
                mach_absolute_time(),
                report.as_ptr(),
                report.len() as isize,
            )
        };
        if kr == 0 {
            Ok(())
        } else {
            Err(input_err(
                DiagnosticCode::EngineError,
                format!("IOHIDUserDeviceHandleReportWithTimeStamp failed: kern_return={kr}"),
            ))
        }
    }
}

enum MacPadBackend {
    IoHid(IoHidGamepad),
    BrokerSocket(UnixStream),
}

struct MacOsVirtualGamepad {
    backend: MacPadBackend,
    state: MacPadState,
}

impl MacOsVirtualGamepad {
    fn try_init() -> Result<Self, GameDiagnostic> {
        let iohid_err = match IoHidGamepad::try_create() {
            Ok(dev) => {
                return Ok(Self {
                    backend: MacPadBackend::IoHid(dev),
                    state: MacPadState::default(),
                });
            }
            Err(e) => e,
        };

        if let Ok(sock_path) = std::env::var("FARSITE_MACOS_GAMEPAD_SOCKET")
            && !sock_path.trim().is_empty()
        {
            match UnixStream::connect(sock_path.trim()) {
                Ok(stream) => {
                    return Ok(Self {
                        backend: MacPadBackend::BrokerSocket(stream),
                        state: MacPadState::default(),
                    });
                }
                Err(e) => {
                    return Err(input_err(
                        DiagnosticCode::TransportError,
                        format!(
                            "macOS virtual gamepad unavailable ({iohid_err}; broker {sock_path}: {e})"
                        ),
                    ));
                }
            }
        }

        Err(input_err(
            DiagnosticCode::Unsupported,
            format!(
                "macOS OS virtual gamepad unavailable ({iohid_err}). Sign with com.apple.developer.hid.virtual.device, set FARSITE_MACOS_GAMEPAD_SOCKET to a signed virtual-HID broker, or use engine-native gamepad input (Unreal, Unity InputSystem, SDKs)."
            ),
        ))
    }

    fn flush(&mut self) -> Result<(), GameDiagnostic> {
        match &mut self.backend {
            MacPadBackend::IoHid(dev) => dev.send(self.state),
            MacPadBackend::BrokerSocket(stream) => {
                let line = format!(
                    "{{\"buttons\":{},\"lt\":{},\"rt\":{},\"lx\":{},\"ly\":{},\"rx\":{},\"ry\":{}}}\n",
                    self.state.buttons,
                    self.state.lt,
                    self.state.rt,
                    self.state.lx,
                    self.state.ly,
                    self.state.rx,
                    self.state.ry
                );
                stream.write_all(line.as_bytes()).map_err(|e| {
                    input_err(
                        DiagnosticCode::TransportError,
                        format!("write macOS gamepad broker socket: {e}"),
                    )
                })
            }
        }
    }
}

fn with_macos_gamepad<F>(f: F) -> Result<(), GameDiagnostic>
where
    F: FnOnce(&mut MacOsVirtualGamepad) -> Result<(), GameDiagnostic>,
{
    static PAD: OnceLock<Mutex<Option<MacOsVirtualGamepad>>> = OnceLock::new();
    let lock = PAD.get_or_init(|| Mutex::new(None));
    let mut guard = lock
        .lock()
        .map_err(|_| input_err(DiagnosticCode::EngineError, "gamepad mutex poisoned"))?;
    if guard.is_none() {
        *guard = Some(MacOsVirtualGamepad::try_init()?);
    }
    let res = f(guard.as_mut().unwrap());
    if let Err(ref diag) = res
        && diag.code == DiagnosticCode::TransportError
    {
        // Drop broken broker socket so the next call reconnects cleanly.
        *guard = None;
    }
    res
}

fn parse_mac_gamepad_button_bit(raw: &str) -> Option<u16> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "a" | "south" | "cross" => Some(1 << 0),
        "b" | "east" | "circle" => Some(1 << 1),
        "x" | "west" | "square" => Some(1 << 2),
        "y" | "north" | "triangle" => Some(1 << 3),
        "lb" | "l1" | "leftshoulder" | "left_bumper" => Some(1 << 4),
        "rb" | "r1" | "rightshoulder" | "right_bumper" => Some(1 << 5),
        "select" | "back" | "view" | "share" => Some(1 << 6),
        "start" | "menu" | "options" => Some(1 << 7),
        "ls" | "l3" | "leftstick" | "left_stick" => Some(1 << 8),
        "rs" | "r3" | "rightstick" | "right_stick" => Some(1 << 9),
        "dpad_up" | "up" => Some(1 << 10),
        "dpad_down" | "down" => Some(1 << 11),
        "dpad_left" | "left" => Some(1 << 12),
        "dpad_right" | "right" => Some(1 << 13),
        _ => None,
    }
}

fn send_gamepad_button(button: &str, duration_ms: Option<u64>) -> Result<(), GameDiagnostic> {
    let lower = button.trim().to_ascii_lowercase();
    if matches!(lower.as_str(), "lt" | "l2" | "lefttrigger" | "left_trigger") {
        with_macos_gamepad(|pad| {
            pad.state.lt = 255;
            pad.flush()
        })?;
        std::thread::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(MAX_HOLD_MS)));
        return with_macos_gamepad(|pad| {
            pad.state.lt = 0;
            pad.flush()
        });
    }
    if matches!(lower.as_str(), "rt" | "r2" | "righttrigger" | "right_trigger") {
        with_macos_gamepad(|pad| {
            pad.state.rt = 255;
            pad.flush()
        })?;
        std::thread::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(MAX_HOLD_MS)));
        return with_macos_gamepad(|pad| {
            pad.state.rt = 0;
            pad.flush()
        });
    }
    let bit = parse_mac_gamepad_button_bit(button).ok_or_else(|| {
        input_err(
            DiagnosticCode::InvalidQuery,
            format!("unknown gamepad button '{button}'"),
        )
    })?;
    with_macos_gamepad(|pad| {
        pad.state.buttons |= bit;
        pad.flush()
    })?;
    std::thread::sleep(Duration::from_millis(duration_ms.unwrap_or(50).min(MAX_HOLD_MS)));
    with_macos_gamepad(|pad| {
        pad.state.buttons &= !bit;
        pad.flush()
    })
}

fn send_gamepad_axis(
    axis: &str,
    value: f32,
    duration_ms: Option<u64>,
) -> Result<(), GameDiagnostic> {
    let key = axis.trim().to_ascii_lowercase();
    let set_val = |v: f32| -> Result<(), GameDiagnostic> {
        let clamped = v.clamp(-1.0, 1.0);
        let stick_i16 = (clamped * 32767.0).round() as i16;
        let trig_u8 = (clamped.clamp(0.0, 1.0) * 255.0).round() as u8;
        with_macos_gamepad(|pad| {
            match key.as_str() {
                "lx" | "left_x" | "leftx" | "left_stick_x" => pad.state.lx = stick_i16,
                "ly" | "left_y" | "lefty" | "left_stick_y" => pad.state.ly = stick_i16,
                "rx" | "right_x" | "rightx" | "right_stick_x" => pad.state.rx = stick_i16,
                "ry" | "right_y" | "righty" | "right_stick_y" => pad.state.ry = stick_i16,
                "lt" | "l2" | "left_trigger" | "lefttrigger" => pad.state.lt = trig_u8,
                "rt" | "r2" | "right_trigger" | "righttrigger" => pad.state.rt = trig_u8,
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
