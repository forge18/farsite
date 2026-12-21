//! Thin Chrome DevTools Protocol (CDP) WebSocket adapter delegating request-ID multiplexing
//! and event broadcast to [`farsite_runtime::JsonRpcWsClient`].

use farsite_runtime::{JsonRpcEvent, JsonRpcWsClient, JsonRpcWsError, RpcDialect};
use serde_json::Value;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::Mutex;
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
    pub(crate) proxy_credentials: Option<Arc<ProxyCredentials>>,
    download_dirs: Arc<Mutex<HashMap<String, Weak<DownloadDirectory>>>>,
}

pub(crate) struct DownloadDirectory(pub PathBuf);

impl DownloadDirectory {
    pub fn create() -> Result<Arc<Self>, CdpError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT_DIR: AtomicU64 = AtomicU64::new(0);
        loop {
            let seq = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir()
                .join(format!("farsite-downloads-{}-{seq}", std::process::id()));
            #[cfg(unix)]
            let created = {
                use std::os::unix::fs::DirBuilderExt;
                std::fs::DirBuilder::new().mode(0o700).create(&dir)
            };
            #[cfg(not(unix))]
            let created = std::fs::create_dir(&dir);
            match created {
                Ok(()) => return Ok(Arc::new(Self(dir))),
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    return Err(CdpError::Launch(format!(
                        "create download directory: {err}"
                    )));
                }
            }
        }
    }
}

impl Drop for DownloadDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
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

impl CdpConnection {
    pub async fn connect(ws_url: &str) -> Result<Self, CdpError> {
        let inner = JsonRpcWsClient::connect(ws_url, RpcDialect::Cdp).await?;
        Ok(Self {
            inner,
            proxy_credentials: None,
            download_dirs: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    // CDP sets download behavior per browser context. Popups and borrowed tabs
    // must share the configured directory without overwriting one another's paths.
    pub(crate) async fn context_download_directory(
        &self,
        context: &str,
        directory: &Arc<DownloadDirectory>,
    ) -> Result<Arc<DownloadDirectory>, CdpError> {
        let mut dirs = self.download_dirs.lock().await;
        dirs.retain(|_, dir| dir.strong_count() > 0);
        if let Some(dir) = dirs.get(context).and_then(Weak::upgrade) {
            return Ok(dir);
        }
        let mut params = serde_json::json!({
            "behavior": "allowAndName",
            "downloadPath": farsite_proto::format_display_path(&directory.0),
            "eventsEnabled": true,
        });
        if !context.is_empty() {
            params["browserContextId"] = serde_json::json!(context);
        }
        self.send(None, "Browser.setDownloadBehavior", params)
            .await?;
        dirs.insert(context.to_owned(), Arc::downgrade(directory));
        Ok(directory.clone())
    }

    pub(crate) async fn release_context_download_directory(
        &self,
        context: &str,
        directory: Arc<DownloadDirectory>,
    ) {
        let mut dirs = self.download_dirs.lock().await;
        if Arc::strong_count(&directory) == 1 {
            let mut params = serde_json::json!({"behavior": "default", "eventsEnabled": false});
            if !context.is_empty() {
                params["browserContextId"] = serde_json::json!(context);
            }
            let _ = self
                .send_with_timeout(None, "Browser.setDownloadBehavior", params, Duration::from_secs(2))
                .await;
            dirs.remove(context);
        }
        // Release this tab's reference before another tab can close concurrently.
        drop(directory);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn protocol_errors_preserve_code_and_message() {
        let error = CdpError::from(JsonRpcWsError::Protocol {
            code: -32601,
            message: "unknown method".into(),
            error: String::new(),
        });
        assert!(matches!(error, CdpError::Protocol { code: -32601, message } if message == "unknown method"));
    }

    #[test]
    fn proxy_credentials_are_removed_from_url_and_decoded() {
        let (proxy, credentials) = proxy_settings("https://user%2Bname:p%40ss@proxy.test:8443/");
        let credentials = credentials.unwrap();
        assert_eq!(proxy, "https://proxy.test:8443");
        assert_eq!(credentials.username, "user+name");
        assert_eq!(credentials.password, "p@ss");
        assert_eq!(credentials.origin, "https://proxy.test:8443");
    }
}
