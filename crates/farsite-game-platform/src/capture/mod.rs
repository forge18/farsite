//! Cross-OS Zero-Copy Compositor Capture provider:
//! - macOS: `CGWindowList` + `IOSurface` GPU-backed surface (`GpuFrameHandle::Iosurface`)
//! - Windows: Windows Graphics Capture (`WGC` -> `ID3D11Texture2D`, `GpuFrameHandle::D3d11Texture2D`)
//!   with `PrintWindow` fallback
//! - Linux: X11 wire-protocol `GetImage` + PipeWire `dma-buf` (`GpuFrameHandle::DmaBuf`)

use farsite_core::image_ops::RenderedFrame;
use farsite_game_proto::{GameDiagnostic, Rect};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod linux;

/// Native OS GPU surface handle returned by compositor capture for direct import into `wgpu`.
///
/// Owns its underlying OS handle (`IOSurfaceRef`, `ID3D11Texture2D*`, or `dma-buf` fd) and
/// releases it automatically on [`Drop`]. Intentionally not `Clone` to prevent double-free.
#[derive(Debug, PartialEq, Eq)]
pub enum GpuFrameHandle {
    /// macOS `IOSurfaceRef` (retained; released via `CFRelease` on drop).
    Iosurface {
        surface_ptr: usize,
        width: u32,
        height: u32,
        bytes_per_row: u32,
    },
    /// Windows `ID3D11Texture2D*` (owned COM pointer; released on drop).
    D3d11Texture2D {
        texture_ptr: usize,
        width: u32,
        height: u32,
    },
    /// Linux PipeWire `dma-buf` file descriptor (owned; closed on drop).
    DmaBuf {
        fd: i32,
        width: u32,
        height: u32,
        stride: u32,
        fourcc: u32,
    },
}

impl Drop for GpuFrameHandle {
    fn drop(&mut self) {
        #[cfg(target_os = "macos")]
        macos::release_gpu_handle(self);
        #[cfg(target_os = "windows")]
        windows::release_gpu_handle(self);
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        linux::release_gpu_handle(self);
    }
}

impl GpuFrameHandle {
    pub const fn dimensions(&self) -> (u32, u32) {
        match self {
            Self::Iosurface { width, height, .. }
            | Self::D3d11Texture2D { width, height, .. }
            | Self::DmaBuf { width, height, .. } => (*width, *height),
        }
    }

    /// Extract tightly packed RGBA8 pixels from a native GPU surface handle on demand
    /// (used only when downloading triggered keyframes or software fallback).
    pub fn read_rgba(&self) -> Result<RenderedFrame, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::read_gpu_handle_rgba(self)
        }
        #[cfg(target_os = "windows")]
        {
            windows::read_gpu_handle_rgba(self)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::read_gpu_handle_rgba(self)
        }
    }

    /// Borrow the underlying strided RGBA8 bytes directly from a locked GPU surface
    /// (`IOSurface` / `dma-buf` / mapped staging texture) so `wgpu::Queue::write_texture`
    /// can ingest the surface without an extra CPU frame copy.
    pub fn with_locked_strided_rgba<T>(
        &self,
        f: impl FnOnce(&[u8], u32, u32, u32) -> Result<T, String>,
    ) -> Result<T, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::with_locked_strided_rgba(self, f)
        }
        #[cfg(target_os = "windows")]
        {
            windows::with_locked_strided_rgba(self, f)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::with_locked_strided_rgba(self, f)
        }
    }

    /// Explicitly drop and release the owned OS handle.
    pub fn release(self) {
        drop(self);
    }
}

/// Read-only metadata for a visible top-level OS window owned by a process.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub pid: u32,
    pub title: String,
    pub bounds: Rect,
}

/// Enumerate visible top-level OS windows without injection.
pub fn list_windows() -> Vec<WindowInfo> {
    #[cfg(target_os = "macos")]
    {
        macos::list_windows()
    }
    #[cfg(target_os = "windows")]
    {
        windows::list_windows()
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        linux::list_windows()
    }
}

