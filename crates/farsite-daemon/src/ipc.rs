//! Local IPC server over Unix domain sockets (macOS/Linux) or TCP loopback (Windows),
//! with a background reaper timer, orphan process cleanup, and idle auto-exit.

use crate::daemon::{DaemonConfig, DaemonState};
use crate::resources::{remove_pid_record_in, sweep_orphans_for_socket_in, write_pid_record_in};
pub use farsite_core::open_socket_lock;
use farsite_core::ipc_async::{WireLine, endpoint_is_live, read_wire_line};
use farsite_core::{MAX_IPC_LINE_BYTES, WireEnvelope};
use farsite_proto::{ActionDiagnostic, DiagnosticCode, IpcCommand, IpcRequest, IpcResponse};
use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::{JoinHandle, JoinSet, LocalSet};

pub fn default_socket_path() -> PathBuf {
    if let Ok(path) = std::env::var("FARSITE_SOCKET") {
        return farsite_proto::normalize_os_path(&path);
    }
    farsite_proto::farsite_cache_dir()
        .join("run")
        .join("farsite-daemon.sock")
}

/// Wire metadata is optional so requests constructed by existing Rust callers and older
/// CLI clients remain valid. Flattening preserves the original IPC request shape.
pub type WireRequest = WireEnvelope<IpcRequest>;

struct EngineJob {
    request: WireRequest,
    reply: oneshot::Sender<IpcResponse>,
}

enum EngineExit {
    Drained(oneshot::Sender<IpcResponse>),
}

pub struct DaemonServer {
    pub socket_path: PathBuf,
    tx: mpsc::UnboundedSender<EngineJob>,
    ipc_handle: JoinHandle<()>,
    actor: Option<std::thread::JoinHandle<()>>,
    shutdown_rx: watch::Receiver<bool>,
    _socket_owner: File,
}

