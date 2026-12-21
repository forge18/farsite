//! Generic local-socket IPC wire envelope, endpoint connection, and detached daemon spawning.

use serde::{Deserialize, Serialize};
use std::path::Path;
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::time::Duration;

/// Maximum newline-delimited IPC payload size accepted by daemons (16 MiB).
pub const MAX_IPC_LINE_BYTES: usize = 16 * 1024 * 1024;

#[cfg(unix)]
pub type LocalSocketStream = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
pub type LocalSocketStream = std::net::TcpStream;

/// Domain request metadata used to construct a [`WireEnvelope`] with defaults.
pub trait WirePayload {
    fn timeout_ms(&self) -> Option<u64> {
        None
    }
    fn protocol_version() -> u32;
    fn client_version() -> &'static str;
}

/// Generic wire envelope flattening a domain request alongside optional metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireEnvelope<T> {
    #[serde(flatten)]
    pub request: T,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_version: Option<String>,
}

impl<T: WirePayload> From<T> for WireEnvelope<T> {
    fn from(request: T) -> Self {
        let timeout_ms = request.timeout_ms();
        Self {
            request,
            caller_cwd: None,
            timeout_ms,
            protocol_version: Some(T::protocol_version()),
            client_version: Some(T::client_version().to_string()),
        }
    }
}

/// Probe whether a daemon endpoint is currently accepting local connections.
#[cfg(unix)]
pub fn can_connect_endpoint(socket_path: &Path) -> bool {
    std::os::unix::net::UnixStream::connect(socket_path).is_ok()
}

/// Probe whether a daemon endpoint is currently accepting local connections.
#[cfg(not(unix))]
pub fn can_connect_endpoint(socket_path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(socket_path) else {
        return false;
    };
    let Some(addr) = raw.split_whitespace().next() else {
        return false;
    };
    if let Ok(sock_addr) = addr.parse::<std::net::SocketAddr>() {
        std::net::TcpStream::connect_timeout(&sock_addr, Duration::from_millis(150)).is_ok()
    } else {
        std::net::TcpStream::connect(addr).is_ok()
    }
}

/// Open a synchronous local socket stream to a daemon endpoint, sending the Windows auth token
/// when present and configuring `timeout` as the read timeout.
pub fn connect_endpoint_stream(
    socket_path: &Path,
    timeout: Duration,
) -> Result<LocalSocketStream, String> {
    #[cfg(unix)]
    let stream = LocalSocketStream::connect(socket_path)
        .map_err(|e| format!("connect {}: {e}", socket_path.display()))?;
    #[cfg(not(unix))]
    let stream = {
        use std::io::Write as _;
        let raw = std::fs::read_to_string(socket_path)
            .map_err(|e| format!("read socket addr: {e}"))?;
        let mut parts = raw.split_whitespace();
        let addr = parts
            .next()
            .ok_or_else(|| "empty daemon socket endpoint file".to_string())?;
        let token = parts.next();
        let mut stream =
            LocalSocketStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
        if let Some(token) = token {
            stream
                .write_all(format!("AUTH {token}\n").as_bytes())
                .map_err(|e| format!("write auth token: {e}"))?;
        }
        stream
    };
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    Ok(stream)
}

/// Quote an argument according to Windows `CommandLineToArgvW` rules.
pub fn quote_windows_arg(arg: &str) -> String {
    if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
        return arg.to_string();
    }
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => backslashes += 1,
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                backslashes = 0;
                out.push(other);
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Spawn `<exe> daemon --socket <socket_path>` detached from caller stdio pipes.
#[cfg(not(windows))]
pub fn spawn_detached_daemon(exe: &Path, socket_path: &Path) -> Result<(), String> {
    Command::new(exe)
        .arg("daemon")
        .arg("--socket")
        .arg(socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("spawn daemon: {e}"))
}

