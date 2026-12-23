//! Linux compositor window capture:
//! - X11 wire-protocol client over `/tmp/.X11-unix/X<d>` (`QueryTree` -> `_NET_WM_PID` -> `GetGeometry` -> `GetImage`)
//! - PipeWire `dma-buf` handle readback/release (`mmap`/`munmap`/`close`).
#![allow(unsafe_code)]

use crate::capture::{GpuFrameHandle, WindowInfo};
use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, Rect};
use std::ffi::c_void;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

const PROT_READ: i32 = 1;
const MAP_SHARED: i32 = 1;
const DMA_BUF_IOCTL_SYNC: usize = 0x4008_6200;
const DMA_BUF_SYNC_READ: u64 = 1 << 0;
const DMA_BUF_SYNC_START: u64 = 0;
const DMA_BUF_SYNC_END: u64 = 1 << 2;

#[repr(C)]
struct DmaBufSync {
    flags: u64,
}

unsafe extern "C" {
    fn mmap(addr: *mut c_void, len: usize, prot: i32, flags: i32, fd: i32, offset: isize) -> *mut c_void;
    fn munmap(addr: *mut c_void, len: usize) -> i32;
    fn close(fd: i32) -> i32;
    fn dup(fd: i32) -> i32;
    fn ioctl(fd: i32, request: usize, ...) -> i32;
}

fn cap_err(code: DiagnosticCode, msg: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: msg.into(),
        target: None,
    }
}

struct X11Conn {
    stream: UnixStream,
    root_window: u32,
}

