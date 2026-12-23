//! Windows zero-copy compositor capture via Windows Graphics Capture (`WGC` -> `ID3D11Texture2D`)
//! with `PrintWindow(..., PW_RENDERFULLCONTENT)` fallback.
#![allow(unsafe_code)]

use crate::capture::{GpuFrameHandle, WindowInfo};
use crate::win_hwnd::{find_hwnd_for_pid, list_visible_hwnds};
use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect};
use std::ffi::c_void;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem};
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
use windows::core::{IInspectable, Interface, factory};

struct RoInitGuard(bool);
impl Drop for RoInitGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: Balanced with successful `RoInitialize` on this thread.
            unsafe { RoUninitialize() };
        }
    }
}

const PW_RENDERFULLCONTENT: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(2);

fn cap_err(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}

pub fn list_windows() -> Vec<WindowInfo> {
    list_visible_hwnds()
        .into_iter()
        .filter_map(|(hwnd, pid, title)| {
            let mut r = RECT::default();
            // SAFETY: `GetWindowRect` writes screen coordinates for a valid `HWND`.
            unsafe { GetWindowRect(hwnd, &mut r) }.ok()?;
            let width = (r.right - r.left).max(0) as f32;
            let height = (r.bottom - r.top).max(0) as f32;
            (width > 0.0 && height > 0.0).then_some(WindowInfo {
                pid,
                title,
                bounds: Rect {
                    x: r.left as f32,
                    y: r.top as f32,
                    width,
                    height,
                },
            })
        })
        .collect()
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

/// Capture an `ID3D11Texture2D` frame directly from Windows Graphics Capture (`WGC`) for `pid`.
pub fn capture_window_gpu_handle(pid: u32) -> Result<Option<GpuFrameHandle>, GameDiagnostic> {
    let Some(hwnd) = find_hwnd_for_pid(pid) else {
        return Err(cap_err(DiagnosticCode::Detached, format!("no window found for pid {pid}")));
    };
    // SAFETY: Initializes WinRT apartment with RAII uninit guard and creates a D3D11 hardware device.
    let _ro_guard = RoInitGuard(unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok());
    let mut d3d_dev: Option<ID3D11Device> = None;
    let levels = [D3D_FEATURE_LEVEL_11_0];
    let created = unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&levels),
            D3D11_SDK_VERSION,
            Some(&mut d3d_dev),
            None,
            None,
        )
    };
    let (Ok(()), Some(d3d_dev)) = (created, d3d_dev) else {
        return Ok(None);
    };
    let Ok(dxgi_dev) = d3d_dev.cast::<IDXGIDevice>() else {
        return Ok(None);
    };
    let Ok(inspectable): windows::core::Result<IInspectable> =
        (unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi_dev) })
    else {
        return Ok(None);
    };
    let Ok(winrt_dev) = inspectable.cast::<IDirect3DDevice>() else {
        return Ok(None);
    };
    let Ok(interop) = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>() else {
        return Ok(None);
    };
    let Ok(item): windows::core::Result<GraphicsCaptureItem> =
        (unsafe { interop.CreateForWindow(hwnd) })
    else {
        return Ok(None);
    };
    let Ok(size) = item.Size() else {
        return Ok(None);
    };
    if size.Width <= 0 || size.Height <= 0 {
        return Ok(None);
    }
    let Ok(pool) = Direct3D11CaptureFramePool::CreateFreeThreaded(
        &winrt_dev,
        DirectXPixelFormat::B8G8R8A8UIntNormalized,
        1,
        size,
    ) else {
        return Ok(None);
    };
    let Ok(session) = pool.CreateCaptureSession(&item) else {
        return Ok(None);
    };
    if session.StartCapture().is_err() {
        return Ok(None);
    }

    // Poll briefly for the compositor's first delivered GPU frame, copying into an owned
    // staging texture BEFORE closing the frame/pool so the backing surface cannot be recycled.
    let mut owned_tex: Option<(ID3D11Texture2D, u32, u32)> = None;
    for _ in 0..20 {
        if let Ok(frame) = pool.TryGetNextFrame() {
            if let Ok(surface) = frame.Surface()
                && let Ok(access) = surface.cast::<IDirect3DDxgiInterfaceAccess>()
                && let Ok(src_tex) = unsafe { access.GetInterface::<ID3D11Texture2D>() }
                && let Ok(ctx) = unsafe { d3d_dev.GetImmediateContext() }
            {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                unsafe { src_tex.GetDesc(&mut desc) };
                let mut copy_desc = desc;
                copy_desc.Usage = D3D11_USAGE_STAGING;
                copy_desc.BindFlags = 0;
                copy_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                copy_desc.MiscFlags = 0;
                let mut staging: Option<ID3D11Texture2D> = None;
                if unsafe { d3d_dev.CreateTexture2D(&copy_desc, None, Some(&mut staging)) }.is_ok()
                    && let Some(staging) = staging
                {
                    unsafe { ctx.CopyResource(&staging, &src_tex) };
                    owned_tex = Some((staging, desc.Width, desc.Height));
                }
            }
            let _ = frame.Close();
            if owned_tex.is_some() {
                break;
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let _ = session.Close();
    let _ = pool.Close();

    let Some((tex, width, height)) = owned_tex else {
        return Ok(None);
    };
    let raw_ptr = tex.into_raw() as usize;
    Ok(Some(GpuFrameHandle::D3d11Texture2D {
        texture_ptr: raw_ptr,
        width,
        height,
    }))
}

pub fn with_locked_strided_rgba<T>(
    handle: &GpuFrameHandle,
    f: impl FnOnce(&[u8], u32, u32, u32) -> Result<T, String>,
) -> Result<T, GameDiagnostic> {
    let frame = read_gpu_handle_rgba(handle)?;
    f(&frame.rgba, frame.width, frame.height, frame.width * 4).map_err(|message| {
        cap_err(DiagnosticCode::EngineError, message)
    })
}

pub fn read_gpu_handle_rgba(handle: &GpuFrameHandle) -> Result<RenderedFrame, GameDiagnostic> {
    let GpuFrameHandle::D3d11Texture2D { texture_ptr, .. } = handle else {
        return Err(cap_err(DiagnosticCode::Unsupported, "expected D3D11Texture2D handle"));
    };
    if *texture_ptr == 0 {
        return Err(cap_err(DiagnosticCode::EngineError, "null ID3D11Texture2D pointer"));
    }
    // SAFETY: Borrows live COM pointer, creates a staging texture on its device, maps BGRA -> RGBA.
    unsafe {
        let raw_ptr = *texture_ptr as *mut c_void;
        let tex = ID3D11Texture2D::from_raw_borrowed(&raw_ptr)
            .ok_or_else(|| cap_err(DiagnosticCode::EngineError, "invalid ID3D11Texture2D"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        tex.GetDesc(&mut desc);
        let device = tex
            .GetDevice()
            .map_err(|e| cap_err(DiagnosticCode::EngineError, format!("GetDevice: {e}")))?;
        let ctx = device
            .GetImmediateContext()
            .map_err(|e| cap_err(DiagnosticCode::EngineError, format!("GetImmediateContext: {e}")))?;

        let (staging_owned, map_target): (Option<ID3D11Texture2D>, &ID3D11Texture2D) =
            if desc.Usage == D3D11_USAGE_STAGING && (desc.CPUAccessFlags & (D3D11_CPU_ACCESS_READ.0 as u32)) != 0 {
                (None, tex)
            } else {
                let mut staging_desc = desc;
                staging_desc.Usage = D3D11_USAGE_STAGING;
                staging_desc.BindFlags = 0;
                staging_desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                staging_desc.MiscFlags = 0;
                let mut staging: Option<ID3D11Texture2D> = None;
                device
                    .CreateTexture2D(&staging_desc, None, Some(&mut staging))
                    .map_err(|e| cap_err(DiagnosticCode::EngineError, format!("CreateTexture2D: {e}")))?;
                let staging = staging.ok_or_else(|| cap_err(DiagnosticCode::EngineError, "null staging tex"))?;
                ctx.CopyResource(&staging, tex);
                (Some(staging), tex)
            };
        let target = staging_owned.as_ref().unwrap_or(map_target);

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        ctx.Map(target, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| cap_err(DiagnosticCode::EngineError, format!("Map staging: {e}")))?;

        let width = desc.Width as usize;
        let height = desc.Height as usize;
        let pitch = mapped.RowPitch as usize;
        let mut rgba = vec![0u8; width * height * 4];
        let base = mapped.pData.cast::<u8>();
        if !base.is_null() && pitch >= width * 4 {
            for y in 0..height {
                let row = std::slice::from_raw_parts(base.add(y * pitch), width * 4);
                let dst_row = &mut rgba[y * width * 4..(y + 1) * width * 4];
                for (dst, src) in dst_row
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0.iter())
                {
                    dst[0] = src[2];
                    dst[1] = src[1];
                    dst[2] = src[0];
                    dst[3] = 255;
                }
            }
        }
        ctx.Unmap(target, 0);
        Ok(RenderedFrame {
            width: desc.Width,
            height: desc.Height,
            rgba,
        })
    }
}

pub fn release_gpu_handle(handle: &GpuFrameHandle) {
    if let GpuFrameHandle::D3d11Texture2D { texture_ptr, .. } = handle
        && *texture_ptr != 0
    {
        // SAFETY: Reclaims ownership of the COM pointer created by `into_raw()` and releases it.
        let _owned = unsafe { ID3D11Texture2D::from_raw(*texture_ptr as *mut c_void) };
    }
}

pub fn capture_window_rgba(pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
    if let Ok(Some(handle)) = capture_window_gpu_handle(pid) {
        let res = read_gpu_handle_rgba(&handle);
        handle.release();
        if res.is_ok() {
            return res;
        }
    }
    capture_window_print_window(pid)
}

fn capture_window_print_window(pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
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
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut bits_ptr: *mut c_void = std::ptr::null_mut();
    let hbitmap = unsafe {
        CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
    };
    let Ok(hbitmap) = hbitmap else {
        unsafe {
            let _ = DeleteDC(mem_dc);
            let _ = ReleaseDC(Some(hwnd), src_dc);
        }
        return Err(cap_err(DiagnosticCode::EngineError, "CreateDIBSection failed"));
    };

    let prev = unsafe { SelectObject(mem_dc, hbitmap.into()) };
    let printed = unsafe { PrintWindow(hwnd, mem_dc, PW_RENDERFULLCONTENT).as_bool() };
    let copied = printed
        || unsafe { BitBlt(mem_dc, 0, 0, width as i32, height as i32, Some(src_dc), 0, 0, SRCCOPY) }
            .is_ok();

    let byte_len = (width as usize) * (height as usize) * 4;
    let mut rgba = vec![0u8; byte_len];
    if copied && !bits_ptr.is_null() {
        // SAFETY: `bits_ptr` points to `byte_len` bytes of 32-bit BGRA DIB pixels until `DeleteObject`.
        let bgra = unsafe { std::slice::from_raw_parts(bits_ptr.cast::<u8>(), byte_len) };
        for (dst, src) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(bgra.as_chunks::<4>().0.iter())
        {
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
        return Err(cap_err(DiagnosticCode::EngineError, format!("PrintWindow/BitBlt failed for pid {pid}")));
    }

    Ok(RenderedFrame { width, height, rgba })
}