/// Spawn `<exe> daemon --socket <socket_path>` on Windows with `bInheritHandles = FALSE` and
/// `CREATE_NO_WINDOW` so the background daemon never inherits the CLI caller's stdout/stderr pipes.
#[cfg(windows)]
#[allow(unsafe_code)]
pub fn spawn_detached_daemon(exe: &Path, socket_path: &Path) -> Result<(), String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    #[repr(C)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: *mut c_void,
        h_std_output: *mut c_void,
        h_std_error: *mut c_void,
    }

    #[repr(C)]
    struct ProcessInformation {
        h_process: *mut c_void,
        h_thread: *mut c_void,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const c_void,
            lp_thread_attributes: *const c_void,
            b_inherit_handles: i32,
            dw_creation_flags: u32,
            lp_environment: *const c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
    }

    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let app_wide: Vec<u16> = exe.as_os_str().encode_wide().chain(Some(0)).collect();
    let cmd_str = format!(
        "{} daemon --socket {}",
        quote_windows_arg(&exe.to_string_lossy()),
        quote_windows_arg(&socket_path.to_string_lossy()),
    );
    let mut cmd_wide: Vec<u16> = cmd_str.encode_utf16().chain(Some(0)).collect();

    let si = StartupInfoW {
        cb: std::mem::size_of::<StartupInfoW>() as u32,
        lp_reserved: std::ptr::null_mut(),
        lp_desktop: std::ptr::null_mut(),
        lp_title: std::ptr::null_mut(),
        dw_x: 0,
        dw_y: 0,
        dw_x_size: 0,
        dw_y_size: 0,
        dw_x_count_chars: 0,
        dw_y_count_chars: 0,
        dw_fill_attribute: 0,
        dw_flags: 0,
        w_show_window: 0,
        cb_reserved2: 0,
        lp_reserved2: std::ptr::null_mut(),
        h_std_input: std::ptr::null_mut(),
        h_std_output: std::ptr::null_mut(),
        h_std_error: std::ptr::null_mut(),
    };
    let mut pi = ProcessInformation {
        h_process: std::ptr::null_mut(),
        h_thread: std::ptr::null_mut(),
        dw_process_id: 0,
        dw_thread_id: 0,
    };

    // SAFETY: `app_wide` and `cmd_wide` are NUL-terminated UTF-16 buffers valid for the call,
    // `si.cb` matches `STARTUPINFOW`, and `b_inherit_handles = 0` prevents inheriting caller pipes.
    let ok = unsafe {
        CreateProcessW(
            app_wide.as_ptr(),
            cmd_wide.as_mut_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            0,
            CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW,
            std::ptr::null(),
            std::ptr::null(),
            &si,
            &mut pi,
        )
    };
    if ok == 0 {
        return Err(format!("spawn daemon: {}", std::io::Error::last_os_error()));
    }
    unsafe {
        if !pi.h_thread.is_null() {
            CloseHandle(pi.h_thread);
        }
        if !pi.h_process.is_null() {
            CloseHandle(pi.h_process);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_windows_arg_handles_spaces_quotes_and_trailing_backslashes() {
        assert_eq!(quote_windows_arg("daemon"), "daemon");
        assert_eq!(
            quote_windows_arg(r"C:\Users\me\farsite test dir\farsite.sock"),
            r#""C:\Users\me\farsite test dir\farsite.sock""#
        );
        assert_eq!(
            quote_windows_arg(r"C:\dir with space\"),
            r#""C:\dir with space\\""#
        );
        assert_eq!(quote_windows_arg(r#"a "b" c"#), r#""a \"b\" c""#);
    }

    #[cfg(not(unix))]
    #[test]
    fn stale_loopback_endpoint_probe_returns_false() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/tmp-ipc-stale");
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join(format!("stale-{}.sock", std::process::id()));
        std::fs::write(&sock, format!("{addr} deadbeef\n")).unwrap();
        assert!(!can_connect_endpoint(&sock));
        let _ = std::fs::remove_file(&sock);
    }
}
