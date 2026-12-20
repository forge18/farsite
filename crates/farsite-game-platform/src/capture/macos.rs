//! macOS compositor window capture via `CoreGraphics` (`CGWindowListCopyWindowInfo` + `CGBitmapContext`).
#![allow(unsafe_code)]

use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect};
use std::ffi::c_void;

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CGImageRef = *const c_void;
type CGColorSpaceRef = *const c_void;
type CGContextRef = *const c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING: u32 = 1 << 0;
const K_CG_WINDOW_IMAGE_NOMINAL_RESOLUTION: u32 = 1 << 4;
// kCGImageAlphaPremultipliedLast (1) | kCGBitmapByteOrder32Big (4 << 12)
const RGBA8_BITMAP_INFO: u32 = 1 | (4 << 12);

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static CGRectNull: CGRect;
    fn CGWindowListCopyWindowInfo(option: u32, relative_to_window: u32) -> CFTypeRef;
    fn CGWindowListCreateImage(
        screen_bounds: CGRect,
        list_option: u32,
        window_id: u32,
        image_option: u32,
    ) -> CGImageRef;
    fn CGRectMakeWithDictionaryRepresentation(dict: CFTypeRef, rect: *mut CGRect) -> bool;
    fn CGImageGetWidth(image: CGImageRef) -> usize;
    fn CGImageGetHeight(image: CGImageRef) -> usize;
    fn CGImageRelease(image: CGImageRef);
    fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
    fn CGColorSpaceRelease(space: CGColorSpaceRef);
    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: CGColorSpaceRef,
        bitmap_info: u32,
    ) -> CGContextRef;
    fn CGContextDrawImage(ctx: CGContextRef, rect: CGRect, image: CGImageRef);
    fn CGContextRelease(ctx: CGContextRef);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: CFTypeRef);
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, idx: isize) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberGetValue(number: CFTypeRef, num_type: isize, value_ptr: *mut c_void) -> u8;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external: u8,
    ) -> CFStringRef;
}

struct CfGuard(CFTypeRef);
impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null CF object.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_str(s: &str) -> Option<CfGuard> {
    // SAFETY: `s` is valid UTF-8 for `s.len()` bytes.
    let ptr = unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            s.as_ptr(),
            s.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    if ptr.is_null() { None } else { Some(CfGuard(ptr)) }
}

fn dict_i32(dict: CFTypeRef, key: CFTypeRef) -> Option<i32> {
    // SAFETY: `dict` and `key` are valid non-null CF references.
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() {
        return None;
    }
    let mut out: i32 = 0;
    // SAFETY: Writes a 32-bit signed int if `val` is a `CFNumber`.
    let ok = unsafe {
        CFNumberGetValue(
            val,
            K_CF_NUMBER_SINT32_TYPE,
            (&mut out as *mut i32).cast::<c_void>(),
        )
    };
    (ok != 0).then_some(out)
}

fn find_window_for_pid(pid: u32) -> Option<(u32, Rect)> {
    // SAFETY: Copies on-screen window info array owned by `list`.
    let raw_list = unsafe {
        CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        )
    };
    if raw_list.is_null() {
        return None;
    }
    let list = CfGuard(raw_list);
    let key_pid = cf_str("kCGWindowOwnerPID")?;
    let key_num = cf_str("kCGWindowNumber")?;
    let key_layer = cf_str("kCGWindowLayer")?;
    let key_bounds = cf_str("kCGWindowBounds")?;

    let count = unsafe { CFArrayGetCount(list.0) }.max(0) as usize;
    for i in 0..count {
        let dict = unsafe { CFArrayGetValueAtIndex(list.0, i as isize) };
        if dict.is_null() {
            continue;
        }
        let owner = dict_i32(dict, key_pid.0).unwrap_or(-1);
        let layer = dict_i32(dict, key_layer.0).unwrap_or(-1);
        if owner != pid as i32 || layer != 0 {
            continue;
        }
        let Some(win_id) = dict_i32(dict, key_num.0).filter(|&n| n > 0) else {
            continue;
        };
        let bounds_dict = unsafe { CFDictionaryGetValue(dict, key_bounds.0) };
        let mut cg_rect = CGRect::default();
        let rect = if !bounds_dict.is_null()
            && unsafe { CGRectMakeWithDictionaryRepresentation(bounds_dict, &mut cg_rect) }
        {
            Rect {
                x: cg_rect.origin.x as f32,
                y: cg_rect.origin.y as f32,
                width: cg_rect.size.width.max(0.0) as f32,
                height: cg_rect.size.height.max(0.0) as f32,
            }
        } else {
            Rect {
                x: 0.0,
                y: 0.0,
                width: 0.0,
                height: 0.0,
            }
        };
        if rect.width > 0.0 && rect.height > 0.0 {
            return Some((win_id as u32, rect));
        }
    }
    None
}

pub fn window_bounds(pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
    Ok(find_window_for_pid(pid).map(|(_, r)| r))
}

pub fn capture_window_rgba(pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
    let Some((win_id, _)) = find_window_for_pid(pid) else {
        return Err(GameDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("no on-screen window found for pid {pid}"),
            target: None,
        });
    };

    // SAFETY: Captures window `win_id` into an owned `CGImageRef`.
    let img = unsafe {
        CGWindowListCreateImage(
            CGRectNull,
            K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW,
            win_id,
            K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING | K_CG_WINDOW_IMAGE_NOMINAL_RESOLUTION,
        )
    };
    if img.is_null() {
        return Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: format!(
                "macOS window capture returned null for pid {pid} (window {win_id}); grant Screen Recording permission in System Settings -> Privacy & Security -> Screen Recording"
            ),
            target: None,
        });
    }

    let (width, height) = unsafe { (CGImageGetWidth(img), CGImageGetHeight(img)) };
    if width == 0 || height == 0 {
        unsafe { CGImageRelease(img) };
        return Err(GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: format!("captured empty {width}x{height} image for pid {pid}"),
            target: None,
        });
    }

    let mut rgba = vec![0u8; width * height * 4];
    // SAFETY: Creates RGB color space and bitmap context backed by `rgba` for the draw call.
    let space = unsafe { CGColorSpaceCreateDeviceRGB() };
    let ctx = unsafe {
        CGBitmapContextCreate(
            rgba.as_mut_ptr().cast::<c_void>(),
            width,
            height,
            8,
            width * 4,
            space,
            RGBA8_BITMAP_INFO,
        )
    };
    if !ctx.is_null() {
        let draw_rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize {
                width: width as f64,
                height: height as f64,
            },
        };
        unsafe {
            CGContextDrawImage(ctx, draw_rect, img);
            CGContextRelease(ctx);
        }
    }
    unsafe {
        if !space.is_null() {
            CGColorSpaceRelease(space);
        }
        CGImageRelease(img);
    }

    if ctx.is_null() {
        return Err(GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: "failed to allocate CGBitmapContext for RGBA conversion".into(),
            target: None,
        });
    }

    Ok(RenderedFrame {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}
