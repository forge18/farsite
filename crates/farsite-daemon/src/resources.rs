//! Daemon resource hygiene: per-socket PID tracking, orphan browser process cleanup
//! after hard crashes (`SIGKILL`), and live RSS reporting.

use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RuntimePidRecord {
    pub daemon_pid: u32,
    pub socket_path: String,
    pub child_pids: Vec<u32>,
    pub temp_dirs: Vec<String>,
}

fn record_path_for_socket(socket_path: &Path, runtime_dir: Option<&Path>) -> PathBuf {
    let mut hasher = DefaultHasher::new();
    socket_path.to_string_lossy().hash(&mut hasher);
    let hash = hasher.finish();
    let base = runtime_dir
        .map(PathBuf::from)
        .unwrap_or_else(|| farsite_proto::farsite_cache_dir().join("runtime"));
    base.join(format!("daemon-{hash:016x}.json"))
}

/// Sweep any orphaned browser child processes and temp profile directories left behind
/// if a previous daemon on `socket_path` died unexpectedly (e.g. `SIGKILL`).
pub fn sweep_orphans_for_socket(socket_path: &Path) -> usize {
    sweep_orphans_for_socket_in(socket_path, None)
}

pub fn sweep_orphans_for_socket_in(socket_path: &Path, runtime_dir: Option<&Path>) -> usize {
    let path = record_path_for_socket(socket_path, runtime_dir);
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return 0;
    };
    let Ok(rec) = serde_json::from_str::<RuntimePidRecord>(&raw) else {
        let _ = std::fs::remove_file(&path);
        return 0;
    };
    if rec.daemon_pid != std::process::id() && is_pid_alive(rec.daemon_pid) {
        return 0;
    }

    let mut cleaned = 0;
    for pid in rec.child_pids {
        if is_pid_alive(pid) {
            terminate_pid_group(pid);
            cleaned += 1;
        }
    }
    for dir in rec.temp_dirs {
        let p = PathBuf::from(&dir);
        if p.exists() && std::fs::remove_dir_all(&p).is_ok() {
            cleaned += 1;
        }
    }
    let _ = std::fs::remove_file(&path);
    cleaned
}

pub fn write_pid_record(socket_path: &Path, child_pids: Vec<u32>, temp_dirs: Vec<String>) {
    write_pid_record_in(socket_path, None, child_pids, temp_dirs);
}

pub fn write_pid_record_in(
    socket_path: &Path,
    runtime_dir: Option<&Path>,
    child_pids: Vec<u32>,
    temp_dirs: Vec<String>,
) {
    let path = record_path_for_socket(socket_path, runtime_dir);
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let rec = RuntimePidRecord {
        daemon_pid: std::process::id(),
        socket_path: socket_path.display().to_string(),
        child_pids,
        temp_dirs,
    };
    if let Ok(json) = serde_json::to_string_pretty(&rec) {
        let _ = std::fs::write(&path, json);
    }
}

pub fn remove_pid_record(socket_path: &Path) {
    remove_pid_record_in(socket_path, None);
}

pub fn remove_pid_record_in(socket_path: &Path, runtime_dir: Option<&Path>) {
    let _ = std::fs::remove_file(record_path_for_socket(socket_path, runtime_dir));
}

pub fn is_pid_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let text = String::from_utf8_lossy(&o.stdout);
                parse_windows_tasklist_csv(&text, pid).is_some()
            }
            _ => false,
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = pid;
        false
    }
}

pub fn terminate_pid_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

/// Parse Windows `tasklist /FI "PID eq <pid>" /FO CSV /NH` output and return working-set bytes.
pub fn parse_windows_tasklist_csv(output: &str, expected_pid: u32) -> Option<u64> {
    let expected = expected_pid.to_string();
    for line in output.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with('"') {
            continue;
        }
        let cols: Vec<&str> = trimmed
            .trim_matches('"')
            .split("\",\"")
            .collect();
        if cols.len() >= 5 && cols[1].trim() == expected {
            let digits: String = cols[4].chars().filter(|c| c.is_ascii_digit()).collect();
            let kb = digits.parse::<u64>().ok()?;
            return Some(kb.saturating_mul(1024));
        }
    }
    None
}

/// Read the current daemon process RSS in bytes.
/// Uses `/proc/self/statm` directly on Linux (zero subprocess) and caches the subprocess fallback
/// for 250 ms on macOS/Windows so rapid `perf` / `status` calls avoid repeated process forks.
pub fn current_process_rss_bytes() -> Option<u64> {
    #[cfg(target_os = "linux")]
    {
        if let Ok(statm) = std::fs::read_to_string("/proc/self/statm")
            && let Some(pages) = statm
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u64>().ok())
        {
            return Some(pages.saturating_mul(4096));
        }
    }
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};
    static RSS_CACHE: OnceLock<Mutex<Option<(Instant, u64)>>> = OnceLock::new();
    let cache = RSS_CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((ts, bytes)) = *guard
        && ts.elapsed() < Duration::from_millis(250)
    {
        return Some(bytes);
    }
    let measured = sample_process_rss_bytes_uncached();
    if let (Some(bytes), Ok(mut guard)) = (measured, cache.lock()) {
        *guard = Some((Instant::now(), bytes));
    }
    measured
}

fn sample_process_rss_bytes_uncached() -> Option<u64> {
    #[cfg(unix)]
    {
        let out = std::process::Command::new("ps")
            .args(["-o", "rss=", "-p", &std::process::id().to_string()])
            .output()
            .ok()?;
        let kb = String::from_utf8_lossy(&out.stdout)
            .trim()
            .parse::<u64>()
            .ok()?;
        Some(kb.saturating_mul(1024))
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let pid = std::process::id();
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        parse_windows_tasklist_csv(&text, pid)
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_tasklist_csv_pid_and_rss() {
        let csv = "\"farsite.exe\",\"4242\",\"Console\",\"1\",\"18,432 K\"\r\n";
        assert_eq!(parse_windows_tasklist_csv(csv, 4242), Some(18_432 * 1024));
        assert_eq!(parse_windows_tasklist_csv(csv, 9999), None);
        assert_eq!(
            parse_windows_tasklist_csv("INFO: No tasks are running which match the specified criteria.\r\n", 4242),
            None
        );
    }
}
