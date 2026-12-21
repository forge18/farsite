//! W3C WebDriver HTTP JSON transport for WebKit (`safaridriver` / `WebKitWebDriver`).

use crate::inspector::{self, Browser, Page, PageSettings};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum WebKitError {
    #[error("WebKit binary not found ({0})")]
    DriverNotFound(String),
    #[error("WebKit launch failed: {0}")]
    Launch(String),
    #[error("WebKit transport error: {0}")]
    Transport(String),
    #[error("WebKit protocol error ({error}): {message}")]
    Protocol { error: String, message: String },
}

#[derive(Debug, Clone)]
pub struct WebDriverClient {
    base_url: String,
    http: reqwest::Client,
    pub(crate) inspector: Option<Arc<Browser>>,
    context: Arc<tokio::sync::Mutex<Option<String>>>,
}

impl WebDriverClient {
    pub fn new(base_url: impl Into<String>) -> Result<Self, WebKitError> {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(30))
            .build()
            .map_err(|e| WebKitError::Transport(e.to_string()))?;
        let base_url = base_url.into().trim_end_matches('/').to_string();
        let inspector =
            if base_url.starts_with("inspector-pipe://") {
                Some(inspector::lookup(&base_url).ok_or_else(|| {
                    WebKitError::Transport("inspector process is not running".into())
                })?)
            } else {
                None
            };
        Ok(Self {
            base_url,
            http,
            inspector,
            context: Arc::default(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub(crate) async fn open_page(
        &self,
        settings: PageSettings,
        ignore: bool,
        proxy: Option<&str>,
    ) -> Result<Arc<Page>, WebKitError> {
        let browser = self
            .inspector
            .as_ref()
            .ok_or_else(|| WebKitError::Transport("inspector unavailable".into()))?;
        let mut context = self.context.lock().await;
        if context.is_none() {
            *context = Some(browser.create_context(ignore, proxy).await?);
        }
        browser
            .create_page(context.as_deref().unwrap(), settings)
            .await
    }

    /// A separate browser context for isolated storage and cookies.
    pub fn isolated(&self) -> Self {
        let mut client = self.clone();
        client.context = Arc::default();
        client
    }

    /// Close the context owned by this client and all pages in it.
    pub async fn close_context(&self) -> Result<(), WebKitError> {
        if let Some(browser) = &self.inspector {
            let mut context = self.context.lock().await;
            if let Some(id) = context.as_ref() {
                browser
                    .pipe
                    .root("Playwright.deleteContext", json!({"browserContextId":id}))
                    .await?;
                *context = None;
            }
        }
        Ok(())
    }

    pub async fn status(&self) -> Result<Value, WebKitError> {
        if let Some(browser) = &self.inspector {
            return browser.pipe.root("Playwright.getInfo", json!({})).await;
        }
        self.request(reqwest::Method::GET, "/status", None).await
    }

    pub async fn create_session(
        &self,
        ignore_https_errors: bool,
        proxy: Option<&str>,
    ) -> Result<String, WebKitError> {
        let mut always = json!({
            "acceptInsecureCerts": ignore_https_errors,
            "unhandledPromptBehavior": "ignore",
        });
        // Optional extra WebDriver capabilities (e.g. Tauri/Wails/Dioxus `tauri:options: { application }`).
        if let Ok(extra_caps) = std::env::var("FARSITE_WEBKIT_CAPABILITIES")
            && let Ok(Value::Object(map)) = serde_json::from_str::<Value>(&extra_caps)
            && let Some(dst) = always.as_object_mut()
        {
            for (k, v) in map {
                dst.insert(k, v);
            }
        }
        if let Ok(app_path) = std::env::var("FARSITE_TAURI_APP")
            && !app_path.trim().is_empty()
        {
            always["tauri:options"] = json!({ "application": app_path.trim() });
        }
        if let Some(p) = proxy
            && !p.is_empty()
        {
            always["proxy"] = json!({
                "proxyType": "manual",
                "httpProxy": p,
                "sslProxy": p,
            });
        }
        let body = json!({
            "capabilities": {
                "alwaysMatch": always,
                "firstMatch": [{}]
            }
        });
        let val = self
            .request(reqwest::Method::POST, "/session", Some(body))
            .await?;
        val["sessionId"]
            .as_str()
            .map(ToString::to_string)
            .ok_or_else(|| WebKitError::Protocol {
                error: "invalid session response".into(),
                message: format!("missing sessionId in {val}"),
            })
    }

    pub async fn delete_session(&self, session_id: &str) -> Result<(), WebKitError> {
        let _ = self
            .request(
                reqwest::Method::DELETE,
                &format!("/session/{session_id}"),
                None,
            )
            .await?;
        Ok(())
    }

    pub async fn get(&self, session_id: &str, path: &str) -> Result<Value, WebKitError> {
        self.request(
            reqwest::Method::GET,
            &format!("/session/{session_id}{path}"),
            None,
        )
        .await
    }

    pub async fn post(
        &self,
        session_id: &str,
        path: &str,
        body: Value,
    ) -> Result<Value, WebKitError> {
        self.request(
            reqwest::Method::POST,
            &format!("/session/{session_id}{path}"),
            Some(body),
        )
        .await
    }

    pub async fn delete(&self, session_id: &str, path: &str) -> Result<Value, WebKitError> {
        self.request(
            reqwest::Method::DELETE,
            &format!("/session/{session_id}{path}"),
            None,
        )
        .await
    }

    async fn request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<Value, WebKitError> {
        let url = format!("{}{}", self.base_url, path);
        let mut req = self.http.request(method, &url);
        if let Some(b) = body {
            req = req
                .header("content-type", "application/json; charset=utf-8")
                .body(b.to_string());
        }
        let resp = req
            .send()
            .await
            .map_err(|e| WebKitError::Transport(format!("{url}: {e}")))?;
        let status = resp.status();
        let text = resp
            .text()
            .await
            .map_err(|e| WebKitError::Transport(e.to_string()))?;
        let parsed: Value = serde_json::from_str(&text).map_err(|e| WebKitError::Protocol {
            error: "invalid_json".into(),
            message: format!("WebDriver HTTP {status}: {e}"),
        })?;
        let value = parsed.get("value").cloned().unwrap_or(parsed);
        if !status.is_success() || value.get("error").is_some() {
            let err = value["error"]
                .as_str()
                .unwrap_or_else(|| status.canonical_reason().unwrap_or("webdriver_error"))
                .to_string();
            let msg = value["message"].as_str().unwrap_or(&text).to_string();
            return Err(WebKitError::Protocol {
                error: err,
                message: msg,
            });
        }
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constructor_normalizes_base_url() {
        let client = WebDriverClient::new("http://127.0.0.1:4444///").unwrap();
        assert_eq!(client.base_url(), "http://127.0.0.1:4444");
        assert!(client.inspector.is_none());
    }

    #[test]
    fn missing_inspector_process_is_a_transport_error() {
        let error = WebDriverClient::new("inspector-pipe://farsite-test-missing").unwrap_err();
        assert!(matches!(error, WebKitError::Transport(message) if message == "inspector process is not running"));
    }
}