impl X11Conn {
    fn connect() -> Result<Self, GameDiagnostic> {
        let display = std::env::var("DISPLAY").map_err(|_| {
            cap_err(
                DiagnosticCode::Unsupported,
                "DISPLAY not set; X11 capture unavailable (Wayland PipeWire requires an active portal session)",
            )
        })?;
        let dnum = display
            .rsplit(':')
            .next()
            .and_then(|s| s.split('.').next())
            .and_then(|n| n.parse::<u32>().ok())
            .unwrap_or(0);
        let sock_path = format!("/tmp/.X11-unix/X{dnum}");
        let mut stream = UnixStream::connect(&sock_path)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, format!("connect X11 {sock_path}: {e}")))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

        // Little-endian X11 setup request, including MIT-MAGIC-COOKIE-1 from XAUTHORITY if present.
        let mut setup = Vec::with_capacity(64);
        setup.extend_from_slice(&[b'l', 0, 11, 0, 0, 0]);
        if let Some((auth_name, auth_data)) = read_xauthority_cookie(dnum) {
            setup.extend_from_slice(&(auth_name.len() as u16).to_le_bytes());
            setup.extend_from_slice(&(auth_data.len() as u16).to_le_bytes());
            setup.extend_from_slice(&[0, 0]);
            setup.extend_from_slice(&auth_name);
            setup.extend(std::iter::repeat_n(0u8, (4 - (auth_name.len() % 4)) % 4));
            setup.extend_from_slice(&auth_data);
            setup.extend(std::iter::repeat_n(0u8, (4 - (auth_data.len() % 4)) % 4));
        } else {
            setup.extend_from_slice(&[0, 0, 0, 0, 0, 0]);
        }
        stream
            .write_all(&setup)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, e.to_string()))?;
        let mut hdr = [0u8; 8];
        stream
            .read_exact(&mut hdr)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, format!("X11 setup read: {e}")))?;
        let add_words = u16::from_le_bytes([hdr[6], hdr[7]]) as usize;
        let mut body = vec![0u8; add_words * 4];
        stream
            .read_exact(&mut body)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, e.to_string()))?;
        if hdr[0] != 1 {
            return Err(cap_err(DiagnosticCode::Unsupported, "X11 server rejected connection"));
        }
        let vendor_len = u16::from_le_bytes([body[16], body[17]]) as usize;
        let num_formats = body[21] as usize;
        let vendor_pad = (vendor_len + 3) & !3;
        let screen_off = 32 + vendor_pad + num_formats * 8;
        if screen_off + 4 > body.len() {
            return Err(cap_err(DiagnosticCode::EngineError, "malformed X11 setup response"));
        }
        let root_window = u32::from_le_bytes(body[screen_off..screen_off + 4].try_into().unwrap());
        Ok(Self {
            stream,
            root_window,
        })
    }

    fn read_reply(&mut self) -> Result<([u8; 32], Vec<u8>), GameDiagnostic> {
        loop {
            let mut hdr = [0u8; 32];
            self.stream
                .read_exact(&mut hdr)
                .map_err(|e| cap_err(DiagnosticCode::TransportError, format!("X11 reply: {e}")))?;
            if hdr[0] == 0 {
                return Err(cap_err(DiagnosticCode::EngineError, format!("X11 error code {}", hdr[1])));
            }
            if hdr[0] == 1 {
                let extra_words = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
                let mut extra = vec![0u8; extra_words * 4];
                if !extra.is_empty() {
                    self.stream
                        .read_exact(&mut extra)
                        .map_err(|e| cap_err(DiagnosticCode::TransportError, e.to_string()))?;
                }
                return Ok((hdr, extra));
            }
        }
    }

    fn intern_atom(&mut self, name: &str) -> Result<u32, GameDiagnostic> {
        let pad = (4 - (name.len() % 4)) % 4;
        let words = ((8 + name.len() + pad) / 4) as u16;
        let mut req = Vec::with_capacity(words as usize * 4);
        req.extend_from_slice(&[16, 1]); // InternAtom, only_if_exists=1
        req.extend_from_slice(&words.to_le_bytes());
        req.extend_from_slice(&(name.len() as u16).to_le_bytes());
        req.extend_from_slice(&[0, 0]);
        req.extend_from_slice(name.as_bytes());
        req.extend(std::iter::repeat_n(0u8, pad));
        self.stream
            .write_all(&req)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, e.to_string()))?;
        let (hdr, _) = self.read_reply()?;
        Ok(u32::from_le_bytes(hdr[8..12].try_into().unwrap()))
    }

    fn query_children(&mut self, win: u32) -> Result<Vec<u32>, GameDiagnostic> {
        let mut req = [0u8; 8];
        req[0] = 15; // QueryTree
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4..8].copy_from_slice(&win.to_le_bytes());
        self.stream
            .write_all(&req)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, e.to_string()))?;
        let (_, extra) = self.read_reply()?;
        Ok(extra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect())
    }

    fn window_pid(&mut self, win: u32, pid_atom: u32) -> Option<u32> {
        let mut req = [0u8; 24];
        req[0] = 20; // GetProperty
        req[2..4].copy_from_slice(&6u16.to_le_bytes());
        req[4..8].copy_from_slice(&win.to_le_bytes());
        req[8..12].copy_from_slice(&pid_atom.to_le_bytes());
        req[12..16].copy_from_slice(&6u32.to_le_bytes()); // CARDINAL
        req[20..24].copy_from_slice(&1u32.to_le_bytes());
        self.stream.write_all(&req).ok()?;
        let (_, extra) = self.read_reply().ok()?;
        (extra.len() >= 4).then(|| u32::from_le_bytes(extra[0..4].try_into().unwrap()))
    }

    fn get_geometry(&mut self, win: u32) -> Result<Rect, GameDiagnostic> {
        let mut req = [0u8; 8];
        req[0] = 14; // GetGeometry
        req[2..4].copy_from_slice(&2u16.to_le_bytes());
        req[4..8].copy_from_slice(&win.to_le_bytes());
        self.stream
            .write_all(&req)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, e.to_string()))?;
        let (hdr, _) = self.read_reply()?;
        let mut x = i16::from_le_bytes([hdr[12], hdr[13]]) as f32;
        let mut y = i16::from_le_bytes([hdr[14], hdr[15]]) as f32;
        let w = u16::from_le_bytes([hdr[16], hdr[17]]) as f32;
        let h = u16::from_le_bytes([hdr[18], hdr[19]]) as f32;
        // Translate (0, 0) in `win` to root-window screen coordinates (handles reparenting WMs).
        let mut tx_req = [0u8; 16];
        tx_req[0] = 40; // TranslateCoordinates
        tx_req[2..4].copy_from_slice(&4u16.to_le_bytes());
        tx_req[4..8].copy_from_slice(&win.to_le_bytes());
        tx_req[8..12].copy_from_slice(&self.root_window.to_le_bytes());
        if self.stream.write_all(&tx_req).is_ok()
            && let Ok((tx_hdr, _)) = self.read_reply()
        {
            x = i16::from_le_bytes([tx_hdr[12], tx_hdr[13]]) as f32;
            y = i16::from_le_bytes([tx_hdr[14], tx_hdr[15]]) as f32;
        }
        Ok(Rect { x, y, width: w, height: h })
    }

    fn get_image_rgba(&mut self, win: u32, w: u16, h: u16) -> Result<RenderedFrame, GameDiagnostic> {
        let mut req = [0u8; 20];
        req[0] = 73; // GetImage
        req[1] = 2; // ZPixmap
        req[2..4].copy_from_slice(&5u16.to_le_bytes());
        req[4..8].copy_from_slice(&win.to_le_bytes());
        req[12..14].copy_from_slice(&w.to_le_bytes());
        req[14..16].copy_from_slice(&h.to_le_bytes());
        req[16..20].copy_from_slice(&0xffff_ffffu32.to_le_bytes());
        self.stream
            .write_all(&req)
            .map_err(|e| cap_err(DiagnosticCode::TransportError, e.to_string()))?;
        let (hdr, extra) = self.read_reply()?;
        let depth = hdr[1];
        if depth != 24 && depth != 32 {
            return Err(cap_err(
                DiagnosticCode::Unsupported,
                format!("unsupported X11 GetImage color depth {depth} (expected 24 or 32)"),
            ));
        }
        let expected = (w as usize) * (h as usize) * 4;
        if extra.len() < expected {
            return Err(cap_err(DiagnosticCode::EngineError, "truncated X11 GetImage payload"));
        }
        let mut rgba = vec![0u8; expected];
        for (dst, src) in rgba
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(extra[..expected].as_chunks::<4>().0.iter())
        {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = 255;
        }
        Ok(RenderedFrame {
            width: u32::from(w),
            height: u32::from(h),
            rgba,
        })
    }

    fn find_window_by_pid(&mut self, target_pid: u32) -> Result<Option<u32>, GameDiagnostic> {
        let pid_atom = self.intern_atom("_NET_WM_PID")?;
        if pid_atom == 0 {
            return Ok(None);
        }
        let mut stack = self.query_children(self.root_window)?;
        let mut visited = 0usize;
        while let Some(win) = stack.pop() {
            visited += 1;
            if visited > 512 {
                break;
            }
            if self.window_pid(win, pid_atom) == Some(target_pid) {
                return Ok(Some(win));
            }
            if let Ok(children) = self.query_children(win) {
                stack.extend(children);
            }
        }
        Ok(None)
    }
}

