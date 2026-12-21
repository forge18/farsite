//! Single multiplexed JSON-RPC WebSocket transport shared by Chrome (`farsite-cdp`)
//! and Firefox (`farsite-bidi`), parameterized by [`RpcDialect`].

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use thiserror::Error;
use tokio::sync::{Mutex, broadcast, mpsc, oneshot};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

/// Wire framing dialect for JSON-RPC WebSocket messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RpcDialect {
    /// Chrome DevTools Protocol: `{ id, result | error:{code,message}, sessionId? }`,
    /// events `{ method, params, sessionId? }`.
    Cdp,
    /// W3C WebDriver BiDi: `{ type: "success"|"error"|"event", id?, result?, error?, message?, method?, params? }`.
    Bidi,
}

#[derive(Debug, Error)]
pub enum JsonRpcWsError {
    #[error("WebSocket error: {0}")]
    WebSocket(String),
    #[error("protocol error ({error}): {message}")]
    Protocol {
        code: i64,
        error: String,
        message: String,
    },
    #[error("command '{method}' timed out after {timeout_ms}ms")]
    Timeout { method: String, timeout_ms: u64 },
    #[error("WebSocket connection closed")]
    Closed,
}

#[derive(Debug, Clone)]
pub struct JsonRpcEvent {
    pub method: String,
    pub params: Value,
    pub session_id: Option<String>,
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, JsonRpcWsError>>>>>;

/// Multiplexed async WebSocket client with request-ID correlation and broadcast event delivery.
#[derive(Clone)]
pub struct JsonRpcWsClient {
    next_id: Arc<AtomicU64>,
    outbound_tx: mpsc::UnboundedSender<String>,
    pending: PendingMap,
    events_tx: broadcast::Sender<JsonRpcEvent>,
    ws_url: String,
}

impl JsonRpcWsClient {
    pub async fn connect(ws_url: &str, dialect: RpcDialect) -> Result<Self, JsonRpcWsError> {
        let (ws_stream, _) = connect_async(ws_url)
            .await
            .map_err(|e| JsonRpcWsError::WebSocket(e.to_string()))?;
        let (mut write, mut read) = ws_stream.split();

        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<String>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let (events_tx, _) = broadcast::channel::<JsonRpcEvent>(1024);

        tokio::spawn(async move {
            while let Some(msg) = outbound_rx.recv().await {
                if write.send(Message::Text(msg.into())).await.is_err() {
                    break;
                }
            }
        });

        let pending_reader = Arc::clone(&pending);
        let events_reader = events_tx.clone();
        tokio::spawn(async move {
            while let Some(frame) = read.next().await {
                let text = match frame {
                    Ok(Message::Text(t)) => t.to_string(),
                    Ok(Message::Binary(b)) => String::from_utf8_lossy(&b).into_owned(),
                    Ok(Message::Close(_)) | Err(_) => break,
                    _ => continue,
                };
                let Ok(val) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                dispatch_incoming(dialect, val, &pending_reader, &events_reader).await;
            }

            let mut guard = pending_reader.lock().await;
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err(JsonRpcWsError::Closed));
            }
        });

        Ok(Self {
            next_id: Arc::new(AtomicU64::new(1)),
            outbound_tx,
            pending,
            events_tx,
            ws_url: ws_url.to_string(),
        })
    }

    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    pub fn subscribe(&self) -> broadcast::Receiver<JsonRpcEvent> {
        self.events_tx.subscribe()
    }

    pub async fn send_with_timeout(
        &self,
        session_id: Option<&str>,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, JsonRpcWsError> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let mut payload = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            payload["sessionId"] = Value::String(sid.to_string());
        }

        let (tx, rx) = oneshot::channel();
        self.pending.lock().await.insert(id, tx);

        if self.outbound_tx.send(payload.to_string()).is_err() {
            self.pending.lock().await.remove(&id);
            return Err(JsonRpcWsError::Closed);
        }

        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err(JsonRpcWsError::Closed),
            Err(_) => {
                self.pending.lock().await.remove(&id);
                Err(JsonRpcWsError::Timeout {
                    method: method.to_string(),
                    timeout_ms: timeout.as_millis() as u64,
                })
            }
        }
    }
}

