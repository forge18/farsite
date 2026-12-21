//! Local-socket transport for `farsite-game` CLI reusing `farsite-core` IPC primitives.

use crate::CliError;
use farsite_core::{
    LocalSocketStream, can_connect_endpoint, connect_endpoint_stream, format_display_path,
    open_socket_lock, spawn_detached_daemon,
};
use farsite_game_daemon::GameWireRequest;
use farsite_game_proto::{
    GAME_IPC_PROTOCOL_VERSION, GameIpcCommand, GameIpcRequest, GameIpcResponse, GameRequestOptions,
};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub trait GameDaemonTransport {
    fn send(&self, request: &GameIpcRequest) -> Result<GameIpcResponse, CliError>;
}

pub struct GameSocketTransport {
    socket_path: PathBuf,
    auto_start: bool,
}

impl GameSocketTransport {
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
        if can_connect_endpoint(&self.socket_path) {
            return Ok(());
        }
        if !self.auto_start {
            return Err(CliError::Transport(format!(
                "farsite-game daemon not listening at {}",
                self.socket_path.display()
            )));
        }
        let lock = open_socket_lock(&self.socket_path, ".lock")
            .map_err(|e| CliError::Transport(format!("open startup lock: {e}")))?;
        lock.lock()
            .map_err(|e| CliError::Transport(format!("lock startup: {e}")))?;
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
            std::thread::sleep(Duration::from_millis(25));
        }
        Err(CliError::Transport(format!(
            "timed out waiting for daemon at {}",
            self.socket_path.display()
        )))
    }

    fn exchange(
        &self,
        stream: &mut LocalSocketStream,
        request: &GameIpcRequest,
    ) -> Result<GameIpcResponse, CliError> {
        let cwd = std::env::current_dir()
            .map_err(|e| CliError::Transport(format!("resolve cwd: {e}")))?;
        let wire = GameWireRequest {
            request: request.clone(),
            caller_cwd: Some(format_display_path(&cwd)),
            timeout_ms: request.options.timeout_ms,
            protocol_version: Some(GAME_IPC_PROTOCOL_VERSION),
            client_version: Some(env!("CARGO_PKG_VERSION").to_string()),
        };
        let encoded = serde_json::to_string(&wire)
            .map_err(|e| CliError::Transport(format!("serialize request: {e}")))?;
        stream
            .write_all(format!("{encoded}\n").as_bytes())
            .map_err(|e| CliError::Transport(format!("write request: {e}")))?;
        stream
            .flush()
            .map_err(|e| CliError::Transport(format!("flush request: {e}")))?;
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let n = reader
            .read_line(&mut line)
            .map_err(|e| CliError::Transport(format!("read response: {e}")))?;
        if n == 0 {
            return Err(CliError::Transport(
                "daemon closed connection before sending a response".into(),
            ));
        }
        serde_json::from_str(&line)
            .map_err(|e| CliError::Transport(format!("parse response: {e}")))
    }
}

impl GameDaemonTransport for GameSocketTransport {
    fn send(&self, request: &GameIpcRequest) -> Result<GameIpcResponse, CliError> {
        self.ensure_daemon_running()?;
        let timeout = Duration::from_millis(
            request
                .options
                .timeout_ms
                .unwrap_or(60_000)
                .saturating_add(5_000),
        );
        let mut stream =
            connect_endpoint_stream(&self.socket_path, timeout).map_err(CliError::Transport)?;
        let resp = self.exchange(&mut stream, request)?;

        // Auto-restart a stale CLI-owned daemon when protocol versions diverge.
        if self.auto_start
            && !matches!(
                request.command,
                GameIpcCommand::DaemonStop | GameIpcCommand::DaemonStatus
            )
            && matches!(
                &resp,
                GameIpcResponse::Error { diagnostic }
                    if diagnostic.message.contains("IPC protocol version mismatch")
            )
        {
            if let Ok(mut stop_stream) =
                connect_endpoint_stream(&self.socket_path, Duration::from_secs(2))
            {
                let stop_req = GameIpcRequest {
                    options: GameRequestOptions::default(),
                    command: GameIpcCommand::DaemonStop,
                };
                let _ = self.exchange(&mut stop_stream, &stop_req);
            }
            let deadline = Instant::now() + Duration::from_millis(1500);
            while Instant::now() < deadline && can_connect_endpoint(&self.socket_path) {
                std::thread::sleep(Duration::from_millis(25));
            }
            self.ensure_daemon_running()?;
            let mut retry_stream =
                connect_endpoint_stream(&self.socket_path, timeout).map_err(CliError::Transport)?;
            return self.exchange(&mut retry_stream, request);
        }

        Ok(resp)
    }
}
