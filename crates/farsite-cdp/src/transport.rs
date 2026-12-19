//! Thin Chrome DevTools Protocol (CDP) WebSocket adapter delegating request-ID multiplexing
//! and event broadcast to [`farsite_runtime::JsonRpcWsClient`].

use farsite_runtime::{JsonRpcEvent, JsonRpcWsClient, JsonRpcWsError, RpcDialect};
use serde_json::Value;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::broadcast;

#[derive(Debug, Error)]
pub enum CdpError {
    #[error("Chrome binary not found; run `farsite install chrome` or set FARSITE_CHROME_PATH")]
    ChromeNotFound,
    #[error("failed to launch Chrome: {0}")]
    Launch(String),
    #[error("CDP WebSocket error: {0}")]
    WebSocket(String),
    #[error("CDP protocol error ({code}): {message}")]
    Protocol { code: i64, message: String },
    #[error("CDP command '{method}' timed out after {timeout_ms}ms")]
    Timeout { method: String, timeout_ms: u64 },
    #[error("CDP connection closed")]
    Closed,
    #[error("CDP installer error: {0}")]
    Install(String),
}

impl From<JsonRpcWsError> for CdpError {
    fn from(err: JsonRpcWsError) -> Self {
        match err {
            JsonRpcWsError::WebSocket(m) => Self::WebSocket(m),
            JsonRpcWsError::Protocol { code, message, .. } => Self::Protocol { code, message },
            JsonRpcWsError::Timeout { method, timeout_ms } => Self::Timeout { method, timeout_ms },
            JsonRpcWsError::Closed => Self::Closed,
        }
    }
}

pub type CdpEvent = JsonRpcEvent;

/// Multiplexed CDP WebSocket connection supporting browser-level and session-scoped commands.
#[derive(Clone)]
pub struct CdpConnection {
    inner: JsonRpcWsClient,
}

impl CdpConnection {
    pub async fn connect(ws_url: &str) -> Result<Self, CdpError> {
        let inner = JsonRpcWsClient::connect(ws_url, RpcDialect::Cdp).await?;
        Ok(Self { inner })
    }

    pub fn ws_url(&self) -> &str {
        self.inner.ws_url()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CdpEvent> {
        self.inner.subscribe()
    }

    pub async fn send(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
    ) -> Result<Value, CdpError> {
        self.send_with_timeout(session_id, method, params, Duration::from_secs(20))
            .await
    }

    pub async fn send_with_timeout(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        self.inner
            .send_with_timeout(session_id, method, params, timeout)
            .await
            .map_err(CdpError::from)
    }
}
