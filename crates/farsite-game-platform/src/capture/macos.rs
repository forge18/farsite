//! macOS compositor window capture via `CoreGraphics` + `IOSurface` (`IOSurface.framework`)
//! producing GPU-backed `IOSurfaceRef` handles (`GpuFrameHandle::Iosurface`) and RGBA frames.
#![allow(unsafe_code)]

use crate::capture::{GpuFrameHandle, WindowInfo};
use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect};
use std::ffi::c_void;

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CGImageRef = *const c_void;
type CGColorSpaceRef = *const c_void;
type CGContextRef = *const c_void;
type IOSurfaceRef = *const c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY: u32 = 1 << 0;
const K_CG_WINDOW_LIST_OPTION_INCLUDING_WINDOW: u32 = 1 << 3;
const K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS: u32 = 1 << 4;
const K_CG_WINDOW_IMAGE_BOUNDS_IGNORE_FRAMING: u32 = 1 << 0;
const K_CG_WINDOW_IMAGE_NOMINAL_RESOLUTION: u32 = 1 << 4;
// kCGImageAlphaPremultipliedLast (1) | kCGBitmapByteOrder32Big (4 << 12)
const RGBA8_BITMAP_INFO: u32 = 1 | (4 << 12);
const K_IOSURFACE_LOCK_READ_ONLY: u32 = 1 << 0;
const FOURCC_RGBA: i32 = 0x5247_4241; // 'RGBA'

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

