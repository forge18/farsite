//! Windows compositor window capture via Win32 `PrintWindow(..., PW_RENDERFULLCONTENT)` + DIBSection.
#![allow(unsafe_code)]

use crate::win_hwnd::find_hwnd_for_pid;
use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect};
use std::ffi::c_void;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;

const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

fn cap_err(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

pub fn window_bounds(pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
    let Some(hwnd) = find_hwnd_for_pid(pid) else {
        return Ok(None);
    };
    let mut r = RECT::default();
    // SAFETY: `GetWindowRect` writes screen coordinates for a valid `HWND`.
    if unsafe { GetWindowRect(hwnd, &mut r) }.is_ok() {
        Ok(Some(Rect {
            x: r.left as f32,
            y: r.top as f32,
            width: (r.right - r.left).max(0) as f32,
            height: (r.bottom - r.top).max(0) as f32,
        }))
    } else {
        Ok(None)
    }
}

pub fn capture_window_rgba(pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
    let hwnd = find_hwnd_for_pid(pid)
        .ok_or_else(|| cap_err(DiagnosticCode::Detached, format!("no window found for pid {pid}")))?;
    let mut r = RECT::default();
    // SAFETY: `GetWindowRect` reads dimensions of `hwnd`.
    unsafe { GetWindowRect(hwnd, &mut r) }
        .map_err(|e| cap_err(DiagnosticCode::EngineError, format!("GetWindowRect failed: {e}")))?;
    let width = (r.right - r.left).max(0) as u32;
    let height = (r.bottom - r.top).max(0) as u32;
    if width == 0 || height == 0 {
        return Err(cap_err(
            DiagnosticCode::EngineError,
            format!("target window for pid {pid} has zero size ({width}x{height})"),
        ));
    }

    // SAFETY: Acquires window DC, compatible memory DC, and a top-down 32-bit BGRA DIB section.
    let src_dc = unsafe { GetDC(Some(hwnd)) };
    let mem_dc = unsafe { CreateCompatibleDC(Some(src_dc)) };
    let bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let hbitmap = unsafe {
        CreateDIBSection(
            Some(mem_dc),
            &bmi,
            DIB_RGB_COLORS,
            &mut bits_ptr,
            None,
            0,
        )
    };
    let Ok(hbitmap) = hbitmap else {
        unsafe {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(Some(hwnd), src_dc);
        }
        return Err(cap_err(
            DiagnosticCode::EngineError,
            "CreateDIBSection failed during window capture",
        ));
    };

    let prev = unsafe { SelectObject(mem_dc, hbitmap.into()) };
    let printed = unsafe { PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT).as_bool() };
    let copied = if printed {
        true
    } else {
        unsafe { BitBlt(mem_dc, 0, 0, width as i32, height as i32, Some(src_dc), 0, 0, SRCCOPY) }
            .is_ok()
    };

    let byte_len = (width as usize) * (height as usize) * 4;
    let mut rgba = vec![0u8; byte_len];
    if copied && !bits_ptr.is_null() {
        // SAFETY: `bits_ptr` points to `byte_len` bytes of 32-bit BGRA DIB pixels until `DeleteObject`.
        let bgra = unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u8>(), byte_len) };
        for (dst, src) in rgba.chunks_exact_mut(4).zip(bgra.chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
    }

    unsafe {
        let _ = SelectObject(mem_dc, prev);
        let _ = DeleteObject(hbitmap.into());
        let _ = DeleteDC(mem_dc);
        let _ = ReleaseDC(Some(hwnd), src_dc);
    }

    if !copied {
        return Err(cap_err(
            DiagnosticCode::EngineError,
            format!("PrintWindow and BitBlt failed for pid {pid}"),
        ));
    }

    Ok(RenderedFrame {
        width,
        height,
        rgba,
    })
}
