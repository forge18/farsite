//! Synchronous local-socket transport for `farsite` CLI with daemon auto-start.

use crate::{CliError, DaemonTransport};
use farsite_core::{
    LocalSocketStream, MAX_IPC_LINE_BYTES, can_connect_endpoint, connect_endpoint_stream,
    open_socket_lock, spawn_detached_daemon,
};
use farsite_daemon::ipc::WireRequest;
use farsite_proto::{IpcCommand, IpcRequest, IpcResponse, RequestOptions};
use std::cell::RefCell;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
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

    pub fn persistent(self) -> PersistentSocketTransport {
        PersistentSocketTransport {
            inner: self,
            stream: RefCell::new(None),
        }
    }

    fn ensure_daemon_running(&self) -> Result<(), CliError> {
        if can_connect_endpoint(&self.socket_path) {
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
        if can_connect_endpoint(&self.socket_path) {
            return Ok(());
        }

        let exe = std::env::current_exe()
            .map_err(|e| CliError::Transport(format!("locate current exe: {e}")))?;
        spawn_detached_daemon(&exe, &self.socket_path).map_err(CliError::Transport)?;

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if can_connect_endpoint(&self.socket_path) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(3));
        }

        Err(CliError::Transport(format!(
            "timed out waiting for daemon at {}",
            self.socket_path.display()
        )))
    }

    fn connect_stream(&self, request: &IpcRequest) -> Result<LocalSocketStream, CliError> {
        let timeout = Duration::from_millis(
            request
                .options
                .timeout_ms
                .unwrap_or(300_000)
                .saturating_add(5_000),
        );
        connect_endpoint_stream(&self.socket_path, timeout).map_err(CliError::Transport)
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
        while can_connect_endpoint(&self.socket_path) {
            if Instant::now() >= deadline {
                return Err(CliError::Transport(
                    "timed out stopping incompatible daemon".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        self.ensure_daemon_running()?;
        let mut stream = self.connect_stream(request)?;
        exchange(&mut stream, request)
    }
}

impl DaemonTransport for SocketTransport {
    fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
        self.send_with_recovery(request)
    }
}

/// Persistent single-connection daemon transport for `farsite stdio` (zero reconnect or spawn per call).
pub struct PersistentSocketTransport {
    inner: SocketTransport,
    stream: RefCell<Option<LocalSocketStream>>,
}

impl PersistentSocketTransport {
    fn send_on_cached(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
        let mut slot = self.stream.borrow_mut();
        if slot.is_none() {
            self.inner.ensure_daemon_running()?;
            *slot = Some(self.inner.connect_stream(request)?);
        }
        let stream = slot.as_mut().expect("stream connected");
        let line = encode_request(request)?;
        // Only retry automatically if the write itself failed on a stale socket;
        // never re-send a request after bytes were delivered to the daemon.
        if stream
            .write_all(format!("{line}\n").as_bytes())
            .and_then(|()| stream.flush())
            .is_err()
        {
            *slot = None;
            drop(slot);
            let resp = self.inner.send_with_recovery(request)?;
            if !is_protocol_mismatch(&resp)
                && let Ok(fresh) = self.inner.connect_stream(request)
            {
                *self.stream.borrow_mut() = Some(fresh);
            }
            return Ok(resp);
        }
        match read_response(stream) {
            Ok(resp) if !is_protocol_mismatch(&resp) => Ok(resp),
            Ok(_) => {
                *slot = None;
                drop(slot);
                let resp = self.inner.send_with_recovery(request)?;
                if !is_protocol_mismatch(&resp)
                    && let Ok(fresh) = self.inner.connect_stream(request)
                {
                    *self.stream.borrow_mut() = Some(fresh);
                }
                Ok(resp)
            }
            Err(err) => {
                *slot = None;
                Err(err)
            }
        }
    }
}

impl DaemonTransport for PersistentSocketTransport {
    fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
        self.send_on_cached(request)
    }
}

fn exchange(stream: &mut LocalSocketStream, request: &IpcRequest) -> Result<IpcResponse, CliError> {
    let line = encode_request(request)?;
    stream
        .write_all(format!("{line}\n").as_bytes())
        .map_err(|e| CliError::Transport(format!("write request: {e}")))?;
    stream
        .flush()
        .map_err(|e| CliError::Transport(format!("flush request: {e}")))?;
    read_response(stream)
}

fn read_response(stream: &mut LocalSocketStream) -> Result<IpcResponse, CliError> {
    let limit = MAX_IPC_LINE_BYTES as u64 + 1;
    let mut reader = BufReader::new(stream.take(limit));
    let mut response = String::new();
    let n = reader
        .read_line(&mut response)
        .map_err(|e| CliError::Transport(format!("read response: {e}")))?;
    if n == 0 {
        return Err(CliError::Transport("daemon closed IPC stream before responding".into()));
    }
    if response.len() > MAX_IPC_LINE_BYTES {
        return Err(CliError::Transport(format!(
            "daemon response exceeded {MAX_IPC_LINE_BYTES} byte IPC limit"
        )));
    }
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

#[cfg(test)]
mod tests {
    use super::encode_request;
    use farsite_core::quote_windows_arg;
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
            options: RequestOptions {
                timeout_ms: Some(1200),
                ..Default::default()
            },
        };
        let encoded: serde_json::Value =
            serde_json::from_str(&encode_request(&request).unwrap()).unwrap();
        assert_eq!(encoded["timeout_ms"], 1200);
        assert_eq!(encoded["options"]["timeout_ms"], 1200);
        assert_eq!(
            encoded["protocol_version"],
            farsite_proto::IPC_PROTOCOL_VERSION
        );
        assert_eq!(encoded["client_version"], env!("CARGO_PKG_VERSION"));
    }
}