#[link(name = "IOSurface", kind = "framework")]
unsafe extern "C" {
    static kIOSurfaceWidth: CFStringRef;
    static kIOSurfaceHeight: CFStringRef;
    static kIOSurfaceBytesPerElement: CFStringRef;
    static kIOSurfaceBytesPerRow: CFStringRef;
    static kIOSurfacePixelFormat: CFStringRef;
    fn IOSurfaceCreate(properties: CFTypeRef) -> IOSurfaceRef;
    fn IOSurfaceLock(surface: IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceUnlock(surface: IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
    fn IOSurfaceGetBaseAddress(surface: IOSurfaceRef) -> *mut c_void;
    fn IOSurfaceGetBytesPerRow(surface: IOSurfaceRef) -> usize;
    fn IOSurfaceGetWidth(surface: IOSurfaceRef) -> usize;
    fn IOSurfaceGetHeight(surface: IOSurfaceRef) -> usize;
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
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;
    fn CFRelease(cf: CFTypeRef);
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, idx: isize) -> CFTypeRef;
    fn CFDictionaryCreate(
        alloc: *const c_void,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFTypeRef;
    fn CFDictionaryGetValue(dict: CFTypeRef, key: CFTypeRef) -> CFTypeRef;
    fn CFNumberCreate(alloc: *const c_void, num_type: isize, value_ptr: *const c_void) -> CFTypeRef;
    fn CFNumberGetValue(number: CFTypeRef, num_type: isize, value_ptr: *mut c_void) -> u8;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFStringGetCString(
        the_string: CFStringRef,
        buffer: *mut u8,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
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

fn cf_i32(val: i32) -> Option<CfGuard> {
    // SAFETY: Creates a retained `CFNumber` from a stack `i32`.
    let ptr = unsafe {
        CFNumberCreate(
            std::ptr::null(),
            K_CF_NUMBER_SINT32_TYPE,
            (&val as *const i32).cast::<c_void>(),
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
            Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }
        };
        if rect.width > 0.0 && rect.height > 0.0 {
            return Some((win_id as u32, rect));
        }
    }
    None
}

fn dict_string(dict: CFTypeRef, key: CFTypeRef) -> Option<String> {
    // SAFETY: `dict` and `key` are valid non-null CF references.
    let val = unsafe { CFDictionaryGetValue(dict, key) };
    if val.is_null() {
        return None;
    }
    let mut buf = [0u8; 512];
    // SAFETY: Writes a NUL-terminated UTF-8 string into `buf` if `val` is a `CFString`.
    let ok = unsafe {
        CFStringGetCString(
            val,
            buf.as_mut_ptr(),
            buf.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
        )
    };
    if ok == 0 {
        return None;
    }
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..end].to_vec()).ok()
}

pub fn list_windows() -> Vec<WindowInfo> {
    let mut out = Vec::new();
    // SAFETY: Copies on-screen window info array owned by `list`.
    let raw_list = unsafe {
        CGWindowListCopyWindowInfo(
            K_CG_WINDOW_LIST_OPTION_ON_SCREEN_ONLY | K_CG_WINDOW_LIST_EXCLUDE_DESKTOP_ELEMENTS,
            0,
        )
    };
    if raw_list.is_null() {
        return out;
    }
    let list = CfGuard(raw_list);
    let (Some(key_pid), Some(key_layer), Some(key_bounds), Some(key_name), Some(key_owner)) = (
        cf_str("kCGWindowOwnerPID"),
        cf_str("kCGWindowLayer"),
        cf_str("kCGWindowBounds"),
        cf_str("kCGWindowName"),
        cf_str("kCGWindowOwnerName"),
    ) else {
        return out;
    };
    let count = unsafe { CFArrayGetCount(list.0) }.max(0) as usize;
    for i in 0..count {
        let dict = unsafe { CFArrayGetValueAtIndex(list.0, i as isize) };
        if dict.is_null() {
            continue;
        }
        let layer = dict_i32(dict, key_layer.0).unwrap_or(-1);
        if layer != 0 {
            continue;
        }
        let Some(pid) = dict_i32(dict, key_pid.0).filter(|&p| p > 0) else {
            continue;
        };
        let bounds_dict = unsafe { CFDictionaryGetValue(dict, key_bounds.0) };
        let mut cg_rect = CGRect::default();
        if bounds_dict.is_null()
            || !unsafe { CGRectMakeWithDictionaryRepresentation(bounds_dict, &mut cg_rect) }
        {
            continue;
        }
        let width = cg_rect.size.width.max(0.0) as f32;
        let height = cg_rect.size.height.max(0.0) as f32;
        if width <= 0.0 || height <= 0.0 {
            continue;
        }
        let win_name = dict_string(dict, key_name.0).unwrap_or_default();
        let owner_name = dict_string(dict, key_owner.0).unwrap_or_default();
        let title = if !win_name.trim().is_empty() {
            win_name
        } else if !owner_name.trim().is_empty() {
            owner_name
        } else {
            format!("pid-{pid}")
        };
        out.push(WindowInfo {
            pid: pid as u32,
            title,
            bounds: Rect {
                x: cg_rect.origin.x as f32,
                y: cg_rect.origin.y as f32,
                width,
                height,
            },
        });
    }
    out
}

pub fn window_bounds(pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
    Ok(find_window_for_pid(pid).map(|(_, r)| r))
}

/// Capture window pixels via macOS 14+ `ScreenCaptureKit` (`SCScreenshotManager`) when loaded,
/// falling back cleanly to `CGWindowListCreateImage` on earlier macOS versions or headless CI.
fn capture_window_cgimage(pid: u32) -> Result<(CGImageRef, usize, usize), GameDiagnostic> {
    let Some((win_id, bounds)) = find_window_for_pid(pid) else {
        return Err(GameDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("no on-screen window found for pid {pid}"),
            target: None,
        });
    };
    if let Some((sc_img, w, h)) = try_screencapturekit_window_image(win_id, bounds) {
        return Ok((sc_img, w, h));
    }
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
    Ok((img, width, height))
}

