//! Thin W3C WebDriver BiDi WebSocket adapter delegating request-ID multiplexing and event
//! broadcast to [`farsite_runtime::JsonRpcWsClient`].

use farsite_runtime::{JsonRpcEvent, JsonRpcWsClient, JsonRpcWsError, RpcDialect};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;
use tokio::sync::broadcast;

#[derive(Debug, Error)]
pub enum BidiError {
    #[error("Firefox binary not found; run `farsite install firefox` or set FARSITE_FIREFOX_PATH")]
    FirefoxNotFound,
    #[error("failed to launch Firefox: {0}")]
    Launch(String),
    #[error("BiDi WebSocket error: {0}")]
    WebSocket(String),
    #[error("BiDi protocol error ({error}): {message}")]
    Protocol { error: String, message: String },
    #[error("BiDi command '{method}' timed out after {timeout_ms}ms")]
    Timeout { method: String, timeout_ms: u64 },
    #[error("BiDi connection closed")]
    Closed,
    #[error("Firefox installer error: {0}")]
    Install(String),
}

impl From<JsonRpcWsError> for BidiError {
    fn from(err: JsonRpcWsError) -> Self {
        match err {
            JsonRpcWsError::WebSocket(m) => Self::WebSocket(m),
            JsonRpcWsError::Protocol { error, message, .. } => Self::Protocol { error, message },
            JsonRpcWsError::Timeout { method, timeout_ms } => Self::Timeout { method, timeout_ms },
            JsonRpcWsError::Closed => Self::Closed,
        }
    }
}

pub type BidiEvent = JsonRpcEvent;

/// Multiplexed W3C WebDriver BiDi WebSocket client.
#[derive(Clone)]
pub struct BidiConnection {
    inner: JsonRpcWsClient,
    download_dir: Option<Arc<PathBuf>>,
}

impl BidiConnection {
    pub async fn connect(ws_url: &str) -> Result<Self, BidiError> {
        let inner = JsonRpcWsClient::connect(ws_url, RpcDialect::Bidi).await?;
        Ok(Self {
            inner,
            download_dir: None,
        })
    }

    pub(crate) fn with_download_dir(mut self, dir: PathBuf) -> Self {
        self.download_dir = Some(Arc::new(dir));
        self
    }

    pub(crate) fn download_dir(&self) -> Option<&Path> {
        self.download_dir.as_deref().map(PathBuf::as_path)
    }

    pub fn ws_url(&self) -> &str {
        self.inner.ws_url()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<BidiEvent> {
        self.inner.subscribe()
    }

    pub async fn send(&self, method: &str, params: Value) -> Result<Value, BidiError> {
        self.send_with_timeout(method, params, Duration::from_secs(20))
            .await
    }

    pub async fn send_with_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, BidiError> {
        self.inner
            .send_with_timeout(None, method, params, timeout)
            .await
            .map_err(BidiError::from)
    }
}
