#![allow(dead_code)]
use farsite_cdp::{CdpConnection, CdpError, ChromeStorageState, ChromeTab};
use farsite_net::MockRule;
use farsite_proto::HttpPolicy;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::{accept_async, tungstenite::Message};

pub struct MockCdp {
    cdp: CdpConnection,
    seen: Arc<Mutex<Vec<Value>>>,
    commands: mpsc::UnboundedReceiver<Value>,
}

impl MockCdp {
    pub async fn new(fail_method: Option<&'static str>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let recorded = seen.clone();
        let (tx, commands) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            let mut current_url = "https://example.test/".to_owned();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let req: Value = serde_json::from_str(&text).unwrap();
                recorded.lock().await.push(req.clone());
                let _ = tx.send(req.clone());
                if req["method"] == "Test.emit" {
                    for event in req["params"].as_array().unwrap() {
                        ws.send(Message::Text(event.to_string().into()))
                            .await
                            .unwrap();
                    }
                }
                if req["method"] == "Page.navigate" {
                    current_url = req["params"]["url"].as_str().unwrap().to_owned();
                }
                let mut response =
                    json!({ "id": req["id"], "result": mock_result(&req, &current_url) });
                if req["method"].as_str() == fail_method {
                    response = json!({ "id": req["id"], "error": {"code": -32000, "message": "mock failure"} });
                }
                ws.send(Message::Text(response.to_string().into()))
                    .await
                    .unwrap();
            }
        });
        let cdp = CdpConnection::connect(&format!("ws://{addr}/mock"))
            .await
            .unwrap();
        Self {
            cdp,
            seen,
            commands,
        }
    }

    pub async fn attach(
        &self,
        context: &str,
        policy: HttpPolicy,
        mocks: Vec<MockRule>,
    ) -> Result<ChromeTab, CdpError> {
        ChromeTab::attach_existing_target(
            self.cdp.clone(),
            1,
            context.into(),
            "target".into(),
            (800, 600),
            true,
            policy,
            mocks,
        )
        .await
    }

    pub async fn open(&self, storage: Option<&ChromeStorageState>) -> ChromeTab {
        ChromeTab::open(
            self.cdp.clone(),
            1,
            "https://example.test/",
            (800, 600),
            false,
            HttpPolicy::default(),
            vec![],
            storage,
        )
        .await
        .unwrap()
    }

    pub async fn calls(&self, method: &str) -> Vec<Value> {
        self.seen
            .lock()
            .await
            .iter()
            .filter(|req| req["method"] == method)
            .cloned()
            .collect()
    }

    pub async fn wait_for(&mut self, method: &str, session: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let req = self.commands.recv().await.unwrap();
                if req["method"] == method && req["sessionId"] == session {
                    return req;
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing {method} on {session}"))
    }

    pub async fn emit(&self, events: Vec<Value>) {
        self.cdp
            .send(None, "Test.emit", json!(events))
            .await
            .unwrap();
    }

    // A dialog command acknowledges that the watcher processed all preceding events.
    pub async fn emit_and_sync(&mut self, mut events: Vec<Value>) {
        events.push(event(
            "main",
            "Page.javascriptDialogOpening",
            json!({"message": "barrier"}),
        ));
        self.emit(events).await;
        self.wait_for("Page.handleJavaScriptDialog", "main").await;
    }
}

fn mock_result(req: &Value, current_url: &str) -> Value {
    match req["method"].as_str().unwrap() {
        "Target.createBrowserContext" => json!({ "browserContextId": "owned-context" }),
        "Target.createTarget" => json!({ "targetId": "target" }),
        "Target.attachToTarget" => json!({ "sessionId": "main" }),
        "Page.addScriptToEvaluateOnNewDocument" => {
            json!({ "identifier": format!("script-{}", req["id"]) })
        }
        "Page.navigate" => json!({ "frameId": "frame", "loaderId": "loader" }),
        "Network.getResponseBody" => {
            if req["params"]["requestId"] == "binary" {
                json!({"body": "AP+A", "base64Encoded": true})
            } else {
                json!({"body": "hello", "base64Encoded": false})
            }
        }
        "Network.setCookie" => json!({"success": false}),
        "Network.getCookies" => {
            json!({"cookies": [{"name":"synthetic", "value":"value", "httpOnly":true}]})
        }
        "Test.raw" => json!({"ok": req["params"]}),
        "Runtime.evaluate" => {
            let expression = req["params"]["expression"].as_str().unwrap();
            let value = if expression == "document.readyState" {
                "complete".into()
            } else if expression.starts_with("JSON.stringify({ready:")
                || expression.contains("__farsiteWaitQuiet")
            {
                json!({ "ready": true, "installed": true, "quiet": 100 }).to_string()
            } else if expression.contains("await globalThis.__farsiteStorageRestorePromise") {
                farsite_runtime::url_origin(current_url)
            } else if expression.contains("const out = { origin: location.origin") {
                json!({"origin": farsite_runtime::url_origin(current_url), "local_storage":{"key":"saved"}, "session_storage":{}, "indexed_db":[]}).to_string()
            } else if req["sessionId"] == "worker" {
                "worker-result".into()
            } else if expression == farsite_runtime::DIAGNOSTICS_EVAL_JS {
                json!({"console":[], "js_errors":[]}).to_string()
            } else {
                json!({ "url": current_url, "title": "Example", "viewport": [800, 600], "nodes": [] }).to_string()
            };
            json!({ "result": { "value": value } })
        }
        _ => json!({}),
    }
}

pub fn event(session: &str, method: &str, params: Value) -> Value {
    json!({ "sessionId": session, "method": method, "params": params })
}

pub fn request(request_id: &str) -> Value {
    event(
        "main",
        "Network.requestWillBeSent",
        json!({
            "requestId": request_id, "request": { "method": "GET", "url": "https://example.test/" }
        }),
    )
}
