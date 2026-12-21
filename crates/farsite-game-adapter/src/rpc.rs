//! Shared line-delimited JSON-RPC 2.0 client powering both `SdkAdapter` (TCP loopback)
//! and `ExternalPluginAdapter` (out-of-process stdio or TCP plugin bridge).

use farsite_game_proto::{DiagnosticCode, GameDiagnostic, PluginRpcRequest, PluginRpcResponse};
use serde_json::Value;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

const RPC_TIMEOUT: Duration = Duration::from_secs(5);

enum RpcTransport {
    Tcp {
        reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
        writer: tokio::net::tcp::OwnedWriteHalf,
        peer_port: Option<u16>,
    },
    Stdio {
        child: Box<Child>,
        reader: BufReader<ChildStdout>,
        writer: Option<ChildStdin>,
    },
}

/// Shared newline-delimited JSON-RPC peer over TCP or child stdio.
pub struct JsonRpcClient {
    transport: RpcTransport,
    next_id: u64,
}

impl JsonRpcClient {
    pub async fn connect_tcp(addr: &str) -> Result<Self, GameDiagnostic> {
        let host_port = addr
            .trim()
            .trim_start_matches("sdk://")
            .trim_start_matches("plugin://")
            .trim_start_matches("tcp://");
        let stream = tokio::time::timeout(RPC_TIMEOUT, TcpStream::connect(host_port))
            .await
            .map_err(|_| {
                rpc_err(
                    DiagnosticCode::Timeout,
                    format!("timeout connecting to {host_port}"),
                )
            })?
            .map_err(|e| {
                rpc_err(
                    DiagnosticCode::TransportError,
                    format!("connect {host_port}: {e}"),
                )
            })?;
        let peer_port = stream.peer_addr().ok().map(|a| a.port());
        let (r, w) = stream.into_split();
        Ok(Self {
            transport: RpcTransport::Tcp {
                reader: BufReader::new(r),
                writer: w,
                peer_port,
            },
            next_id: 1,
        })
    }

    /// Return the plugin child process PID (for stdio transports), so callers never confuse it
    /// with the target game process PID.
    pub fn child_pid(&self) -> Option<u32> {
        match &self.transport {
            RpcTransport::Stdio { child, .. } => child.id(),
            RpcTransport::Tcp { .. } => None,
        }
    }

    /// Return the JSON-RPC peer port (for TCP transports), so callers never confuse it with a
    /// separately supplied game engine endpoint port.
    pub fn rpc_port(&self) -> Option<u16> {
        match &self.transport {
            RpcTransport::Tcp { peer_port, .. } => *peer_port,
            RpcTransport::Stdio { .. } => None,
        }
    }

    pub fn spawn_stdio(command: &str, args: &[String]) -> Result<Self, GameDiagnostic> {
        let mut child = Command::new(command)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::inherit())
            .spawn()
            .map_err(|e| {
                rpc_err(
                    DiagnosticCode::EngineError,
                    format!("spawn plugin '{command}': {e}"),
                )
            })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| rpc_err(DiagnosticCode::TransportError, "plugin stdin unavailable"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| rpc_err(DiagnosticCode::TransportError, "plugin stdout unavailable"))?;
        Ok(Self {
            transport: RpcTransport::Stdio {
                child: Box::new(child),
                reader: BufReader::new(stdout),
                writer: Some(stdin),
            },
            next_id: 1,
        })
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value, GameDiagnostic> {
        let id = self.next_id;
        self.next_id += 1;
        let req = PluginRpcRequest {
            id,
            method: method.to_string(),
            params,
        };
        let mut encoded = serde_json::to_string(&req)
            .map_err(|e| rpc_err(DiagnosticCode::InvalidQuery, e.to_string()))?;
        encoded.push('\n');

        let deadline = tokio::time::Instant::now() + RPC_TIMEOUT;
        match &mut self.transport {
            RpcTransport::Tcp { writer, .. } => {
                writer.write_all(encoded.as_bytes()).await.map_err(|e| {
                    rpc_err(
                        DiagnosticCode::TransportError,
                        format!("write rpc '{method}': {e}"),
                    )
                })?;
                writer
                    .flush()
                    .await
                    .map_err(|e| rpc_err(DiagnosticCode::TransportError, e.to_string()))?;
            }
            RpcTransport::Stdio { writer, .. } => {
                let writer = writer
                    .as_mut()
                    .ok_or_else(|| rpc_err(DiagnosticCode::Detached, "plugin stdin is closed"))?;
                writer.write_all(encoded.as_bytes()).await.map_err(|e| {
                    rpc_err(
                        DiagnosticCode::TransportError,
                        format!("write plugin '{method}': {e}"),
                    )
                })?;
                writer
                    .flush()
                    .await
                    .map_err(|e| rpc_err(DiagnosticCode::TransportError, e.to_string()))?;
            }
        }

        loop {
            let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
            if rem.is_zero() {
                return Err(rpc_err(
                    DiagnosticCode::Timeout,
                    format!("rpc '{method}' timed out"),
                ));
            }
            let mut line = String::new();
            let n = match &mut self.transport {
                RpcTransport::Tcp { reader, .. } => {
                    tokio::time::timeout(rem, reader.read_line(&mut line))
                        .await
                        .map_err(|_| {
                            rpc_err(DiagnosticCode::Timeout, format!("rpc '{method}' timed out"))
                        })?
                        .map_err(|e| {
                            rpc_err(
                                DiagnosticCode::TransportError,
                                format!("read rpc '{method}': {e}"),
                            )
                        })?
                }
                RpcTransport::Stdio { reader, .. } => {
                    tokio::time::timeout(rem, reader.read_line(&mut line))
                        .await
                        .map_err(|_| {
                            rpc_err(
                                DiagnosticCode::Timeout,
                                format!("plugin rpc '{method}' timed out"),
                            )
                        })?
                        .map_err(|e| {
                            rpc_err(
                                DiagnosticCode::TransportError,
                                format!("read plugin '{method}': {e}"),
                            )
                        })?
                }
            };
            if n == 0 {
                return Err(rpc_err(
                    DiagnosticCode::Detached,
                    "JSON-RPC peer closed connection",
                ));
            }
            if line.trim().is_empty() {
                continue;
            }
            let resp: PluginRpcResponse = serde_json::from_str(&line).map_err(|e| {
                rpc_err(
                    DiagnosticCode::EngineError,
                    format!("invalid rpc response: {e}"),
                )
            })?;
            // Skip stale/out-of-order responses or async notifications with non-matching IDs.
            if resp.id != id {
                continue;
            }
            if let Some(err) = resp.error {
                return Err(rpc_err(
                    DiagnosticCode::EngineError,
                    format!("rpc '{method}' error ({}): {}", err.code, err.message),
                ));
            }
            return Ok(resp.result.unwrap_or(Value::Null));
        }
    }

    pub async fn shutdown(&mut self) {
        if let RpcTransport::Stdio { child, writer, .. } = &mut self.transport {
            // EOF lets a plugin reap a game process it owns before the host exits.
            drop(writer.take());
            if !matches!(
                tokio::time::timeout(Duration::from_secs(1), child.wait()).await,
                Ok(Ok(_))
            ) {
                let _ = child.kill().await;
                let _ = child.wait().await;
            }
        }
    }
}

fn rpc_err(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}
