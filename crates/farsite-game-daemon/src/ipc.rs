//! Local IPC server for `farsite-game-daemon` over UDS (macOS/Linux) or TCP loopback (Windows),
//! reusing `farsite-core` framing, locks, and owner-only files.

use crate::dispatch::GameDaemonState;
use farsite_core::ipc_async::{WireLine, endpoint_is_live, read_wire_line};
use farsite_core::{MAX_IPC_LINE_BYTES, WireEnvelope, open_socket_lock};
use farsite_game_proto::{
    DiagnosticCode, GAME_IPC_PROTOCOL_VERSION, GameDiagnostic, GameIpcCommand, GameIpcRequest,
    GameIpcResponse,
};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::watch;
use tokio::task::JoinHandle;

pub type GameWireRequest = WireEnvelope<GameIpcRequest>;

pub struct GameDaemonServer {
    pub socket_path: PathBuf,
    state: Arc<GameDaemonState>,
    ipc_handle: JoinHandle<()>,
    reaper_handle: JoinHandle<()>,
    shutdown_rx: watch::Receiver<bool>,
    _socket_owner: File,
}

impl GameDaemonServer {
    pub async fn start(
        socket_path: impl Into<PathBuf>,
        state: Arc<GameDaemonState>,
    ) -> std::io::Result<Self> {
        let socket_path = socket_path.into();
        let socket_owner = open_socket_lock(&socket_path, ".owner.lock")?;
        socket_owner.try_lock().map_err(std::io::Error::from)?;
        if endpoint_is_live(&socket_path).await {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "farsite-game daemon already listening",
            ));
        }
        if socket_path.exists() {
            std::fs::remove_file(&socket_path)?;
        }
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let ipc_handle = spawn_listener(&socket_path, Arc::clone(&state), shutdown_tx.clone()).await?;
        let idle_secs: u64 = std::env::var("FARSITE_GAME_SESSION_IDLE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(1800);
        let reaper_handle = spawn_session_reaper(
            Arc::clone(&state),
            shutdown_rx.clone(),
            std::time::Duration::from_secs(idle_secs.max(5)),
        );
        Ok(Self {
            socket_path,
            state,
            ipc_handle,
            reaper_handle,
            shutdown_rx,
            _socket_owner: socket_owner,
        })
    }

    pub async fn wait_shutdown(&self) {
        let mut rx = self.shutdown_rx.clone();
        let _ = rx.wait_for(|&done| done).await;
    }

    /// Gracefully detach all active sessions before process exit.
    pub async fn shutdown(&self) {
        self.state.detach_all_sessions().await;
    }
}

impl Drop for GameDaemonServer {
    fn drop(&mut self) {
        self.ipc_handle.abort();
        self.reaper_handle.abort();
        let _ = std::fs::remove_file(&self.socket_path);
    }
}

fn spawn_session_reaper(
    state: Arc<GameDaemonState>,
    mut stop_rx: watch::Receiver<bool>,
    idle_timeout: std::time::Duration,
) -> JoinHandle<()> {
    let sweep_interval = (idle_timeout / 6).clamp(
        std::time::Duration::from_secs(2),
        std::time::Duration::from_secs(30),
    );
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(sweep_interval);
        ticker.tick().await;
        loop {
            let should_reap = tokio::select! {
                _ = stop_rx.wait_for(|&d| d) => false,
                _ = ticker.tick() => true,
            };
            if !should_reap {
                break;
            }
            let _ = state.reap_stale_sessions(idle_timeout).await;
        }
    })
}

#[cfg(unix)]
async fn spawn_listener(
    socket_path: &Path,
    state: Arc<GameDaemonState>,
    shutdown_tx: watch::Sender<bool>,
) -> std::io::Result<JoinHandle<()>> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let listener = tokio::net::UnixListener::bind(socket_path)?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    let expected_uid = std::fs::metadata(socket_path)?.uid();
    Ok(tokio::spawn(async move {
        let mut stop_rx = shutdown_tx.subscribe();
        loop {
            tokio::select! {
                _ = stop_rx.wait_for(|&d| d) => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let Ok(cred) = stream.peer_cred() else { continue };
                    if cred.uid() != expected_uid { continue; }
                    let state = Arc::clone(&state);
                    let tx = shutdown_tx.clone();
                    tokio::spawn(async move {
                        let (reader, writer) = stream.into_split();
                        serve_connection(reader, writer, state, tx, None).await;
                    });
                }
            }
        }
    }))
}

