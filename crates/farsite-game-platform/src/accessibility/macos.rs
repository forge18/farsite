//! macOS Accessibility UI provider via `ApplicationServices` (`AXUIElement`).
#![allow(unsafe_code)]

use crate::keymap::{normalize_a11y_role, stable_ui_node_id};
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect, UiActionOp, UiNode, UiState};
use std::ffi::c_void;

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type AXUIElementRef = *const c_void;

const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
const K_AX_VALUE_CGPOINT_TYPE: u32 = 1;
const K_AX_VALUE_CGSIZE_TYPE: u32 = 2;
const MAX_DEPTH: usize = 16;
const MAX_NODES: usize = 512;

#[repr(C)]
#[derive(Default)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Default)]
struct CGSize {
    width: f64,
    height: f64,
}

#[link(name = "ApplicationServices", kind = "framework")]
unsafe extern "C" {
    fn AXIsProcessTrusted() -> bool;
    fn AXUIElementCreateApplication(pid: i32) -> AXUIElementRef;
    fn AXUIElementCopyAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: *mut CFTypeRef,
    ) -> i32;
    fn AXUIElementPerformAction(element: AXUIElementRef, action: CFStringRef) -> i32;
    fn AXUIElementSetAttributeValue(
        element: AXUIElementRef,
        attribute: CFStringRef,
        value: CFTypeRef,
    ) -> i32;
    fn AXValueGetValue(value: CFTypeRef, value_type: u32, value_ptr: *mut c_void) -> bool;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFGetTypeID(cf: CFTypeRef) -> usize;
    fn CFStringGetTypeID() -> usize;
    fn CFBooleanGetTypeID() -> usize;
    fn CFArrayGetTypeID() -> usize;
    fn CFStringCreateWithBytes(
        alloc: *const c_void,
        bytes: *const u8,
        num_bytes: isize,
        encoding: u32,
        is_external_representation: u8,
    ) -> CFStringRef;
    fn CFStringGetLength(s: CFStringRef) -> isize;
    fn CFStringGetMaximumSizeForEncoding(length: isize, encoding: u32) -> isize;
    fn CFStringGetCString(
        s: CFStringRef,
        buffer: *mut u8,
        buffer_size: isize,
        encoding: u32,
    ) -> u8;
    fn CFBooleanGetValue(boolean: CFTypeRef) -> u8;
    fn CFArrayGetCount(array: CFTypeRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFTypeRef, idx: isize) -> CFTypeRef;
}

struct CfGuard(CFTypeRef);

impl CfGuard {
    fn new(ptr: CFTypeRef) -> Option<Self> {
        if ptr.is_null() { None } else { Some(Self(ptr)) }
    }
    fn as_ptr(&self) -> CFTypeRef {
        self.0
    }
}

impl Drop for CfGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is an owned non-null CoreFoundation object.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn cf_str(text: &str) -> Option<CfGuard> {
    // SAFETY: `text.as_ptr()` is valid UTF-8 for `text.len()` bytes.
    let ptr = unsafe {
        CFStringCreateWithBytes(
            std::ptr::null(),
            text.as_ptr(),
            text.len() as isize,
            K_CF_STRING_ENCODING_UTF8,
            0,
        )
    };
    CfGuard::new(ptr)
}

fn copy_attr(elem: AXUIElementRef, attr: &str) -> Option<CfGuard> {
    let key = cf_str(attr)?;
    let mut out: CFTypeRef = std::ptr::null();
    // SAFETY: `elem` and `key` are valid non-null CF objects; `out` receives a retained CFTypeRef on 0.
    let rc = unsafe { AXUIElementCopyAttributeValue(elem, key.as_ptr(), &mut out) };
    if rc == 0 { CfGuard::new(out) } else { None }
}

fn cf_to_string(val: CFTypeRef) -> Option<String> {
    if val.is_null() {
        return None;
    }
    // SAFETY: `CFGetTypeID` and `CFStringGetTypeID` are read-only CF type checks.
    if unsafe { CFGetTypeID(val) != CFStringGetTypeID() } {
        return None;
    }
    // SAFETY: `val` was verified to be a `CFStringRef`.
    let len = unsafe { CFStringGetLength(val) };
    // SAFETY: computes upper-bound UTF-8 byte size for `val`.
    let max = unsafe { CFStringGetMaximumSizeForEncoding(len, K_CF_STRING_ENCODING_UTF8) } + 1;
    let mut buf = vec![0u8; max.max(1) as usize];
    // SAFETY: `buf` has capacity `buf.len()` bytes.
    let ok = unsafe { CFStringGetCString(val, buf.as_mut_ptr(), buf.len() as isize, K_CF_STRING_ENCODING_UTF8) };
    if ok == 0 {
        return None;
    }
    let nul = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8(buf[..nul].to_vec()).ok()
}