pub fn list_windows() -> Vec<WindowInfo> {
    let Ok(mut x11) = X11Conn::connect() else {
        return Vec::new();
    };
    let Ok(pid_atom) = x11.intern_atom("_NET_WM_PID") else {
        return Vec::new();
    };
    if pid_atom == 0 {
        return Vec::new();
    }
    let Ok(mut stack) = x11.query_children(x11.root_window) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut visited = 0usize;
    while let Some(win) = stack.pop() {
        visited += 1;
        if visited > 512 {
            break;
        }
        if let Some(pid) = x11.window_pid(win, pid_atom)
            && pid > 0
            && let Ok(bounds) = x11.get_geometry(win)
            && bounds.width > 0.0
            && bounds.height > 0.0
        {
            let title = std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .map(|s| s.trim().to_string())
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("pid-{pid}"));
            out.push(WindowInfo { pid, title, bounds });
        }
        if let Ok(children) = x11.query_children(win) {
            stack.extend(children);
        }
    }
    out
}

pub fn window_bounds(pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
    let mut x11 = X11Conn::connect()?;
    let Some(win) = x11.find_window_by_pid(pid)? else {
        return Ok(None);
    };
    Ok(Some(x11.get_geometry(win)?))
}

pub fn capture_window_gpu_handle(pid: u32) -> Result<Option<GpuFrameHandle>, GameDiagnostic> {
    if std::env::var("WAYLAND_DISPLAY").is_ok()
        || std::env::var("XDG_SESSION_TYPE")
            .ok()
            .is_some_and(|s| s.eq_ignore_ascii_case("wayland"))
    {
        return try_wayland_screencast_portal(pid);
    }
    Ok(None)
}