/// Find a visible top-level window owned by `root_pid` or any of its descendant processes.
/// Essential when launching via a runtime/build wrapper (`dotnet`, `java`, `python3`, etc.).
pub fn find_descendant_window_for_pid(root_pid: u32) -> Option<WindowInfo> {
    if root_pid == 0 {
        return None;
    }
    let windows = list_windows();
    if let Some(direct) = windows.iter().find(|w| w.pid == root_pid) {
        return Some(direct.clone());
    }
    let descendants = collect_descendant_pids(root_pid);
    windows
        .into_iter()
        .find(|w| descendants.contains(&w.pid))
}

/// Return true if `candidate_pid` is a live strict descendant of `root_pid`.
pub fn is_descendant_pid(root_pid: u32, candidate_pid: u32) -> bool {
    if root_pid == 0 || candidate_pid == 0 || candidate_pid == root_pid {
        return false;
    }
    collect_descendant_pids(root_pid).contains(&candidate_pid)
}

fn collect_descendant_pids(root_pid: u32) -> std::collections::HashSet<u32> {
    let mut children_by_parent: std::collections::HashMap<u32, Vec<u32>> =
        std::collections::HashMap::new();
    #[cfg(unix)]
    {
        if let Ok(out) = std::process::Command::new("ps")
            .args(["-eo", "pid=,ppid="])
            .output()
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let mut parts = line.split_whitespace();
                if let (Some(p_s), Some(pp_s)) = (parts.next(), parts.next())
                    && let (Ok(pid), Ok(ppid)) = (p_s.parse::<u32>(), pp_s.parse::<u32>())
                {
                    children_by_parent.entry(ppid).or_default().push(pid);
                }
            }
        }
    }
    #[cfg(windows)]
    {
        if let Ok(out) = std::process::Command::new("wmic")
            .args(["process", "get", "ProcessId,ParentProcessId"])
            .output()
            && out.status.success()
        {
            for line in String::from_utf8_lossy(&out.stdout).lines().skip(1) {
                let cols: Vec<&str> = line.split_whitespace().collect();
                if cols.len() >= 2
                    && let (Ok(ppid), Ok(pid)) = (cols[0].parse::<u32>(), cols[1].parse::<u32>())
                {
                    children_by_parent.entry(ppid).or_default().push(pid);
                }
            }
        }
    }
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![root_pid];
    while let Some(cur) = stack.pop() {
        if let Some(kids) = children_by_parent.get(&cur) {
            for &kid in kids {
                if visited.insert(kid) {
                    stack.push(kid);
                }
            }
        }
    }
    visited
}

/// Zero-injection OS compositor window capture interface.
pub trait CompositorCaptureProvider: Send + Sync {
    fn capture_window_rgba(&self, pid: u32) -> Result<RenderedFrame, GameDiagnostic>;

    /// Capture a native GPU surface handle (`IOSurface` / `ID3D11Texture2D` / `dma-buf`)
    /// when supported by the host compositor; returns `Ok(None)` to use `capture_window_rgba`.
    fn capture_window_gpu_handle(&self, _pid: u32) -> Result<Option<GpuFrameHandle>, GameDiagnostic> {
        Ok(None)
    }

    fn window_bounds(&self, _pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
        Ok(None)
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        Vec::new()
    }
}

/// Native OS compositor capture provider selected at compile time.
#[derive(Debug, Default, Clone, Copy)]
pub struct NativeCompositorCaptureProvider;

impl CompositorCaptureProvider for NativeCompositorCaptureProvider {
    fn capture_window_rgba(&self, pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::capture_window_rgba(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::capture_window_rgba(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::capture_window_rgba(pid)
        }
    }

    fn capture_window_gpu_handle(&self, pid: u32) -> Result<Option<GpuFrameHandle>, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::capture_window_gpu_handle(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::capture_window_gpu_handle(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::capture_window_gpu_handle(pid)
        }
    }

    fn window_bounds(&self, pid: u32) -> Result<Option<Rect>, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::window_bounds(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::window_bounds(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::window_bounds(pid)
        }
    }

    fn list_windows(&self) -> Vec<WindowInfo> {
        list_windows()
    }
}
