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

impl BidiError {
    /// True when Gecko transiently discarded a BrowsingContext during a cross-process
    /// Fission navigation swap (`no such frame` / `DiscardedBrowsingContextError`).
    pub fn is_transient_context_error(&self) -> bool {
        matches!(
            self,
            Self::Protocol { error, message }
                if error == "no such frame" || message.contains("DiscardedBrowsingContextError")
        )
    }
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
    pub(crate) proxy_credentials: Option<Arc<ProxyCredentials>>,
    download_dir: Option<Arc<PathBuf>>,
}

pub(crate) struct ProxyCredentials {
    pub origin: String,
    pub username: String,
    pub password: String,
}

pub(crate) fn http_origin(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_default()
}

// Keep proxy credentials off browser command lines and in the protocol client.
pub(crate) fn proxy_settings(proxy: &str) -> (String, Option<Arc<ProxyCredentials>>) {
    let input = if proxy.contains("://") {
        proxy.to_owned()
    } else {
        format!("http://{proxy}")
    };
    if let Ok(mut url) = url::Url::parse(&input)
        && !url.username().is_empty()
        && url.host_str().is_some()
        && matches!(url.scheme(), "http" | "https")
    {
        let decode = |s: &str| {
            url::form_urlencoded::parse(
                s.replace('+', "%2B")
                    .replace('&', "%26")
                    .replace('=', "%3D")
                    .as_bytes(),
            )
            .next()
            .map(|(key, _)| key.into_owned())
            .unwrap_or_default()
        };
        let credentials = Arc::new(ProxyCredentials {
            origin: url.origin().ascii_serialization(),
            username: decode(url.username()),
            password: decode(url.password().unwrap_or("")),
        });
        let _ = url.set_password(None);
        let _ = url.set_username("");
        return (
            url.as_str().trim_end_matches('/').to_owned(),
            Some(credentials),
        );
    }
    (proxy.to_owned(), None)
}

impl BidiConnection {
    pub async fn connect(ws_url: &str) -> Result<Self, BidiError> {
        let inner = JsonRpcWsClient::connect(ws_url, RpcDialect::Bidi).await?;
        Ok(Self {
            inner,
            proxy_credentials: None,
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

    /// Send a BiDi command targeting a BrowsingContext, retrying transient Fission
    /// `DiscardedBrowsingContextError` / `no such frame` errors while a navigation swap settles.
    pub async fn send_context_retry(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Value, BidiError> {
        const MAX_ATTEMPTS: usize = 6;
        let mut last_err = None;
        for attempt in 0..MAX_ATTEMPTS {
            match self.send(method, params.clone()).await {
                Ok(val) => return Ok(val),
                Err(err) if err.is_transient_context_error() && attempt + 1 < MAX_ATTEMPTS => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.unwrap_or(BidiError::Closed))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_error_identifies_transient_context_failure() {
        let error = BidiError::from(JsonRpcWsError::Protocol {
            code: 404,
            error: "no such frame".into(),
            message: "context was discarded".into(),
        });
        assert!(error.is_transient_context_error());
        assert!(matches!(error, BidiError::Protocol { error, .. } if error == "no such frame"));
    }

    #[test]
    fn proxy_settings_strip_and_decode_credentials() {
        let (proxy, credentials) = proxy_settings("http://u%26x:p%3Dy@proxy.test:8080");
        let credentials = credentials.unwrap();
        assert_eq!(proxy, "http://proxy.test:8080");
        assert_eq!(credentials.username, "u&x");
        assert_eq!(credentials.password, "p=y");
        assert_eq!(credentials.origin, "http://proxy.test:8080");
    }
}