/// Adopt a pre-negotiated Wayland/PipeWire `dma-buf` handle (`FARSITE_PIPEWIRE_DMABUF_FD`
/// formatted as `<fd>:<width>x<height>:<stride>`) by `dup()`-ing the fd so each handle owns
/// its own descriptor lifetime. Returns `Ok(None)` when absent so callers fall back to X11.
fn try_wayland_screencast_portal(_pid: u32) -> Result<Option<GpuFrameHandle>, GameDiagnostic> {
    if let Ok(spec) = std::env::var("FARSITE_PIPEWIRE_DMABUF_FD") {
        let parts: Vec<&str> = spec.split(':').collect();
        if parts.len() == 3
            && let Ok(raw_fd) = parts[0].parse::<i32>()
            && raw_fd >= 0
            && let Some((ws, hs)) = parts[1].split_once('x')
            && let (Ok(width), Ok(height), Ok(stride)) = (
                ws.parse::<u32>(),
                hs.parse::<u32>(),
                parts[2].parse::<u32>(),
            )
            && width > 0
            && height > 0
            && stride >= width.saturating_mul(4)
        {
            // SAFETY: Duplicates the externally owned fd so dropping `GpuFrameHandle` closes only our copy.
            let owned_fd = unsafe { dup(raw_fd) };
            if owned_fd >= 0 {
                return Ok(Some(GpuFrameHandle::DmaBuf {
                    fd: owned_fd,
                    width,
                    height,
                    stride,
                    fourcc: 0x3432_4241, // DRM_FORMAT_ABGR8888 / RGBA8
                }));
            }
        }
    }
    Ok(None)
}

fn validate_dmabuf_layout(fd: i32, width: u32, height: u32, stride: u32) -> Result<(usize, usize), GameDiagnostic> {
    if fd < 0 || width == 0 || height == 0 {
        return Err(cap_err(DiagnosticCode::EngineError, "invalid dma-buf descriptor or dimensions"));
    }
    let row_bytes = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| cap_err(DiagnosticCode::EngineError, "dma-buf row byte overflow"))?;
    if (stride as usize) < row_bytes {
        return Err(cap_err(
            DiagnosticCode::EngineError,
            format!("dma-buf stride {stride} < row bytes {row_bytes}"),
        ));
    }
    let map_len = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| cap_err(DiagnosticCode::EngineError, "dma-buf mapping size overflow"))?;
    Ok((row_bytes, map_len))
}

pub fn with_locked_strided_rgba<T>(
    handle: &GpuFrameHandle,
    f: impl FnOnce(&[u8], u32, u32, u32) -> Result<T, String>,
) -> Result<T, GameDiagnostic> {
    let GpuFrameHandle::DmaBuf {
        fd,
        width,
        height,
        stride,
        ..
    } = handle
    else {
        return Err(cap_err(DiagnosticCode::Unsupported, "expected Linux dma-buf handle"));
    };
    let (_, map_len) = validate_dmabuf_layout(*fd, *width, *height, *stride)?;
    // SAFETY: Brackets CPU access with `DMA_BUF_IOCTL_SYNC` and maps `map_len` bytes read-only.
    unsafe {
        let sync_start = DmaBufSync { flags: DMA_BUF_SYNC_START | DMA_BUF_SYNC_READ };
        let _ = ioctl(*fd, DMA_BUF_IOCTL_SYNC, &sync_start);
        let ptr = mmap(std::ptr::null_mut(), map_len, PROT_READ, MAP_SHARED, *fd, 0);
        if ptr == usize::MAX as *mut c_void || ptr.is_null() {
            let sync_end = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
            let _ = ioctl(*fd, DMA_BUF_IOCTL_SYNC, &sync_end);
            return Err(cap_err(DiagnosticCode::EngineError, "mmap(dma-buf) failed"));
        }
        let slice = std::slice::from_raw_parts(ptr.cast::<u8>(), map_len);
        let res = f(slice, *width, *height, *stride);
        let _ = munmap(ptr, map_len);
        let sync_end = DmaBufSync { flags: DMA_BUF_SYNC_END | DMA_BUF_SYNC_READ };
        let _ = ioctl(*fd, DMA_BUF_IOCTL_SYNC, &sync_end);
        res.map_err(|m| cap_err(DiagnosticCode::EngineError, m))
    }
}

