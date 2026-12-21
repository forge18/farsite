//! Cross-OS Core Process Telemetry provider (`farsite-game-platform`):
//! - Resident memory (`memory_mb`) & CPU time (`cpu_time_ms`) for any live game PID
//! - Process liveness probe (`is_process_alive`) for daemon session reaping
//! - Per-PID stdout/stderr ring buffer for adapters delegating `drain_logs` via `UseCoreDefault`.

use farsite_game_adapter::LogRingBuffer;
pub use farsite_game_adapter::resolve_localhost_peer_pid;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, LogEntry, LogLevel, PerfMetrics};
use std::collections::HashMap;
use std::sync::Mutex;

/// Core OS process telemetry + process log provider used when an adapter returns `UseCoreDefault`.
pub trait ProcessTelemetryProvider: Send + Sync {
    fn sample_process_metrics(&self, pid: u32) -> Result<PerfMetrics, GameDiagnostic>;
    fn is_process_alive(&self, pid: u32) -> bool;
    fn push_process_log(&self, pid: u32, level: LogLevel, source: &str, message: &str);
    fn drain_process_logs(&self, pid: u32, since_seq: u64) -> Vec<LogEntry>;
}

/// Native OS process telemetry provider.
pub struct NativeProcessTelemetryProvider {
    logs: Mutex<HashMap<u32, LogRingBuffer>>,
}

impl Default for NativeProcessTelemetryProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl NativeProcessTelemetryProvider {
    pub fn new() -> Self {
        Self {
            logs: Mutex::new(HashMap::new()),
        }
    }
}

