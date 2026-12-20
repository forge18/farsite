//! Rotating daemon + browser stderr log file and tail reader.

use serde_json::{Value, json};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_LOG_BYTES: u64 = 2 * 1024 * 1024;
const MAX_BACKUPS: usize = 2;

static LOG_LOCK: OnceLock<Mutex<()>> = OnceLock::new();

fn log_lock() -> MutexGuard<'static, ()> {
    LOG_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn log_path() -> PathBuf {
    std::env::var("FARSITE_DAEMON_LOG")
        .ok()
        .filter(|path| !path.trim().is_empty())
        .map(|path| farsite_proto::normalize_os_path(&path))
        .unwrap_or_else(|| {
            farsite_core::app_cache_dir("farsite")
                .join("logs")
                .join("daemon.log")
        })
}

/// Append a timestamped, single-line entry. Logging failures never affect daemon work.
pub fn log_event(level: &str, message: &str) {
    log_event_at(&log_path(), level, message);
}

fn log_event_at(path: &Path, level: &str, message: &str) {
    let _guard = log_lock();
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    if farsite_core::fs_private::create_owner_only_dir(parent).is_err() {
        return;
    }
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let message = message.replace(['\r', '\n'], " ");
    let mut entry = format!("{millis} {level} {message}\n");
    if entry.len() as u64 > MAX_LOG_BYTES {
        let mut end = MAX_LOG_BYTES as usize - 1;
        while !entry.is_char_boundary(end) {
            end -= 1;
        }
        entry.truncate(end);
        entry.push('\n');
    }
    if fs::metadata(path).is_ok_and(|metadata| metadata.len() + entry.len() as u64 > MAX_LOG_BYTES)
        && rotate(path).is_err()
    {
        let _ = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(path);
    }
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    if let Ok(mut file) = options.open(path) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        }
        let _ = file.write_all(entry.as_bytes());
    }
}

fn rotate(path: &Path) -> std::io::Result<()> {
    let oldest = rotated_path(path, MAX_BACKUPS);
    match fs::remove_file(oldest) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for index in (1..MAX_BACKUPS).rev() {
        let source = rotated_path(path, index);
        if source.exists() {
            fs::rename(source, rotated_path(path, index + 1))?;
        }
    }
    if path.exists() {
        fs::rename(path, rotated_path(path, 1))?;
    }
    Ok(())
}

fn rotated_path(path: &Path, index: usize) -> PathBuf {
    path.with_file_name(format!(
        "{}.{}",
        path.file_name().unwrap_or_default().to_string_lossy(),
        index
    ))
}

/// Return the newest requested log entries as JSON.
pub fn tail_logs_json(lines: usize) -> Value {
    tail_logs_json_at(&log_path(), lines)
}

fn tail_logs_json_at(path: &Path, lines: usize) -> Value {
    let _guard = log_lock();
    let mut entries = Vec::new();
    for file in (1..=MAX_BACKUPS)
        .rev()
        .map(|index| rotated_path(path, index))
        .chain(std::iter::once(path.to_owned()))
    {
        if let Ok(bytes) = fs::read(file) {
            entries.extend(
                String::from_utf8_lossy(&bytes)
                    .lines()
                    .map(ToOwned::to_owned),
            );
        }
    }
    let truncated = entries.len() > lines;
    let start = entries.len().saturating_sub(lines);
    let entries = entries.split_off(start);
    json!({
        "path": farsite_proto::format_display_path(path),
        "count": entries.len(),
        "lines": entries,
        "truncated": truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_testkit::TestSandbox;

    #[test]
    fn log_rotation_keeps_two_backups_and_tail_returns_newest_lines() {
        let sandbox = TestSandbox::new("daemon-log");
        let path = sandbox.path().join("logs").join("daemon.log");
        for marker in ["one", "two", "three"] {
            log_event_at(
                &path,
                "INFO",
                &format!("{marker} {}", "x".repeat(1_500_000)),
            );
        }
        let tail = tail_logs_json_at(&path, 1);
        assert_eq!(tail["count"], 1);
        assert!(tail["lines"][0].as_str().unwrap().contains("three"));
        assert_eq!(tail["truncated"], true);
        assert!(rotated_path(&path, 1).exists() && rotated_path(&path, 2).exists());
        assert!(
            [path.clone(), rotated_path(&path, 1), rotated_path(&path, 2)]
                .iter()
                .all(|file| fs::metadata(file).unwrap().len() <= MAX_LOG_BYTES)
        );
    }
}