impl DaemonServer {
    pub async fn start(
        socket_path: impl Into<PathBuf>,
        config: DaemonConfig,
    ) -> std::io::Result<Self> {
        let socket_path = socket_path.into();
        let socket_owner = open_socket_lock(&socket_path, ".owner.lock")?;
        socket_owner.try_lock().map_err(std::io::Error::from)?;
        // Also protect a live endpoint belonging to an older daemon without a lifetime lock.
        if endpoint_is_live(&socket_path).await {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "daemon already listening",
            ));
        }
        let runtime_dir = config.runtime_dir.clone();
        let _ = sweep_orphans_for_socket_in(&socket_path, runtime_dir.as_deref());
        if socket_path.exists() {
            std::fs::remove_file(&socket_path)?;
        }
        let (tx, mut rx) = mpsc::unbounded_channel::<EngineJob>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let ipc_handle = spawn_ipc_listener(&socket_path, tx.clone()).await?;
        write_pid_record_in(&socket_path, runtime_dir.as_deref(), Vec::new(), Vec::new());
        let sock_for_actor = socket_path.clone();
        let runtime_for_cleanup = runtime_dir.clone();

        // The dedicated engine runtime keeps browser background tasks alive, while each
        // request gets its own async task and acquires only its session's lock.
        let actor = std::thread::Builder::new()
            .name("farsite-engine".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build engine runtime");
                let local = LocalSet::new();
                local.block_on(&rt, async move {
                    let tick_period = config.reaper_interval.max(Duration::from_millis(50));
                    let state = Arc::new(DaemonState::new(config));
                    crate::daemon_log::log_event(
                        "INFO",
                        &format!("daemon started: {}", sock_for_actor.display()),
                    );
                    let mut jobs = JoinSet::new();
                    let (exit_tx, mut exit_rx) = mpsc::unbounded_channel();
                    let mut reaper: Option<JoinHandle<()>> = None;
                    let mut ticker = tokio::time::interval(tick_period);
                    ticker.tick().await;
                    let mut shutdown_reply = None;
                    let mut drain_completed = false;

                    loop {
                        tokio::select! {
                            maybe_job = rx.recv() => {
                                let Some(job) = maybe_job else { break };
                                if matches!(job.request.request.command, IpcCommand::DaemonStop) {
                                    crate::daemon_log::log_event("INFO", "daemon stop requested");
                                    shutdown_reply = Some((
                                        job.reply,
                                        IpcResponse::Text {
                                            content: "farsite daemon stopped cleanly".into(),
                                        },
                                    ));
                                    break;
                                }
                                if let IpcCommand::DaemonDrain { timeout_ms } = &job.request.request.command {
                                    let state = Arc::clone(&state);
                                    let exit_tx = exit_tx.clone();
                                    let timeout_ms = *timeout_ms;
                                    jobs.spawn_local(async move {
                                        run_drain(&state, timeout_ms, job.reply, exit_tx).await;
                                    });
                                    continue;
                                }
                                let state = Arc::clone(&state);
                                jobs.spawn_local(async move {
                                    run_job(&state, job).await;
                                });
                            }
                            _ = jobs.join_next(), if !jobs.is_empty() => {
                                if let Some((pids, dirs)) = state.try_child_resources() {
                                    write_pid_record_in(&sock_for_actor, runtime_dir.as_deref(), pids, dirs);
                                }
                            }
                            maybe_exit = exit_rx.recv() => {
                                if let Some(EngineExit::Drained(reply)) = maybe_exit {
                                    drain_completed = true;
                                    shutdown_reply = Some((reply, IpcResponse::Json {
                                        value: serde_json::json!({
                                            "draining": true,
                                            "drained": true,
                                            "active_sessions": 0,
                                        }),
                                    }));
                                    break;
                                }
                            }
                            _ = ticker.tick() => {
                                if jobs.is_empty() && state.is_idle_expired() {
                                    break;
                                }
                                if reaper.as_ref().is_none_or(JoinHandle::is_finished) {
                                    let state = Arc::clone(&state);
                                    reaper = Some(tokio::task::spawn_local(async move {
                                        state.reap_expired_and_idle().await;
                                    }));
                                }
                                if let Some((pids, dirs)) = state.try_child_resources() {
                                    write_pid_record_in(&sock_for_actor, runtime_dir.as_deref(), pids, dirs);
                                }
                            }
                        }
                    }

                    rx.close();
                    if drain_completed {
                        while jobs.join_next().await.is_some() {}
                    } else {
                        jobs.shutdown().await;
                    }
                    if let Some(reaper) = reaper {
                        reaper.abort();
                        let _ = reaper.await;
                    }
                    state.shutdown().await;
                    remove_pid_record_in(&sock_for_actor, runtime_dir.as_deref());
                    if let Err(error) = std::fs::remove_file(&sock_for_actor)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        crate::daemon_log::log_event(
                            "ERROR",
                            &format!("socket removal failed: {error}"),
                        );
                    }
                    crate::daemon_log::log_event("INFO", "daemon shutdown complete");
                    if let Some((reply, response)) = shutdown_reply {
                        let _ = reply.send(response);
                    }
                    let _ = shutdown_tx.send(true);
                });
            }).inspect_err(|_| {
                ipc_handle.abort();
                let _ = std::fs::remove_file(&socket_path);
                remove_pid_record_in(&socket_path, runtime_for_cleanup.as_deref());
            })?;

        Ok(Self {
            socket_path,
            tx,
            ipc_handle,
            actor: Some(actor),
            shutdown_rx,
            _socket_owner: socket_owner,
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    /// Resolves when the daemon exits via `farsite daemon stop` or idle auto-exit.
    pub async fn wait_shutdown(&self) {
        let mut rx = self.shutdown_rx.clone();
        let _ = rx.wait_for(|&done| done).await;
    }

    /// Direct in-process request dispatch to the engine actor.
    pub async fn send(&self, request: IpcRequest) -> IpcResponse {
        self.send_wire(request.into()).await
    }

    pub async fn send_wire(&self, request: WireRequest) -> IpcResponse {
        let (reply_tx, reply_rx) = oneshot::channel();
        if self
            .tx
            .send(EngineJob {
                request,
                reply: reply_tx,
            })
            .is_err()
        {
            return IpcResponse::Error {
                diagnostic: ActionDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: "engine actor stopped".into(),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                },
            };
        }
        reply_rx.await.unwrap_or_else(|_| IpcResponse::Error {
            diagnostic: ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: "engine actor dropped reply".into(),
                target: None,
                blocking_ref: None,
                suggested_ref: None,
            },
        })
    }

    pub async fn shutdown(&self) {
        let (reply, reply_rx) = oneshot::channel();
        let _ = self.tx.send(EngineJob {
            request: IpcRequest {
                command: IpcCommand::DaemonStop,
                options: Default::default(),
            }
            .into(),
            reply,
        });
        let _ = reply_rx.await;
        self.wait_shutdown().await;
    }
}

impl Drop for DaemonServer {
    fn drop(&mut self) {
        self.ipc_handle.abort();
        let (reply, _) = oneshot::channel();
        let _ = self.tx.send(EngineJob {
            request: IpcRequest {
                command: IpcCommand::DaemonStop,
                options: Default::default(),
            }
            .into(),
            reply,
        });
        if let Some(actor) = self.actor.take() {
            let _ = actor.join();
        }
    }
}

