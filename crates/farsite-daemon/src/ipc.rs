//! Local IPC server over Unix domain sockets (macOS/Linux) or TCP loopback (Windows),
//! with a background reaper timer, orphan process cleanup, and idle auto-exit.

use crate::daemon::{DaemonConfig, DaemonState};
use crate::resources::{remove_pid_record_in, sweep_orphans_for_socket_in, write_pid_record_in};
use farsite_proto::{ActionDiagnostic, DiagnosticCode, IpcCommand, IpcRequest, IpcResponse};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WireRequest {
    #[serde(flatten)]
    pub request: IpcRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller_cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

impl From<IpcRequest> for WireRequest {
    fn from(request: IpcRequest) -> Self {
        let timeout_ms = request.options.timeout_ms;
        Self {
            request,
            caller_cwd: None,
            timeout_ms,
        }
    }
}

/// The startup lock serializes CLI auto-start attempts. The separate lifetime lock
/// lets the spawned daemon claim ownership while its parent holds the startup lock.
pub fn open_socket_lock(socket: &Path, suffix: &str) -> std::io::Result<File> {
    {
        let parent = socket.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        crate::crypto::create_owner_only_dir(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::symlink_metadata(parent)?;
            if !metadata.is_dir() || metadata.permissions().mode() & 0o022 != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "socket parent must be a private directory",
                ));
            }
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut path = socket.as_os_str().to_os_string();
    path.push(suffix);
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

struct EngineJob {
    request: WireRequest,
    reply: oneshot::Sender<IpcResponse>,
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
                    let mut jobs = JoinSet::new();
                    let mut reaper: Option<JoinHandle<()>> = None;
                    let mut ticker = tokio::time::interval(tick_period);
                    ticker.tick().await;
                    let mut stop_reply = None;

                    loop {
                        tokio::select! {
                            maybe_job = rx.recv() => {
                                let Some(job) = maybe_job else { break };
                                if matches!(job.request.request.command, IpcCommand::DaemonStop) {
                                    stop_reply = Some(job.reply);
                                    break;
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
                    jobs.shutdown().await;
                    if let Some(reaper) = reaper {
                        reaper.abort();
                        let _ = reaper.await;
                    }
                    state.shutdown().await;
                    if let Some(reply) = stop_reply {
                        let _ = reply.send(IpcResponse::Text { content: "farsite daemon stopped cleanly".into() });
                    }
                    remove_pid_record_in(&sock_for_actor, runtime_dir.as_deref());
                    let _ = std::fs::remove_file(&sock_for_actor);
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
    let mut lines = BufReader::new(reader).lines();
    if let Some(expected) = required_auth_token {
        let Ok(Some(first_line)) = lines.next_line().await else {
            return;
        };
        let supplied = first_line.trim().strip_prefix("AUTH ").unwrap_or("");
        if !crate::crypto::constant_time_eq(supplied.as_bytes(), expected.as_bytes()) {
            let err = IpcResponse::Error {
                diagnostic: ActionDiagnostic {
                    code: DiagnosticCode::BlockedByGuardrail,
                    message: "unauthorized IPC connection".into(),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                },
            };
            let encoded = serde_json::to_string(&err).unwrap_or_default();
            let _ = writer.write_all(format!("{encoded}\n").as_bytes()).await;
            return;
        }
    }
    let mut pending = VecDeque::new();
    loop {
        let line = if let Some(line) = pending.pop_front() {
            line
        } else {
            let Ok(Some(line)) = lines.next_line().await else {
                break;
            };
            line
        };
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<WireRequest>(&line) {
            Ok(request) => {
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
                            result = &mut reply_rx => {
                                break result.unwrap_or_else(|_| error_response(DiagnosticCode::Detached, "engine dropped response"));
                            }
                            next = lines.next_line() => match next {
                                Ok(Some(line)) => pending.push_back(line),
                                _ => return, // Dropping the reply receiver cancels the engine job.
                            }
                        }
                    }
                }
            }
            Err(err) => error_response(
                DiagnosticCode::Detached,
                format!("malformed IPC request: {err}"),
            ),
        };
        let encoded = serde_json::to_string(&resp).unwrap_or_default();
        if writer
            .write_all(format!("{encoded}\n").as_bytes())
            .await
            .is_err()
        {
            break;
        }
    }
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

async fn run_job(state: &DaemonState, mut job: EngineJob) {
    let WireRequest {
        mut request,
        caller_cwd,
        timeout_ms,
    } = job.request;
    if let Some(cwd) = caller_cwd {
        crate::daemon::resolve_request_paths(&mut request, &cwd);
    }
    let operation = async {
        if let Some(ms) = timeout_ms {
            tokio::time::timeout(Duration::from_millis(ms), state.dispatch_request(request))
                .await
                .unwrap_or_else(|_| {
                    error_response(
                        DiagnosticCode::SettleTimeout,
                        format!("IPC request timed out after {ms}ms"),
                    )
                })
        } else {
            state.dispatch_request(request).await
        }
    };
    tokio::select! {
        biased;
        _ = job.reply.closed() => {}
        response = operation => { let _ = job.reply.send(response); }
    }
}

#[cfg(unix)]
async fn endpoint_is_live(socket: &Path) -> bool {
    tokio::net::UnixStream::connect(socket).await.is_ok()
}

#[cfg(not(unix))]
async fn endpoint_is_live(socket: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(socket) else {
        return false;
    };
    let Some(addr) = raw.split_whitespace().next() else {
        return false;
    };
    tokio::net::TcpStream::connect(addr).await.is_ok()
}