/// Optional runtime bridge to macOS 14+ `ScreenCaptureKit.framework` (`SCScreenshotManager`)
/// loaded dynamically via `dlopen` so older macOS targets and CI binaries link cleanly.
/// Uses `BLOCK_HAS_COPY_DISPOSE` with heap-owned `Arc<ScWaitState>` so late OS callbacks after a
/// timeout never touch freed memory or leak retained Obj-C/CF objects.
fn try_screencapturekit_window_image(win_id: u32, bounds: Rect) -> Option<(CGImageRef, usize, usize)> {
    use std::sync::{Arc, Condvar, Mutex};

    const RTLD_LAZY: i32 = 0x1;
    const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;

    struct ScWaitState {
        inner: Mutex<ScOutcome>,
        cv: Condvar,
        is_cf_image: bool,
    }

    struct ScOutcome {
        done: bool,
        abandoned: bool,
        ptr: *mut c_void,
    }

    // SAFETY: `ptr` is an owned Objective-C/CF reference transferred under the mutex.
    unsafe impl Send for ScOutcome {}

    #[repr(C)]
    struct BlockDescriptor {
        reserved: usize,
        size: usize,
        copy_helper: extern "C" fn(*mut c_void, *const c_void),
        dispose_helper: extern "C" fn(*mut c_void),
    }

    #[repr(C)]
    struct ScBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: extern "C" fn(*mut ScBlock, *mut c_void, *mut c_void),
        descriptor: *const BlockDescriptor,
        /// Owned raw `Arc<ScWaitState>` pointer managed by `copy_helper` / `dispose_helper`.
        state: *const ScWaitState,
    }

    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const i8) -> *mut c_void;
        fn sel_registerName(name: *const i8) -> *mut c_void;
        fn objc_msgSend();
        fn objc_retain(obj: *mut c_void) -> *mut c_void;
        fn objc_release(obj: *mut c_void);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    }
    unsafe extern "C" {
        static _NSConcreteStackBlock: c_void;
        fn dlopen(path: *const i8, mode: i32) -> *mut c_void;
    }

    extern "C" fn copy_block(dst: *mut c_void, src: *const c_void) {
        unsafe {
            let src_b = &*src.cast::<ScBlock>();
            let dst_b = &mut *dst.cast::<ScBlock>();
            if !src_b.state.is_null() {
                Arc::increment_strong_count(src_b.state);
            }
            dst_b.state = src_b.state;
        }
    }

    extern "C" fn dispose_block(blk: *mut c_void) {
        unsafe {
            let b = &mut *blk.cast::<ScBlock>();
            if !b.state.is_null() {
                let _ = Arc::from_raw(b.state);
                b.state = std::ptr::null();
            }
        }
    }

    extern "C" fn on_sc_complete(block: *mut ScBlock, obj: *mut c_void, _err: *mut c_void) {
        unsafe {
            let state = &*(*block).state;
            if let Ok(mut guard) = state.inner.lock() {
                if !guard.abandoned && !obj.is_null() {
                    if state.is_cf_image {
                        CFRetain(obj.cast_const());
                    } else {
                        objc_retain(obj);
                    }
                    guard.ptr = obj;
                }
                guard.done = true;
                state.cv.notify_all();
            }
        }
    }

    let fw_path = c"/System/Library/Frameworks/ScreenCaptureKit.framework/ScreenCaptureKit";
    // SAFETY: Dynamically probes `ScreenCaptureKit.framework` if present on macOS 14+.
    let handle = unsafe { dlopen(fw_path.as_ptr(), RTLD_LAZY) };
    if handle.is_null() {
        return None;
    }
    let cls_content = unsafe { objc_getClass(c"SCShareableContent".as_ptr()) };
    let cls_filter = unsafe { objc_getClass(c"SCContentFilter".as_ptr()) };
    let cls_cfg = unsafe { objc_getClass(c"SCStreamConfiguration".as_ptr()) };
    let cls_mgr = unsafe { objc_getClass(c"SCScreenshotManager".as_ptr()) };
    if cls_content.is_null() || cls_filter.is_null() || cls_cfg.is_null() || cls_mgr.is_null() {
        return None;
    }

    static DESC: BlockDescriptor = BlockDescriptor {
        reserved: 0,
        size: std::mem::size_of::<ScBlock>(),
        copy_helper: copy_block,
        dispose_helper: dispose_block,
    };

    // 1. Fetch SCShareableContent excluding desktop windows.
    let state1 = Arc::new(ScWaitState {
        inner: Mutex::new(ScOutcome {
            done: false,
            abandoned: false,
            ptr: std::ptr::null_mut(),
        }),
        cv: Condvar::new(),
        is_cf_image: false,
    });
    let mut blk1 = ScBlock {
        isa: &raw const _NSConcreteStackBlock,
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: on_sc_complete,
        descriptor: &DESC,
        state: Arc::into_raw(Arc::clone(&state1)),
    };
    let sel_get = unsafe {
        sel_registerName(
            c"getShareableContentExcludingDesktopWindows:onScreenWindowsOnly:completionHandler:"
                .as_ptr(),
        )
    };
    type GetContentFn = unsafe extern "C" fn(*mut c_void, *mut c_void, bool, bool, *mut c_void);
    let send_get: GetContentFn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    unsafe {
        send_get(cls_content, sel_get, true, true, (&mut blk1 as *mut ScBlock).cast());
        // Release the stack block's own Arc reference; any heap copy made by ObjC retained its own.
        let _ = Arc::from_raw(blk1.state);
    }

    let content = {
        let guard = state1.inner.lock().ok()?;
        let (mut g, _) = state1
            .cv
            .wait_timeout_while(guard, std::time::Duration::from_millis(250), |o| !o.done)
            .ok()?;
        if g.done {
            std::mem::replace(&mut g.ptr, std::ptr::null_mut())
        } else {
            g.abandoned = true;
            std::ptr::null_mut()
        }
    };
    if content.is_null() {
        return None;
    }

    // 2. Locate the matching `SCWindow` by `windowID`.
    type MsgIdFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void;
    type MsgUsizeFn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> usize;
    type MsgAtIdxFn = unsafe extern "C" fn(*mut c_void, *mut c_void, usize) -> *mut c_void;
    type MsgU32Fn = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
    let send_id: MsgIdFn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let send_usize: MsgUsizeFn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let send_at: MsgAtIdxFn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let send_u32: MsgU32Fn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };

    let windows_arr = unsafe { send_id(content, sel_registerName(c"windows".as_ptr())) };
    if windows_arr.is_null() {
        unsafe { objc_release(content) };
        return None;
    }
    let count = unsafe { send_usize(windows_arr, sel_registerName(c"count".as_ptr())) };
    let sel_at = unsafe { sel_registerName(c"objectAtIndex:".as_ptr()) };
    let sel_win_id = unsafe { sel_registerName(c"windowID".as_ptr()) };
    let mut target_sc_win: *mut c_void = std::ptr::null_mut();
    for i in 0..count {
        let w = unsafe { send_at(windows_arr, sel_at, i) };
        if !w.is_null() && unsafe { send_u32(w, sel_win_id) } == win_id {
            target_sc_win = w;
            break;
        }
    }
    if target_sc_win.is_null() {
        unsafe { objc_release(content) };
        return None;
    }

    // 3. Build SCContentFilter + SCStreamConfiguration and capture single frame via SCScreenshotManager.
    type MsgInitWinFn = unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
    type MsgSetUsizeFn = unsafe extern "C" fn(*mut c_void, *mut c_void, usize);
    type CaptureFn =
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void, *mut c_void);
    let send_init_win: MsgInitWinFn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let send_set_usize: MsgSetUsizeFn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };
    let send_capture: CaptureFn = unsafe { std::mem::transmute(objc_msgSend as *const ()) };

    let sel_alloc = unsafe { sel_registerName(c"alloc".as_ptr()) };
    let sel_init = unsafe { sel_registerName(c"init".as_ptr()) };
    let filter_alloc = unsafe { send_id(cls_filter, sel_alloc) };
    let filter = unsafe {
        send_init_win(
            filter_alloc,
            sel_registerName(c"initWithDesktopIndependentWindow:".as_ptr()),
            target_sc_win,
        )
    };
    let cfg_alloc = unsafe { send_id(cls_cfg, sel_alloc) };
    let cfg = unsafe { send_id(cfg_alloc, sel_init) };
    if filter.is_null() || cfg.is_null() {
        if !filter.is_null() {
            unsafe { objc_release(filter) };
        }
        if !cfg.is_null() {
            unsafe { objc_release(cfg) };
        }
        unsafe { objc_release(content) };
        return None;
    }
    unsafe {
        send_set_usize(
            cfg,
            sel_registerName(c"setWidth:".as_ptr()),
            (bounds.width.max(1.0) as usize).max(1),
        );
        send_set_usize(
            cfg,
            sel_registerName(c"setHeight:".as_ptr()),
            (bounds.height.max(1.0) as usize).max(1),
        );
    }

    let state2 = Arc::new(ScWaitState {
        inner: Mutex::new(ScOutcome {
            done: false,
            abandoned: false,
            ptr: std::ptr::null_mut(),
        }),
        cv: Condvar::new(),
        is_cf_image: true,
    });
    let mut blk2 = ScBlock {
        isa: &raw const _NSConcreteStackBlock,
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: on_sc_complete,
        descriptor: &DESC,
        state: Arc::into_raw(Arc::clone(&state2)),
    };
    let sel_cap = unsafe {
        sel_registerName(c"captureImageWithFilter:configuration:completionHandler:".as_ptr())
    };
    unsafe {
        send_capture(
            cls_mgr,
            sel_cap,
            filter,
            cfg,
            (&mut blk2 as *mut ScBlock).cast(),
        );
        let _ = Arc::from_raw(blk2.state);
    }

    let raw_img = {
        let guard = state2.inner.lock().ok()?;
        let (mut g, _) = state2
            .cv
            .wait_timeout_while(guard, std::time::Duration::from_millis(300), |o| !o.done)
            .ok()?;
        if g.done {
            std::mem::replace(&mut g.ptr, std::ptr::null_mut()) as CGImageRef
        } else {
            g.abandoned = true;
            std::ptr::null()
        }
    };

    unsafe {
        objc_release(filter);
        objc_release(cfg);
        objc_release(content);
    }

    if raw_img.is_null() {
        return None;
    }
    let (w, h) = unsafe { (CGImageGetWidth(raw_img), CGImageGetHeight(raw_img)) };
    if w == 0 || h == 0 {
        unsafe { CGImageRelease(raw_img) };
        return None;
    }
    Some((raw_img, w, h))
}