#[cfg(unix)]
async fn spawn_ipc_listener(
    socket_path: &Path,
    tx: mpsc::UnboundedSender<EngineJob>,
) -> std::io::Result<JoinHandle<()>> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    let listener = tokio::net::UnixListener::bind(socket_path)?;
    std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600))?;
    let expected_uid = std::fs::metadata(socket_path)?.uid();
    Ok(tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let Ok(cred) = stream.peer_cred() else {
                continue;
            };
            if cred.uid() != expected_uid {
                continue;
            }
            let tx = tx.clone();
            tokio::spawn(async move {
                let (reader, writer) = stream.into_split();
                serve_connection(reader, writer, tx, None).await;
            });
        }
    }))
}

#[cfg(not(unix))]
async fn spawn_ipc_listener(
    socket_path: &Path,
    tx: mpsc::UnboundedSender<EngineJob>,
) -> std::io::Result<JoinHandle<()>> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let addr = listener.local_addr()?;
    let token_bytes = crate::crypto::random_bytes::<32>().map_err(std::io::Error::other)?;
    let auth_token = Arc::new(crate::crypto::hex_encode(&token_bytes));
    crate::crypto::write_owner_only_file(
        socket_path, format!("{addr} {auth_token}").as_bytes(), false,
    )?;
    Ok(tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let tx = tx.clone();
            let required_token = Arc::clone(&auth_token);
            tokio::spawn(async move {
                let (reader, writer) = stream.into_split();
                serve_connection(reader, writer, tx, Some(required_token)).await;
            });
        }
    }))
}

async fn serve_connection<R, W>(
    reader: R,
    mut writer: W,
    tx: mpsc::UnboundedSender<EngineJob>,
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
        if !crate::crypto::constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
            let encoded = serde_json::to_string(&error_response(
                DiagnosticCode::BlockedByGuardrail,
                "unauthorized IPC connection",
            ))
            .unwrap_or_default();
            let _ = writer.write_all(format!("{encoded}\n").as_bytes()).await;
            return;
        }
    }
    let mut pending = VecDeque::new();
    loop {
        let line = if let Some(line) = pending.pop_front() {
            line
        } else {
            match read_wire_line(&mut lines).await {
                Ok(WireLine::Line(line)) => WireLine::Line(line),
                Ok(WireLine::TooLarge) => WireLine::TooLarge,
                Ok(WireLine::Eof) | Err(_) => break,
            }
        };
        let response = match line {
            WireLine::TooLarge => error_response(
                DiagnosticCode::InvalidQuery,
                format!("IPC request exceeds maximum size of {MAX_IPC_LINE_BYTES} bytes"),
            ),
            WireLine::Line(line) if line.iter().all(u8::is_ascii_whitespace) => continue,
            WireLine::Line(line) => match serde_json::from_slice::<WireRequest>(&line) {
                Ok(request) => {
                    if let Some(response) = protocol_version_error(&request) {
                        response
                    } else {
                        let (reply_tx, mut reply_rx) = oneshot::channel();
                        if tx
                            .send(EngineJob {
                                request,
                                reply: reply_tx,
                            })
                            .is_err()
                        {
                            error_response(DiagnosticCode::Detached, "engine actor unavailable")
                        } else {
                            loop {
                                tokio::select! {
                                    result = &mut reply_rx => break result.unwrap_or_else(|_| error_response(DiagnosticCode::Detached, "engine dropped response")),
                                    next = read_wire_line(&mut lines) => match next {
                                        Ok(WireLine::Line(line)) => pending.push_back(WireLine::Line(line)),
                                        Ok(WireLine::TooLarge) => pending.push_back(WireLine::TooLarge),
                                        Ok(WireLine::Eof) | Err(_) => return,
                                    }
                                }
                            }
                        }
                    }
                }
                Err(err) => error_response(
                    DiagnosticCode::InvalidQuery,
                    format!("malformed IPC request: {err}"),
                ),
            },
            WireLine::Eof => break,
        };
        let encoded = serde_json::to_string(&response).unwrap_or_default();
        if writer
            .write_all(format!("{encoded}\n").as_bytes())
            .await
            .is_err()
        {
            break;
        }
    }
}

fn protocol_version_error(request: &WireRequest) -> Option<IpcResponse> {
    let version = request.protocol_version?;
    if version == farsite_proto::IPC_PROTOCOL_VERSION
        || matches!(
            request.request.command,
            IpcCommand::DaemonStop | IpcCommand::DaemonStatus
                | IpcCommand::DaemonDrain { .. } | IpcCommand::DaemonLogs { .. }
        )
    {
        return None;
    }
    Some(error_response(
        DiagnosticCode::InvalidQuery,
        format!(
            "IPC protocol version mismatch: client v{version} != daemon v{}; run 'farsite daemon stop' to restart",
            farsite_proto::IPC_PROTOCOL_VERSION
        ),
    ))
}