fn cf_to_bool(val: CFTypeRef) -> Option<bool> {
    if val.is_null() {
        return None;
    }
    // SAFETY: `CFGetTypeID` checks `CFBoolean` before calling `CFBooleanGetValue`.
    if unsafe { CFGetTypeID(val) == CFBooleanGetTypeID() } {
        Some(unsafe { CFBooleanGetValue(val) != 0 })
    } else {
        None
    }
}

fn copy_rect(elem: AXUIElementRef) -> Option<Rect> {
    let pos_val = copy_attr(elem, "AXPosition")?;
    let size_val = copy_attr(elem, "AXSize")?;
    let mut pt = CGPoint::default();
    let mut sz = CGSize::default();
    // SAFETY: `AXValueGetValue` writes `CGPoint` / `CGSize` only if types match.
    let ok_pos = unsafe {
        AXValueGetValue(
            pos_val.as_ptr(),
            K_AX_VALUE_CGPOINT_TYPE,
            (&mut pt as *mut CGPoint).cast::<c_void>(),
        )
    };
    let ok_sz = unsafe {
        AXValueGetValue(
            size_val.as_ptr(),
            K_AX_VALUE_CGSIZE_TYPE,
            (&mut sz as *mut CGSize).cast::<c_void>(),
        )
    };
    if ok_pos && ok_sz {
        Some(Rect {
            x: pt.x as f32,
            y: pt.y as f32,
            width: sz.width.max(0.0) as f32,
            height: sz.height.max(0.0) as f32,
        })
    } else {
        None
    }
}

fn ensure_trusted() -> Result<(), GameDiagnostic> {
    // SAFETY: `AXIsProcessTrusted` takes no pointers and returns a boolean trust status.
    if !unsafe { AXIsProcessTrusted() } {
        return Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: "macOS Accessibility permission not granted; enable Accessibility for this terminal/daemon in System Settings -> Privacy & Security -> Accessibility".into(),
            target: None,
        });
    }
    Ok(())
}

fn walk_ax_node(
    elem: AXUIElementRef,
    parent_id: Option<u64>,
    sibling_index: usize,
    depth: usize,
    out: &mut Vec<UiNode>,
) {
    if depth > MAX_DEPTH || out.len() >= MAX_NODES {
        return;
    }
    let raw_role = copy_attr(elem, "AXRole")
        .and_then(|v| cf_to_string(v.as_ptr()))
        .unwrap_or_else(|| "unknown".into());
    let role = normalize_a11y_role(&raw_role);
    let name = copy_attr(elem, "AXTitle")
        .and_then(|v| cf_to_string(v.as_ptr()))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            copy_attr(elem, "AXDescription")
                .and_then(|v| cf_to_string(v.as_ptr()))
                .filter(|s| !s.is_empty())
        });
    let value = copy_attr(elem, "AXValue").and_then(|v| cf_to_string(v.as_ptr()));
    let id = stable_ui_node_id(parent_id.unwrap_or(0), &role, name.as_deref(), sibling_index);

    let mut states = vec![UiState::Visible];
    if copy_attr(elem, "AXEnabled")
        .and_then(|v| cf_to_bool(v.as_ptr()))
        .unwrap_or(true)
    {
        states.push(UiState::Enabled);
    }
    if copy_attr(elem, "AXFocused")
        .and_then(|v| cf_to_bool(v.as_ptr()))
        .unwrap_or(false)
    {
        states.push(UiState::Focused);
    }

    let actions = match role.as_str() {
        "button" | "checkbox" | "radio" | "menuitem" | "tab" | "link" => {
            vec!["click".into(), "focus".into()]
        }
        "textbox" => vec!["focus".into(), "set_value".into()],
        _ => vec!["focus".into()],
    };

    out.push(UiNode {
        id,
        parent_id,
        role,
        name,
        value,
        rect: copy_rect(elem),
        states,
        actions,
    });

    if let Some(children) = copy_attr(elem, "AXChildren") {
        // SAFETY: verify `CFArray` type before accessing count/elements.
        if unsafe { CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() } {
            let count = unsafe { CFArrayGetCount(children.as_ptr()) }.max(0) as usize;
            for idx in 0..count {
                if out.len() >= MAX_NODES {
                    break;
                }
                // SAFETY: `idx < count` on a verified `CFArrayRef`.
                let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), idx as isize) };
                if !child.is_null() {
                    walk_ax_node(child, Some(id), idx, depth + 1, out);
                }
            }
        }
    }
}