/// Capture window pixels into a GPU-shared `IOSurfaceRef` for zero-copy Metal/`wgpu` consumption.
pub fn capture_window_gpu_handle(pid: u32) -> Result<Option<GpuFrameHandle>, GameDiagnostic> {
    let (img, width, height) = capture_window_cgimage(pid)?;
    // Align row stride to 16 bytes for IOSurface/Metal compatibility.
    let bytes_per_row = (width * 4).div_ceil(16) * 16;

    let n_w = cf_i32(width as i32);
    let n_h = cf_i32(height as i32);
    let n_bpe = cf_i32(4);
    let n_bpr = cf_i32(bytes_per_row as i32);
    let n_fmt = cf_i32(FOURCC_RGBA);
    let (Some(n_w), Some(n_h), Some(n_bpe), Some(n_bpr), Some(n_fmt)) = (n_w, n_h, n_bpe, n_bpr, n_fmt) else {
        unsafe { CGImageRelease(img) };
        return Ok(None);
    };

    // SAFETY: Builds an IOSurface property dictionary and creates a retained `IOSurfaceRef`.
    let surface = unsafe {
        let keys: [CFTypeRef; 5] = [
            kIOSurfaceWidth,
            kIOSurfaceHeight,
            kIOSurfaceBytesPerElement,
            kIOSurfaceBytesPerRow,
            kIOSurfacePixelFormat,
        ];
        let vals: [CFTypeRef; 5] = [n_w.0, n_h.0, n_bpe.0, n_bpr.0, n_fmt.0];
        let dict = CfGuard(CFDictionaryCreate(
            std::ptr::null(),
            keys.as_ptr(),
            vals.as_ptr(),
            5,
            &kCFTypeDictionaryKeyCallBacks,
            &kCFTypeDictionaryValueCallBacks,
        ));
        IOSurfaceCreate(dict.0)
    };
    if surface.is_null() {
        unsafe { CGImageRelease(img) };
        return Ok(None);
    }

    // SAFETY: Locks `IOSurface` memory, draws captured window image directly into its GPU buffer, unlocks.
    let drawn = unsafe {
        let mut seed: u32 = 0;
        if IOSurfaceLock(surface, 0, &mut seed) == 0 {
            let base = IOSurfaceGetBaseAddress(surface);
            let actual_bpr = IOSurfaceGetBytesPerRow(surface);
            let ok = if base.is_null() || actual_bpr < width * 4 {
                false
            } else {
                let space = CGColorSpaceCreateDeviceRGB();
                let ctx = CGBitmapContextCreate(
                    base,
                    width,
                    height,
                    8,
                    actual_bpr,
                    space,
                    RGBA8_BITMAP_INFO,
                );
                let drawn_ok = !ctx.is_null();
                if drawn_ok {
                    let draw_rect = CGRect {
                        origin: CGPoint { x: 0.0, y: 0.0 },
                        size: CGSize { width: width as f64, height: height as f64 },
                    };
                    CGContextDrawImage(ctx, draw_rect, img);
                    CGContextRelease(ctx);
                }
                if !space.is_null() {
                    CGColorSpaceRelease(space);
                }
                drawn_ok
            };
            let _ = IOSurfaceUnlock(surface, 0, &mut seed);
            ok
        } else {
            false
        }
    };
    unsafe { CGImageRelease(img) };

    if !drawn {
        unsafe { CFRelease(surface) };
        return Ok(None);
    }

    let actual_bpr = unsafe { IOSurfaceGetBytesPerRow(surface) } as u32;
    Ok(Some(GpuFrameHandle::Iosurface {
        surface_ptr: surface as usize,
        width: width as u32,
        height: height as u32,
        bytes_per_row: actual_bpr,
    }))
}