async fn dispatch_incoming(
    dialect: RpcDialect,
    val: Value,
    pending: &PendingMap,
    events: &broadcast::Sender<JsonRpcEvent>,
) {
    match dialect {
        RpcDialect::Cdp => {
            if let Some(id) = val.get("id").and_then(Value::as_u64) {
                if let Some(tx) = pending.lock().await.remove(&id) {
                    if let Some(err) = val.get("error") {
                        let code = err.get("code").and_then(Value::as_i64).unwrap_or(-1);
                        let message = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown CDP error")
                            .to_string();
                        let _ = tx.send(Err(JsonRpcWsError::Protocol {
                            code,
                            error: code.to_string(),
                            message,
                        }));
                    } else {
                        let res = val.get("result").cloned().unwrap_or_else(|| json!({}));
                        let _ = tx.send(Ok(res));
                    }
                }
            } else if let Some(method) = val.get("method").and_then(Value::as_str) {
                let _ = events.send(JsonRpcEvent {
                    method: method.to_string(),
                    params: val.get("params").cloned().unwrap_or_else(|| json!({})),
                    session_id: val
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .map(ToString::to_string),
                });
            }
        }
        RpcDialect::Bidi => match val.get("type").and_then(Value::as_str).unwrap_or("") {
            "success" => {
                if let Some(id) = val.get("id").and_then(Value::as_u64)
                    && let Some(tx) = pending.lock().await.remove(&id)
                {
                    let res = val.get("result").cloned().unwrap_or_else(|| json!({}));
                    let _ = tx.send(Ok(res));
                }
            }
            "error" => {
                if let Some(id) = val.get("id").and_then(Value::as_u64)
                    && let Some(tx) = pending.lock().await.remove(&id)
                {
                    let error = val
                        .get("error")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                        .to_string();
                    let message = val
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("BiDi command failed")
                        .to_string();
                    let _ = tx.send(Err(JsonRpcWsError::Protocol {
                        code: -1,
                        error,
                        message,
                    }));
                }
            }
            "event" => {
                if let Some(method) = val.get("method").and_then(Value::as_str) {
                    let _ = events.send(JsonRpcEvent {
                        method: method.to_string(),
                        params: val.get("params").cloned().unwrap_or_else(|| json!({})),
                        session_id: None,
                    });
                }
            }
            _ => {}
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn routes_responses_by_id_and_delivers_events() {
        let (a_tx, a_rx) = oneshot::channel();
        let (b_tx, b_rx) = oneshot::channel();
        let pending = Arc::new(Mutex::new(HashMap::from([(1, a_tx), (2, b_tx)])));
        let (events, _) = broadcast::channel(4);
        let mut subscribed = events.subscribe();
        dispatch_incoming(RpcDialect::Cdp, json!({"id":2,"result":{"n":2}}), &pending, &events).await;
        dispatch_incoming(RpcDialect::Cdp, json!({"method":"Page.ready","params":{"ok":true}}), &pending, &events).await;
        assert_eq!(b_rx.await.unwrap().unwrap()["n"], 2);
        assert_eq!(subscribed.recv().await.unwrap().method, "Page.ready");
        dispatch_incoming(RpcDialect::Cdp, json!({"id":1,"result":{"n":1}}), &pending, &events).await;
        assert_eq!(a_rx.await.unwrap().unwrap()["n"], 1);
    }

    #[tokio::test]
    async fn ignores_malformed_shape_and_propagates_protocol_errors() {
        let (tx, rx) = oneshot::channel();
        let pending = Arc::new(Mutex::new(HashMap::from([(7, tx)])));
        let (events, _) = broadcast::channel(2);
        assert!(serde_json::from_str::<Value>("{").is_err());
        dispatch_incoming(RpcDialect::Cdp, json!({"id":7,"error":{"code":-9,"message":"denied"}}), &pending, &events).await;
        assert!(matches!(rx.await.unwrap(), Err(JsonRpcWsError::Protocol { code: -9, .. })));
    }
}
