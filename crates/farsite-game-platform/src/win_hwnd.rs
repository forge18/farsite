//! Shared Win32 top-level window lookup by PID (`EnumWindows` + `GetWindowThreadProcessId`).
#![allow(unsafe_code)]

use windows::Win32::Foundation::{HWND, LPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::core::BOOL;

struct SearchCtx {
    pid: u32,
    visible_match: Option<HWND>,
    any_match: Option<HWND>,
}

unsafe extern "system" fn enum_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is a valid pointer to `SearchCtx` for the duration of `EnumWindows`.
    let ctx = unsafe { &mut *(lparam.0 as *mut SearchCtx) };
    let mut win_pid: u32 = 0;
    // SAFETY: `GetWindowThreadProcessId` writes the owning PID into `win_pid`.
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut win_pid));
    }
    if win_pid == ctx.pid {
        if ctx.any_match.is_none() {
            ctx.any_match = Some(hwnd);
        }
        // SAFETY: `IsWindowVisible` is safe for any HWND received from `EnumWindows`.
        if unsafe { IsWindowVisible(hwnd).as_bool() } {
            ctx.visible_match = Some(hwnd);
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// Locate the primary visible top-level `HWND` belonging to `pid` (falling back to any top-level `HWND`).
pub fn find_hwnd_for_pid(pid: u32) -> Option<HWND> {
    let mut ctx = SearchCtx {
        pid,
        visible_match: None,
        any_match: None,
    };
    let lparam = LPARAM((&mut ctx as *mut SearchCtx) as isize);
    // SAFETY: `ctx` stays alive on this stack frame until `EnumWindows` returns.
    let _ = unsafe { EnumWindows(Some(enum_cb), lparam) };
    ctx.visible_match.or(ctx.any_match)
}

unsafe extern "system" fn list_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` points to `Vec<(HWND, u32, String)>` for the duration of `EnumWindows`.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<(HWND, u32, String)>) };
    if !unsafe { IsWindowVisible(hwnd).as_bool() } {
        return BOOL(1);
    }
    let mut pid: u32 = 0;
    unsafe {
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    if pid == 0 {
        return BOOL(1);
    }
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) }.max(0) as usize;
    let title = if len > 0 {
        String::from_utf16_lossy(&buf[..len])
    } else {
        format!("pid-{pid}")
    };
    out.push((hwnd, pid, title));
    BOOL(1)
}

/// Enumerate all visible top-level HWNDs with owning PID and window title.
pub fn list_visible_hwnds() -> Vec<(HWND, u32, String)> {
    let mut out = Vec::new();
    let lparam = LPARAM((&mut out as *mut Vec<(HWND, u32, String)>) as isize);
    // SAFETY: `out` stays alive on this stack frame until `EnumWindows` returns.
    let _ = unsafe { EnumWindows(Some(list_cb), lparam) };
    out
}
