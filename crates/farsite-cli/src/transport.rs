//! Synchronous local-socket transport for `farsite` CLI with daemon auto-start.

use crate::{CliError, DaemonTransport};
use farsite_daemon::ipc::{WireRequest, open_socket_lock};
use farsite_proto::{IpcCommand, IpcRequest, IpcResponse, RequestOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
#[cfg(not(windows))]
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(unix)]
type SocketStream = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
type SocketStream = std::net::TcpStream;

pub struct SocketTransport {
    socket_path: PathBuf,
    auto_start: bool,
}

impl SocketTransport {
    pub fn new(socket_path: impl Into<PathBuf>, auto_start: bool) -> Self {
        Self {
            socket_path: socket_path.into(),
            auto_start,
        }
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    fn ensure_daemon_running(&self) -> Result<(), CliError> {
        if self.can_connect() {
            return Ok(());
        }
        if !self.auto_start {
            return Err(CliError::Transport(format!(
                "daemon not listening at {}",
                self.socket_path.display()
            )));
        }

        let lock = open_socket_lock(&self.socket_path, ".lock")
            .map_err(|e| CliError::Transport(format!("open daemon startup lock: {e}")))?;
        lock.lock()
            .map_err(|e| CliError::Transport(format!("lock daemon startup: {e}")))?;
        if self.can_connect() {
            return Ok(());
        }

        let exe = std::env::current_exe()
            .map_err(|e| CliError::Transport(format!("locate current exe: {e}")))?;
        spawn_detached_daemon(&exe, &self.socket_path)?;

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if self.can_connect() {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(25));
        }

        Err(CliError::Transport(format!(
            "timed out waiting for daemon at {}",
            self.socket_path.display()
        )))
    }

    fn connect_stream(&self, request: &IpcRequest) -> Result<SocketStream, CliError> {
        let timeout = Duration::from_millis(
            request
                .options
                .timeout_ms
                .unwrap_or(300_000)
                .saturating_add(5_000),
        );
        #[cfg(unix)]
        let stream = SocketStream::connect(&self.socket_path).map_err(|e| {
            CliError::Transport(format!("connect {}: {e}", self.socket_path.display()))
        })?;
        #[cfg(not(unix))]
        let mut stream = {
            let raw = std::fs::read_to_string(&self.socket_path)
                .map_err(|e| CliError::Transport(format!("read socket addr: {e}")))?;
            let mut parts = raw.split_whitespace();
            let addr = parts
                .next()
                .ok_or_else(|| CliError::Transport("empty daemon socket endpoint file".into()))?;
            let token = parts.next();
            let mut stream = SocketStream::connect(addr)
                .map_err(|e| CliError::Transport(format!("connect {addr}: {e}")))?;
            if let Some(token) = token {
                stream
                    .write_all(format!("AUTH {token}\n").as_bytes())
                    .map_err(|e| CliError::Transport(format!("write auth token: {e}")))?;
            }
            stream
        };
        stream
            .set_read_timeout(Some(timeout))
            .map_err(|e| CliError::Transport(format!("set read timeout: {e}")))?;
        Ok(stream)
    }