pub fn with_locked_strided_rgba<T>(
    handle: &GpuFrameHandle,
    f: impl FnOnce(&[u8], u32, u32, u32) -> Result<T, String>,
) -> Result<T, GameDiagnostic> {
    let GpuFrameHandle::Iosurface { surface_ptr, .. } = handle else {
        return Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: "expected macOS IOSurface handle".into(),
            target: None,
        });
    };
    let surface = *surface_ptr as IOSurfaceRef;
    if surface.is_null() {
        return Err(GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: "null IOSurfaceRef".into(),
            target: None,
        });
    }
    // SAFETY: Locks retained `IOSurfaceRef` read-only and exposes strided slice directly to `f`.
    unsafe {
        let mut seed: u32 = 0;
        if IOSurfaceLock(surface, K_IOSURFACE_LOCK_READ_ONLY, &mut seed) != 0 {
            return Err(GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: "IOSurfaceLock failed".into(),
                target: None,
            });
        }
        let width = IOSurfaceGetWidth(surface);
        let height = IOSurfaceGetHeight(surface);
        let bpr = IOSurfaceGetBytesPerRow(surface);
        let base = IOSurfaceGetBaseAddress(surface) as *const u8;
        let result = if base.is_null() || width == 0 || height == 0 {
            Err("empty IOSurface buffer".to_string())
        } else {
            let slice = std::slice::from_raw_parts(base, bpr * height);
            f(slice, width as u32, height as u32, bpr as u32)
        };
        let _ = IOSurfaceUnlock(surface, K_IOSURFACE_LOCK_READ_ONLY, &mut seed);
        result.map_err(|message| GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message,
            target: None,
        })
    }
}