fn error_response(code: DiagnosticCode, message: impl Into<String>) -> IpcResponse {
    IpcResponse::Error {
        diagnostic: ActionDiagnostic {
            code,
            message: message.into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        },
    }
}

async fn run_drain(
    state: &DaemonState,
    timeout_ms: Option<u64>,
    reply: oneshot::Sender<IpcResponse>,
    exit_tx: mpsc::UnboundedSender<EngineExit>,
) {
    state.begin_drain();
    let deadline =
        tokio::time::Instant::now() + Duration::from_millis(timeout_ms.unwrap_or(30_000));
    loop {
        let active_sessions = state.session_count();
        if active_sessions == 0 {
            let _ = exit_tx.send(EngineExit::Drained(reply));
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = reply.send(IpcResponse::Json {
                value: serde_json::json!({
                    "draining": true,
                    "drained": false,
                    "active_sessions": active_sessions,
                }),
            });
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

async fn run_job(state: &DaemonState, mut job: EngineJob) {
    let WireRequest {
        mut request,
        caller_cwd,
        timeout_ms,
        ..
    } = job.request;
    if let Some(cwd) = caller_cwd {
        crate::daemon::resolve_request_paths(&mut request, &cwd);
    }
    request.options.timeout_ms = request.options.timeout_ms.or(timeout_ms);
    let operation = state.dispatch_request(request);
    tokio::select! {
        biased;
        _ = job.reply.closed() => {}
        response = operation => {
            if let IpcResponse::Error { diagnostic } = &response {
                crate::daemon_log::log_event("ERROR", &format!("request failed: {:?}", diagnostic.code));
            }
            let _ = job.reply.send(response);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncBufReadExt;

    fn wire(command: IpcCommand, version: u32) -> WireRequest {
        WireRequest {
            request: IpcRequest {
                command,
                options: Default::default(),
            },
            caller_cwd: None,
            timeout_ms: None,
            protocol_version: Some(version),
            client_version: None,
        }
    }

    #[test]
    fn protocol_mismatch_blocks_regular_commands_but_allows_daemon_controls() {
        let mismatch = protocol_version_error(&wire(IpcCommand::Map, 1)).unwrap();
        assert!(
            matches!(mismatch, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::InvalidQuery && diagnostic.message.contains("client v1"))
        );
        assert!(protocol_version_error(&wire(IpcCommand::DaemonStatus, 1)).is_none());
        assert!(protocol_version_error(&wire(IpcCommand::DaemonStop, 1)).is_none());
        assert!(protocol_version_error(&wire(IpcCommand::DaemonDrain { timeout_ms: None }, 1)).is_none());
        assert!(protocol_version_error(&wire(IpcCommand::DaemonLogs { lines: None }, 1)).is_none());
    }

    #[tokio::test]
    async fn malformed_and_oversized_lines_recover_for_later_requests() {
        let (server_io, client_io) = tokio::io::duplex(64 * 1024);
        let (reader, writer) = tokio::io::split(server_io);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = tokio::spawn(serve_connection(reader, writer, tx, None));
        let actor = tokio::spawn(async move { let job = rx.recv().await.unwrap(); let _ = job.reply.send(IpcResponse::Json { value: serde_json::json!({"active_sessions": 0}) }); });
        let (mut client_read, mut client_write) = tokio::io::split(client_io);
        let reader_task = tokio::spawn(async move {
            let mut lines = BufReader::new(&mut client_read).lines();
            let first = serde_json::from_str::<IpcResponse>(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let second = serde_json::from_str::<IpcResponse>(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let third = serde_json::from_str::<IpcResponse>(&lines.next_line().await.unwrap().unwrap()).unwrap();
            (first, second, third)
        });
        client_write.write_all(b"{malformed}\n").await.unwrap();
        client_write.write_all(&vec![b'x'; MAX_IPC_LINE_BYTES + 1]).await.unwrap();
        client_write.write_all(b"\n").await.unwrap();
        let request = serde_json::to_vec(&wire(IpcCommand::DaemonStatus, farsite_proto::IPC_PROTOCOL_VERSION)).unwrap();
        client_write.write_all(&request).await.unwrap();
        client_write.write_all(b"\n").await.unwrap();
        let (first, second, third) = reader_task.await.unwrap();
        assert!(matches!(first, IpcResponse::Error { .. }));
        assert!(matches!(second, IpcResponse::Error { .. }));
        assert!(matches!(third, IpcResponse::Json { .. }));
        drop(client_write);
        server.await.unwrap();
        actor.await.unwrap();
    }
}