    fn send_with_recovery(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
        self.ensure_daemon_running()?;
        let mut stream = self.connect_stream(request)?;
        let response = exchange(&mut stream, request)?;
        if !is_protocol_mismatch(&response) {
            return Ok(response);
        }
        let status = exchange(&mut stream, &daemon_command(IpcCommand::DaemonStatus))?;
        let active_sessions = match status {
            IpcResponse::Json { value } => value["active_sessions"].as_u64(),
            _ => None,
        };
        if active_sessions != Some(0) || !self.auto_start {
            return Ok(response);
        }
        let _ = exchange(&mut stream, &daemon_command(IpcCommand::DaemonStop))?;
        drop(stream);
        let deadline = Instant::now() + Duration::from_secs(3);
        while self.can_connect() {
            if Instant::now() >= deadline {
                return Err(CliError::Transport(
                    "timed out stopping incompatible daemon".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        self.ensure_daemon_running()?;
        let mut stream = self.connect_stream(request)?;
        exchange(&mut stream, request)
    }

    #[cfg(unix)]
    fn can_connect(&self) -> bool {
        std::os::unix::net::UnixStream::connect(&self.socket_path).is_ok()
    }

    #[cfg(not(unix))]
    fn can_connect(&self) -> bool {
        let Ok(raw) = std::fs::read_to_string(&self.socket_path) else {
            return false;
        };
        let Some(addr) = raw.split_whitespace().next() else {
            return false;
        };
        std::net::TcpStream::connect(addr).is_ok()
    }
}

impl DaemonTransport for SocketTransport {
    fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
        self.send_with_recovery(request)
    }
}

fn exchange(stream: &mut SocketStream, request: &IpcRequest) -> Result<IpcResponse, CliError> {
    let line = encode_request(request)?;
    stream
        .write_all(format!("{line}\n").as_bytes())
        .map_err(|e| CliError::Transport(format!("write request: {e}")))?;
    stream
        .flush()
        .map_err(|e| CliError::Transport(format!("flush request: {e}")))?;
    let mut reader = BufReader::new(stream);
    let mut response = String::new();
    reader
        .read_line(&mut response)
        .map_err(|e| CliError::Transport(format!("read response: {e}")))?;
    serde_json::from_str(&response).map_err(|e| CliError::Transport(format!("parse response: {e}")))
}

fn daemon_command(command: IpcCommand) -> IpcRequest {
    IpcRequest {
        command,
        options: RequestOptions::default(),
    }
}

fn is_protocol_mismatch(response: &IpcResponse) -> bool {
    matches!(response, IpcResponse::Error { diagnostic } if diagnostic.message.starts_with("IPC protocol version mismatch:"))
}

fn encode_request(request: &IpcRequest) -> Result<String, CliError> {
    let cwd = std::env::current_dir()
        .map_err(|e| CliError::Transport(format!("resolve caller working directory: {e}")))?;
    let wire = WireRequest {
        request: request.clone(),
        caller_cwd: Some(farsite_proto::format_display_path(&cwd)),
        timeout_ms: request.options.timeout_ms,
        protocol_version: Some(farsite_proto::IPC_PROTOCOL_VERSION),
        client_version: Some(env!("CARGO_PKG_VERSION").to_string()),
    };
    serde_json::to_string(&wire).map_err(|e| CliError::Transport(format!("serialize request: {e}")))
}

/// Quote an argument according to Windows `CommandLineToArgvW` rules.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn quote_windows_arg(arg: &str) -> String {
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

#[cfg(not(windows))]
fn spawn_detached_daemon(exe: &Path, socket_path: &Path) -> Result<(), CliError> {
    Command::new(exe)
        .arg("daemon")
        .arg("--socket")
        .arg(socket_path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| CliError::Transport(format!("spawn daemon: {e}")))
}

/// Spawn `farsite daemon` on Windows with `bInheritHandles = FALSE` and `CREATE_NO_WINDOW`
/// so the background daemon never inherits the CLI caller's stdout/stderr pipes (which would
/// otherwise block `subprocess.run(..., capture_output=True)` until daemon idle shutdown).
#[cfg(windows)]
#[allow(unsafe_code)]
fn spawn_detached_daemon(exe: &Path, socket_path: &Path) -> Result<(), CliError> {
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
        return Err(CliError::Transport(format!(
            "spawn daemon: {}",
            std::io::Error::last_os_error()
        )));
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
    use super::{encode_request, quote_windows_arg};
    use farsite_proto::{IpcCommand, IpcRequest, RequestOptions};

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
    #[test]
    fn wire_request_preserves_explicit_timeout() {
        let request = IpcRequest {
            command: IpcCommand::Map,
            options: RequestOptions { timeout_ms: Some(1200), ..Default::default() },
        };
        let encoded: serde_json::Value = serde_json::from_str(&encode_request(&request).unwrap()).unwrap();
        assert_eq!(encoded["timeout_ms"], 1200);
        assert_eq!(encoded["options"]["timeout_ms"], 1200);
        assert_eq!(encoded["protocol_version"], farsite_proto::IPC_PROTOCOL_VERSION);
        assert_eq!(encoded["client_version"], env!("CARGO_PKG_VERSION"));
    }
}