pub fn read_gpu_handle_rgba(handle: &GpuFrameHandle) -> Result<RenderedFrame, GameDiagnostic> {
    let GpuFrameHandle::Iosurface { surface_ptr, .. } = handle else {
        return Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: "expected macOS IOSurface handle".into(),
            target: None,
        });
    };
    let surface = *surface_ptr as IOSurfaceRef;
    if surface.is_null() {
        return Err(GameDiagnostic {
            code: DiagnosticCode::EngineError,
            message: "null IOSurfaceRef".into(),
            target: None,
        });
    }
    // SAFETY: Read-only lock on a live retained `IOSurfaceRef` copying tightly packed rows into `rgba`.
    unsafe {
        let mut seed: u32 = 0;
        if IOSurfaceLock(surface, K_IOSURFACE_LOCK_READ_ONLY, &mut seed) != 0 {
            return Err(GameDiagnostic {
                code: DiagnosticCode::EngineError,
                message: "IOSurfaceLock failed".into(),
                target: None,
            });
        }
        let width = IOSurfaceGetWidth(surface);
        let height = IOSurfaceGetHeight(surface);
        let bpr = IOSurfaceGetBytesPerRow(surface);
        let base = IOSurfaceGetBaseAddress(surface) as *const u8;
        let row_bytes = width * 4;
        let mut rgba = vec![0u8; row_bytes * height];
        if !base.is_null() {
            for y in 0..height {
                let src = std::slice::from_raw_parts(base.add(y * bpr), row_bytes);
                rgba[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
            }
        }
        let _ = IOSurfaceUnlock(surface, K_IOSURFACE_LOCK_READ_ONLY, &mut seed);
        Ok(RenderedFrame {
            width: width as u32,
            height: height as u32,
            rgba,
        })
    }
}

pub fn release_gpu_handle(handle: &GpuFrameHandle) {
    if let GpuFrameHandle::Iosurface { surface_ptr, .. } = handle
        && *surface_ptr != 0
    {
        // SAFETY: Releases owned `IOSurfaceRef` allocated by `capture_window_gpu_handle`.
        unsafe { CFRelease(*surface_ptr as CFTypeRef) };
    }
}

pub fn capture_window_rgba(pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
    if let Some(handle) = capture_window_gpu_handle(pid)? {
        let res = read_gpu_handle_rgba(&handle);
        handle.release();
        return res;
    }
    Err(GameDiagnostic {
        code: DiagnosticCode::EngineError,
        message: format!("failed to capture window for pid {pid}"),
        target: None,
    })
}