fn find_and_act(
    elem: AXUIElementRef,
    parent_id: Option<u64>,
    sibling_index: usize,
    depth: usize,
    visited: &mut usize,
    target_id: u64,
    op: &UiActionOp,
) -> Option<Result<(), GameDiagnostic>> {
    if depth > MAX_DEPTH || *visited >= MAX_NODES {
        return None;
    }
    *visited += 1;
    let raw_role = copy_attr(elem, "AXRole")
        .and_then(|v| cf_to_string(v.as_ptr()))
        .unwrap_or_else(|| "unknown".into());
    let role = normalize_a11y_role(&raw_role);
    let name = copy_attr(elem, "AXTitle")
        .and_then(|v| cf_to_string(v.as_ptr()))
        .filter(|s| !s.is_empty())
        .or_else(|| {
            copy_attr(elem, "AXDescription")
                .and_then(|v| cf_to_string(v.as_ptr()))
                .filter(|s| !s.is_empty())
        });
    let id = stable_ui_node_id(parent_id.unwrap_or(0), &role, name.as_deref(), sibling_index);

    if id == target_id {
        return Some(perform_ax_op(elem, op));
    }

    if let Some(children) = copy_attr(elem, "AXChildren")
        && unsafe { CFGetTypeID(children.as_ptr()) == CFArrayGetTypeID() }
    {
        let count = unsafe { CFArrayGetCount(children.as_ptr()) }.max(0) as usize;
        for idx in 0..count {
            let child = unsafe { CFArrayGetValueAtIndex(children.as_ptr(), idx as isize) };
            if !child.is_null()
                && let Some(res) = find_and_act(child, Some(id), idx, depth + 1, visited, target_id, op)
            {
                return Some(res);
            }
        }
    }
    None
}

fn perform_ax_op(elem: AXUIElementRef, op: &UiActionOp) -> Result<(), GameDiagnostic> {
    let rc = match op {
        UiActionOp::Click => {
            let action = cf_str("AXPress").ok_or_else(|| ax_err("failed to allocate AXPress"))?;
            // SAFETY: `elem` and `action` are valid non-null CF objects.
            unsafe { AXUIElementPerformAction(elem, action.as_ptr()) }
        }
        UiActionOp::Focus => {
            let attr = cf_str("AXFocused").ok_or_else(|| ax_err("failed to allocate AXFocused"))?;
            // SAFETY: `kCFBooleanTrue` is a global CoreFoundation singleton constant.
            unsafe { AXUIElementSetAttributeValue(elem, attr.as_ptr(), kCFBooleanTrue) }
        }
        UiActionOp::SetValue { value } => {
            let attr = cf_str("AXValue").ok_or_else(|| ax_err("failed to allocate AXValue"))?;
            let val = cf_str(value).ok_or_else(|| ax_err("failed to allocate CFString"))?;
            // SAFETY: `elem`, `attr`, and `val` are valid non-null CF objects.
            unsafe { AXUIElementSetAttributeValue(elem, attr.as_ptr(), val.as_ptr()) }
        }
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(ax_err(format!("AX action {op:?} failed with AXError({rc})")))
    }
}

fn ax_err(message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code: DiagnosticCode::EngineError,
        message: message.into(),
        target: None,
    }
}

pub fn read_ui_tree(pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
    ensure_trusted()?;
    // SAFETY: `AXUIElementCreateApplication` returns an owned `AXUIElementRef` for `pid`.
    let app = CfGuard::new(unsafe { AXUIElementCreateApplication(pid as i32) })
        .ok_or_else(|| ax_err(format!("AXUIElementCreateApplication failed for pid {pid}")))?;
    let mut nodes = Vec::new();
    walk_ax_node(app.as_ptr(), None, 0, 0, &mut nodes);
    Ok(nodes)
}

pub fn invoke_ui_action(pid: u32, ui_id: u64, op: &UiActionOp) -> Result<(), GameDiagnostic> {
    ensure_trusted()?;
    // SAFETY: `AXUIElementCreateApplication` returns an owned `AXUIElementRef` for `pid`.
    let app = CfGuard::new(unsafe { AXUIElementCreateApplication(pid as i32) })
        .ok_or_else(|| ax_err(format!("AXUIElementCreateApplication failed for pid {pid}")))?;
    let mut visited = 0usize;
    find_and_act(app.as_ptr(), None, 0, 0, &mut visited, ui_id, op).unwrap_or_else(|| {
        Err(GameDiagnostic {
            code: DiagnosticCode::Detached,
            message: format!("UI node {ui_id} not found in AX tree for pid {pid}"),
            target: None,
        })
    })
}