#[cfg(not(unix))]
async fn spawn_listener(
    socket_path: &Path,
    state: Arc<GameDaemonState>,
    shutdown_tx: watch::Sender<bool>,
) -> std::io::Result<JoinHandle<()>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let token_bytes = farsite_core::random_bytes::<32>().map_err(std::io::Error::other)?;
    let auth_token = Arc::new(farsite_core::hex_encode(&token_bytes));
    farsite_core::write_owner_only_file(
        socket_path,
        format!("{addr} {auth_token}").as_bytes(),
        false,
    )?;
    Ok(tokio::spawn(async move {
        let mut stop_rx = shutdown_tx.subscribe();
        loop {
            tokio::select! {
                _ = stop_rx.wait_for(|&d| d) => break,
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else { break };
                    let state = Arc::clone(&state);
                    let tx = shutdown_tx.clone();
                    let required = Arc::clone(&auth_token);
                    tokio::spawn(async move {
                        let (reader, writer) = stream.into_split();
                        serve_connection(reader, writer, state, tx, Some(required)).await;
                    });
                }
            }
        }
    }))
}

async fn serve_connection<R, W>(
    reader: R,
    mut writer: W,
    state: Arc<GameDaemonState>,
    shutdown_tx: watch::Sender<bool>,
    required_auth_token: Option<Arc<String>>,
) where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut lines = BufReader::new(reader);
    if let Some(expected) = required_auth_token {
        let Ok(WireLine::Line(first_line)) = read_wire_line(&mut lines).await else {
            return;
        };
        let first_line = String::from_utf8_lossy(&first_line);
        let supplied = first_line.trim().strip_prefix("AUTH ").unwrap_or("");
        if !farsite_core::constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
            let encoded = serde_json::to_string(&ipc_err(
                DiagnosticCode::TransportError,
                "unauthorized IPC connection",
            ))
            .unwrap_or_default();
            let _ = writer.write_all(format!("{encoded}\n").as_bytes()).await;
            return;
        }
    }
    loop {
        let mut trigger_shutdown = false;
        let response = match read_wire_line(&mut lines).await {
            Ok(WireLine::Eof) | Err(_) => break,
            Ok(WireLine::TooLarge) => ipc_err(
                DiagnosticCode::InvalidQuery,
                format!("IPC request exceeds maximum size of {MAX_IPC_LINE_BYTES} bytes"),
            ),
            Ok(WireLine::Line(line)) if line.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(WireLine::Line(line)) => match serde_json::from_slice::<GameWireRequest>(&line) {
                Ok(wire) => {
                    if let Some(v) = wire.protocol_version
                        && v != GAME_IPC_PROTOCOL_VERSION
                        && !matches!(
                            wire.request.command,
                            GameIpcCommand::DaemonStatus | GameIpcCommand::DaemonStop
                        )
                    {
                        ipc_err(
                            DiagnosticCode::InvalidQuery,
                            format!(
                                "IPC protocol version mismatch: client v{v} != daemon v{GAME_IPC_PROTOCOL_VERSION}"
                            ),
                        )
                    } else {
                        trigger_shutdown = matches!(wire.request.command, GameIpcCommand::DaemonStop);
                        state
                            .dispatch_with_cwd(wire.request, wire.caller_cwd.as_deref())
                            .await
                    }
                }
                Err(e) => ipc_err(DiagnosticCode::InvalidQuery, format!("malformed IPC: {e}")),
            },
        };
        let encoded = serde_json::to_string(&response).unwrap_or_default();
        if writer
            .write_all(format!("{encoded}\n").as_bytes())
            .await
            .is_err()
        {
            break;
        }
        let _ = writer.flush().await;
        if trigger_shutdown {
            let _ = shutdown_tx.send(true);
            break;
        }
    }
}

fn ipc_err(code: DiagnosticCode, message: impl Into<String>) -> GameIpcResponse {
    GameIpcResponse::Error {
        diagnostic: GameDiagnostic {
            code,
            message: message.into(),
            target: None,
        },
    }
}