impl ProcessTelemetryProvider for NativeProcessTelemetryProvider {
    fn sample_process_metrics(&self, pid: u32) -> Result<PerfMetrics, GameDiagnostic> {
        #[cfg(target_os = "macos")]
        {
            macos::sample_process_metrics(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::sample_process_metrics(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::sample_process_metrics(pid)
        }
    }

    fn is_process_alive(&self, pid: u32) -> bool {
        #[cfg(target_os = "macos")]
        {
            macos::is_process_alive(pid)
        }
        #[cfg(target_os = "windows")]
        {
            windows::is_process_alive(pid)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            linux::is_process_alive(pid)
        }
    }

    fn push_process_log(&self, pid: u32, level: LogLevel, source: &str, message: &str) {
        if let Ok(mut map) = self.logs.lock() {
            map.entry(pid)
                .or_default()
                .push(level, source, message, None);
        }
    }

    fn drain_process_logs(&self, pid: u32, since_seq: u64) -> Vec<LogEntry> {
        if let Ok(map) = self.logs.lock()
            && let Some(buf) = map.get(&pid)
        {
            return buf.drain_since(since_seq);
        }
        Vec::new()
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use super::*;
    use std::ffi::c_void;

    const PROC_PIDTASKINFO: i32 = 4;

    #[repr(C)]
    #[derive(Default)]
    struct ProcTaskInfo {
        pti_virtual_size: u64,
        pti_resident_size: u64,
        pti_total_user: u64,
        pti_total_system: u64,
        pti_threads_user: u64,
        pti_threads_system: u64,
        pti_policy: i32,
        pti_faults: i32,
        pti_pageins: i32,
        pti_cow_faults: i32,
        pti_messages_sent: i32,
        pti_messages_received: i32,
        pti_syscalls_mach: i32,
        pti_syscalls_unix: i32,
        pti_csw: i32,
        pti_threadnum: i32,
        pti_numrunning: i32,
        pti_priority: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct MachTimebaseInfo {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        fn proc_pidinfo(
            pid: i32,
            flavor: i32,
            arg: u64,
            buffer: *mut c_void,
            buffersize: i32,
        ) -> i32;
        fn kill(pid: i32, sig: i32) -> i32;
        fn mach_timebase_info(info: *mut MachTimebaseInfo) -> i32;
    }

    pub fn is_process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        // SAFETY: `kill(pid, 0)` checks process existence without sending a signal.
        let rc = unsafe { kill(pid as i32, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(1) // EPERM means alive, other user
    }

    pub fn sample_process_metrics(pid: u32) -> Result<PerfMetrics, GameDiagnostic> {
        let mut info = ProcTaskInfo::default();
        let size = std::mem::size_of::<ProcTaskInfo>() as i32;
        // SAFETY: `info` is a valid C-compatible `proc_taskinfo` buffer of `size` bytes.
        let got = unsafe {
            proc_pidinfo(
                pid as i32,
                PROC_PIDTASKINFO,
                0,
                (&mut info as *mut ProcTaskInfo).cast::<c_void>(),
                size,
            )
        };
        if got <= 0 {
            return Err(GameDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("proc_pidinfo unavailable for pid {pid}"),
                target: None,
            });
        }
        let memory_mb = info.pti_resident_size as f32 / (1024.0 * 1024.0);
        let mut tb = MachTimebaseInfo { numer: 1, denom: 1 };
        // SAFETY: `tb` is a valid `mach_timebase_info_data_t` output struct.
        let _ = unsafe { mach_timebase_info(&mut tb) };
        let denom = f64::from(tb.denom.max(1));
        let cpu_ticks = info.pti_total_user.saturating_add(info.pti_total_system) as f64;
        let cpu_ns = cpu_ticks * f64::from(tb.numer.max(1)) / denom;
        let cpu_time_ms = (cpu_ns / 1_000_000.0) as f32;
        Ok(PerfMetrics {
            memory_mb: Some(memory_mb),
            cpu_time_ms: Some(cpu_time_ms),
            ..PerfMetrics::default()
        })
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows {
    use super::*;
    use ::windows::Win32::Foundation::{CloseHandle, FILETIME, STILL_ACTIVE};
    use ::windows::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use ::windows::Win32::System::Threading::{
        GetExitCodeProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    fn filetime_to_ms(ft: FILETIME) -> f64 {
        let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
        // FILETIME is in 100-nanosecond intervals.
        ticks as f64 / 10_000.0
    }

    pub fn is_process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        // SAFETY: Opens limited query handle to inspect exit code, then closes it.
        let Ok(handle) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) })
        else {
            return false;
        };
        let mut exit_code: u32 = 0;
        let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) }.is_ok();
        let _ = unsafe { CloseHandle(handle) };
        ok && exit_code == STILL_ACTIVE.0 as u32
    }

    pub fn sample_process_metrics(pid: u32) -> Result<PerfMetrics, GameDiagnostic> {
        // SAFETY: Queries working set size and kernel/user CPU times on `pid`.
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(|e| GameDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("OpenProcess({pid}) failed: {e}"),
                target: None,
            })?;
        let mut mem = PROCESS_MEMORY_COUNTERS::default();
        let mem_ok = unsafe {
            K32GetProcessMemoryInfo(
                handle,
                &mut mem,
                std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32,
            )
        }
        .as_bool();
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let times_ok = unsafe {
            GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
        }
        .is_ok();
        let _ = unsafe { CloseHandle(handle) };

        Ok(PerfMetrics {
            memory_mb: mem_ok.then_some(mem.WorkingSetSize as f32 / (1024.0 * 1024.0)),
            cpu_time_ms: times_ok.then_some((filetime_to_ms(kernel) + filetime_to_ms(user)) as f32),
            ..PerfMetrics::default()
        })
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[allow(unsafe_code)]
mod linux {
    use super::*;

    unsafe extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
        fn sysconf(name: i32) -> isize;
    }

    const SC_CLK_TCK: i32 = 2;

    pub fn is_process_alive(pid: u32) -> bool {
        if pid == 0 {
            return false;
        }
        // SAFETY: `kill(pid, 0)` probes liveness without delivering a signal.
        let rc = unsafe { kill(pid as i32, 0) };
        rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(1)
    }

    pub fn sample_process_metrics(pid: u32) -> Result<PerfMetrics, GameDiagnostic> {
        let status = std::fs::read_to_string(format!("/proc/{pid}/status")).map_err(|e| {
            GameDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("read /proc/{pid}/status: {e}"),
                target: None,
            }
        })?;
        let memory_mb = status.lines().find_map(|line| {
            let rest = line.strip_prefix("VmRSS:")?;
            let kb: f32 = rest.split_whitespace().next()?.parse().ok()?;
            Some(kb / 1024.0)
        });
        let cpu_time_ms = std::fs::read_to_string(format!("/proc/{pid}/stat"))
            .ok()
            .and_then(|raw| {
                let after_comm = raw.rsplit_once(')')?.1;
                let fields: Vec<&str> = after_comm.split_whitespace().collect();
                // utime is field 14 overall (index 11 after ')'), stime is field 15 (index 12)
                let utime: u64 = fields.get(11)?.parse().ok()?;
                let stime: u64 = fields.get(12)?.parse().ok()?;
                // SAFETY: `sysconf(_SC_CLK_TCK)` returns kernel jiffies/sec.
                let hz = unsafe { sysconf(SC_CLK_TCK) }.max(1) as f64;
                Some(((utime + stime) as f64 * 1000.0 / hz) as f32)
            });
        Ok(PerfMetrics {
            memory_mb,
            cpu_time_ms,
            ..PerfMetrics::default()
        })
    }
}
