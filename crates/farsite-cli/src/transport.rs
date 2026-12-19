//! Synchronous local-socket transport for `farsite` CLI with daemon auto-start.

use crate::{CliError, DaemonTransport};
use farsite_proto::{IpcRequest, IpcResponse};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

        let exe = std::env::current_exe()
            .map_err(|e| CliError::Transport(format!("locate current exe: {e}")))?;
        let mut cmd = Command::new(exe);
        cmd.arg("daemon")
            .arg("--socket")
            .arg(&self.socket_path)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(DETACHED_PROCESS | CREATE_NO_WINDOW);
        }
        cmd.spawn()
            .map_err(|e| CliError::Transport(format!("spawn daemon: {e}")))?;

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
    #[cfg(unix)]
    fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
        self.ensure_daemon_running()?;
        let mut stream = std::os::unix::net::UnixStream::connect(&self.socket_path)
            .map_err(|e| CliError::Transport(format!("connect {}: {e}", self.socket_path.display())))?;
        let line = serde_json::to_string(request)
            .map_err(|e| CliError::Transport(format!("serialize request: {e}")))?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| CliError::Transport(format!("write request: {e}")))?;
        stream
            .flush()
            .map_err(|e| CliError::Transport(format!("flush request: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader
            .read_line(&mut resp_line)
            .map_err(|e| CliError::Transport(format!("read response: {e}")))?;
        serde_json::from_str(&resp_line)
            .map_err(|e| CliError::Transport(format!("parse response: {e}")))
    }

    #[cfg(not(unix))]
    fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
        self.ensure_daemon_running()?;
        let raw = std::fs::read_to_string(&self.socket_path)
            .map_err(|e| CliError::Transport(format!("read socket addr: {e}")))?;
        let mut parts = raw.split_whitespace();
        let addr = parts
            .next()
            .ok_or_else(|| CliError::Transport("empty daemon socket endpoint file".into()))?;
        let token = parts.next();
        let mut stream = std::net::TcpStream::connect(addr)
            .map_err(|e| CliError::Transport(format!("connect {addr}: {e}")))?;
        if let Some(tok) = token {
            stream
                .write_all(format!("AUTH {tok}\n").as_bytes())
                .map_err(|e| CliError::Transport(format!("write auth token: {e}")))?;
        }
        let line = serde_json::to_string(request)
            .map_err(|e| CliError::Transport(format!("serialize request: {e}")))?;
        stream
            .write_all(format!("{line}\n").as_bytes())
            .map_err(|e| CliError::Transport(format!("write request: {e}")))?;
        stream
            .flush()
            .map_err(|e| CliError::Transport(format!("flush request: {e}")))?;

        let mut reader = BufReader::new(stream);
        let mut resp_line = String::new();
        reader
            .read_line(&mut resp_line)
            .map_err(|e| CliError::Transport(format!("read response: {e}")))?;
        serde_json::from_str(&resp_line)
            .map_err(|e| CliError::Transport(format!("parse response: {e}")))
    }
}
