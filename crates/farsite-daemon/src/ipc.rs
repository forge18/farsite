//! Local IPC server over Unix domain sockets (macOS/Linux) or TCP loopback (Windows),
//! with a background reaper timer, orphan process cleanup, and idle auto-exit.

use crate::resources::{
    remove_pid_record_in, sweep_orphans_for_socket_in, write_pid_record_in,
};
use crate::daemon::{DaemonConfig, DaemonState};
use farsite_proto::{ActionDiagnostic, DiagnosticCode, IpcCommand, IpcRequest, IpcResponse};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

pub fn default_socket_path() -> PathBuf {
    if let Ok(path) = std::env::var("FARSITE_SOCKET") {
        return farsite_proto::normalize_os_path(&path);
    }
    farsite_proto::farsite_cache_dir()
        .join("run")
        .join("farsite-daemon.sock")
}

struct EngineJob {
    request: IpcRequest,
    reply: oneshot::Sender<IpcResponse>,
}

pub struct DaemonServer {
    pub socket_path: PathBuf,
    runtime_dir: Option<PathBuf>,
    tx: mpsc::UnboundedSender<EngineJob>,
    ipc_handle: JoinHandle<()>,
    actor: Option<std::thread::JoinHandle<()>>,
    shutdown_rx: watch::Receiver<bool>,
}

impl DaemonServer {
    pub async fn start(
        socket_path: impl Into<PathBuf>,
        config: DaemonConfig,
    ) -> std::io::Result<Self> {
        let socket_path = socket_path.into();
        let runtime_dir = config.runtime_dir.clone();

        // Sweep any orphaned browser children/profiles from a prior crashed daemon on this socket.
        let _ = sweep_orphans_for_socket_in(&socket_path, runtime_dir.as_deref());

        if socket_path.exists() {
            let _ = std::fs::remove_file(&socket_path);
        }
        if let Some(parent) = socket_path.parent() {
            let _ = std::fs::create_dir_all(parent);
            #[cfg(unix)]
            if socket_path == default_socket_path() {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
            }
        }

        write_pid_record_in(&socket_path, runtime_dir.as_deref(), Vec::new(), Vec::new());

        let (tx, mut rx) = mpsc::unbounded_channel::<EngineJob>();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let sock_for_actor = socket_path.clone();
        let runtime_for_actor = runtime_dir.clone();

        // Dedicated single-threaded engine actor owning browser sessions
        // plus a background reaper ticker that shuts down idle browsers and auto-exits when idle.
        let actor = std::thread::Builder::new()
            .name("farsite-engine".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build engine runtime");
                rt.block_on(async move {
                    let tick_period = config.reaper_interval.max(std::time::Duration::from_millis(50));
                    let mut state = DaemonState::new(config);
                    let mut last_pid_state: (Vec<u32>, Vec<String>) = (Vec::new(), Vec::new());
                    let mut ticker = tokio::time::interval(tick_period);
                    ticker.tick().await; // consume initial immediate tick

                    loop {
                        tokio::select! {
                            maybe_job = rx.recv() => {
                                let Some(job) = maybe_job else {
                                    state.shutdown().await;
                                    break;
                                };
                                let is_stop = matches!(job.request.command, IpcCommand::DaemonStop);
                                let resp = state.handle_request(job.request).await;
                                let next_pid_state = (state.child_pids(), state.child_temp_dirs());
                                if next_pid_state != last_pid_state {
                                    write_pid_record_in(
                                        &sock_for_actor,
                                        runtime_for_actor.as_deref(),
                                        next_pid_state.0.clone(),
                                        next_pid_state.1.clone(),
                                    );
                                    last_pid_state = next_pid_state;
                                }
                                let _ = job.reply.send(resp);
                                if is_stop {
                                    break;
                                }
                            }
                            _ = ticker.tick() => {
                                let (reaped, chrome_closed) = state.reap_expired_and_idle().await;
                                if reaped > 0 || chrome_closed {
                                    let next_pid_state = (state.child_pids(), state.child_temp_dirs());
                                    if next_pid_state != last_pid_state {
                                        write_pid_record_in(
                                            &sock_for_actor,
                                            runtime_for_actor.as_deref(),
                                            next_pid_state.0.clone(),
                                            next_pid_state.1.clone(),
                                        );
                                        last_pid_state = next_pid_state;
                                    }
                                }
                                if state.is_idle_expired() {
                                    state.shutdown().await;
                                    break;
                                }
                            }
                        }
                    }

                    remove_pid_record_in(&sock_for_actor, runtime_for_actor.as_deref());
                    let _ = std::fs::remove_file(&sock_for_actor);
                    let _ = shutdown_tx.send(true);
                });
            })?;

        let ipc_handle = spawn_ipc_listener(&socket_path, tx.clone()).await?;

        Ok(Self {
            socket_path,
            runtime_dir,
            tx,
            ipc_handle,
            actor: Some(actor),
            shutdown_rx,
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
            request: IpcRequest { command: IpcCommand::DaemonStop, options: Default::default() },
            reply,
        });
        if let Some(actor) = self.actor.take() {
            let _ = actor.join();
        }
        remove_pid_record_in(&self.socket_path, self.runtime_dir.as_deref());
        let _ = std::fs::remove_file(&self.socket_path);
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
    let token_bytes = crate::crypto::random_bytes::<32>()
        .map_err(std::io::Error::other)?;
    let auth_token = Arc::new(crate::crypto::hex_encode(&token_bytes));
    let tmp_path = socket_path.with_extension("tmp");
    std::fs::write(&tmp_path, format!("{addr} {auth_token}"))?;
    let _ = std::fs::remove_file(socket_path);
    std::fs::rename(&tmp_path, socket_path)?;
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
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<IpcRequest>(&line) {
            Ok(request) => {
                let (reply_tx, reply_rx) = oneshot::channel();
                if tx
                    .send(EngineJob {
                        request,
                        reply: reply_tx,
                    })
                    .is_ok()
                {
                    reply_rx.await.unwrap_or_else(|_| IpcResponse::Error {
                        diagnostic: ActionDiagnostic {
                            code: DiagnosticCode::Detached,
                            message: "engine dropped response".into(),
                            target: None,
                            blocking_ref: None,
                            suggested_ref: None,
                        },
                    })
                } else {
                    IpcResponse::Error {
                        diagnostic: ActionDiagnostic {
                            code: DiagnosticCode::Detached,
                            message: "engine actor unavailable".into(),
                            target: None,
                            blocking_ref: None,
                            suggested_ref: None,
                        },
                    }
                }
            }
            Err(err) => IpcResponse::Error {
                diagnostic: ActionDiagnostic {
                    code: DiagnosticCode::Detached,
                    message: format!("malformed IPC request: {err}"),
                    target: None,
                    blocking_ref: None,
                    suggested_ref: None,
                },
            },
        };
        let encoded = serde_json::to_string(&resp).unwrap_or_default();
        if writer.write_all(format!("{encoded}\n").as_bytes()).await.is_err() {
            break;
        }
    }
}