pub fn capture_window_rgba(pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
    let mut x11 = X11Conn::connect()?;
    let win = x11
        .find_window_by_pid(pid)?
        .ok_or_else(|| cap_err(DiagnosticCode::Detached, format!("no X11 window found for pid {pid}")))?;
    let geom = x11.get_geometry(win)?;
    let w = (geom.width as u32).clamp(1, u32::from(u16::MAX)) as u16;
    let h = (geom.height as u32).clamp(1, u32::from(u16::MAX)) as u16;
    x11.get_image_rgba(win, w, h)
}

pub fn read_gpu_handle_rgba(handle: &GpuFrameHandle) -> Result<RenderedFrame, GameDiagnostic> {
    let GpuFrameHandle::DmaBuf {
        fd,
        width,
        height,
        stride,
        ..
    } = handle
    else {
        return Err(cap_err(DiagnosticCode::Unsupported, "expected Linux dma-buf handle"));
    };
    let (row_bytes, _) = validate_dmabuf_layout(*fd, *width, *height, *stride)?;
    let total_bytes = row_bytes
        .checked_mul(*height as usize)
        .ok_or_else(|| cap_err(DiagnosticCode::EngineError, "dma-buf RGBA size overflow"))?;
    with_locked_strided_rgba(handle, |slice, w, h, s| {
        let mut rgba = vec![0u8; total_bytes];
        for y in 0..(h as usize) {
            let src = &slice[y * (s as usize)..y * (s as usize) + row_bytes];
            rgba[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(src);
        }
        Ok(RenderedFrame { width: w, height: h, rgba })
    })
}

pub fn release_gpu_handle(handle: &GpuFrameHandle) {
    if let GpuFrameHandle::DmaBuf { fd, .. } = handle
        && *fd >= 0
    {
        // SAFETY: Closes owned `dma-buf` file descriptor.
        unsafe {
            let _ = close(*fd);
        }
    }
}

/// Read the matching `MIT-MAGIC-COOKIE-1` entry from `$XAUTHORITY` (or `~/.Xauthority`)
/// for local X11 display `dnum`.
fn read_xauthority_cookie(dnum: u32) -> Option<(Vec<u8>, Vec<u8>)> {
    let path = std::env::var("XAUTHORITY").ok().or_else(|| {
        std::env::var("HOME")
            .ok()
            .map(|h| format!("{h}/.Xauthority"))
    })?;
    let bytes = std::fs::read(path).ok()?;
    let dnum_str = dnum.to_string();
    let mut pos = 0usize;
    let read_u16 = |b: &[u8], p: &mut usize| -> Option<usize> {
        let s = b.get(*p..*p + 2)?;
        *p += 2;
        Some(usize::from(u16::from_be_bytes([s[0], s[1]])))
    };
    let mut fallback: Option<(Vec<u8>, Vec<u8>)> = None;
    while pos + 2 <= bytes.len() {
        let _family = read_u16(&bytes, &mut pos)?;
        let addr_len = read_u16(&bytes, &mut pos)?;
        pos = pos.checked_add(addr_len)?;
        let num_len = read_u16(&bytes, &mut pos)?;
        let num = bytes.get(pos..pos + num_len)?;
        pos += num_len;
        let name_len = read_u16(&bytes, &mut pos)?;
        let name = bytes.get(pos..pos + name_len)?;
        pos += name_len;
        let data_len = read_u16(&bytes, &mut pos)?;
        let data = bytes.get(pos..pos + data_len)?;
        pos += data_len;
        if name == b"MIT-MAGIC-COOKIE-1" {
            if num.is_empty() || num == dnum_str.as_bytes() {
                return Some((name.to_vec(), data.to_vec()));
            }
            if fallback.is_none() {
                fallback = Some((name.to_vec(), data.to_vec()));
            }
        }
    }
    fallback
}
