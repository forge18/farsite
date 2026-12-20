#![allow(dead_code)]
use farsite_bidi::{BidiConnection, FirefoxStorageState, FirefoxTab};
use farsite_net::MockRule;
use farsite_proto::HttpPolicy;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::{Mutex, Notify};
use tokio_tungstenite::{accept_async, tungstenite::Message};

pub const URL: &str = "https://app.example.test/";
pub const VIEWPORT: (u32, u32) = (1280, 720);

pub struct MockBrowser {
    pub bidi: BidiConnection,
    pub calls: Arc<Mutex<Vec<Value>>>,
    changed: Arc<Notify>,
}

impl MockBrowser {
    pub async fn new(reject_intercept: bool) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let changed = Arc::new(Notify::new());
        let recorded = Arc::clone(&calls);
        let notify = Arc::clone(&changed);
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = ws.next().await {
                let req: Value = serde_json::from_str(&text).unwrap();
                let method = req["method"].as_str().unwrap();
                let id = req["id"].as_u64().unwrap();
                recorded.lock().await.push(req.clone());
                notify.notify_one();
                if method == "test.emitEvents" {
                    for event in req["params"]["events"].as_array().unwrap() {
                        ws.send(Message::Text(event.to_string().into()))
                            .await
                            .unwrap();
                    }
                }
                let response = if method == "network.addIntercept" && reject_intercept {
                    json!({ "id": id, "type": "error", "error": "unsupported operation", "message": "intercept rejected" })
                } else if method == "storage.setCookie" && req["params"]["cookie"]["name"] == "reject" {
                    json!({"id":id,"type":"error","error":"invalid argument","message":"cookie rejected"})
                } else if method == "browsingContext.setViewport"
                    && req["params"]["viewport"]["width"] == 0
                {
                    json!({ "id": id, "type": "error", "error": "invalid argument", "message": "invalid viewport" })
                } else {
                    json!({ "id": id, "type": "success", "result": mock_result(&req) })
                };
                if ws
                    .send(Message::Text(response.to_string().into()))
                    .await
                    .is_err()
                {
                    break;
                }
            }
        });
        let bidi = BidiConnection::connect(&format!("ws://{addr}/session"))
            .await
            .unwrap();
        Self {
            bidi,
            calls,
            changed,
        }
    }

    pub async fn open(
        &self,
        policy: HttpPolicy,
        mocks: Vec<MockRule>,
        storage: Option<&FirefoxStorageState>,
        scripts: &[String],
    ) -> FirefoxTab {
        FirefoxTab::open_with_options(
            self.bidi.clone(),
            1,
            URL,
            VIEWPORT,
            false,
            policy,
            mocks,
            storage,
            false,
            scripts,
            &[],
        )
        .await
        .unwrap()
    }

    pub async fn attach(&self, policy: HttpPolicy, mocks: Vec<MockRule>) -> FirefoxTab {
        FirefoxTab::attach_existing_context(
            self.bidi.clone(),
            2,
            "uc-1".into(),
            "popup".into(),
            VIEWPORT,
            false,
            policy,
            mocks,
        )
        .await
        .unwrap()
    }

    pub async fn params(&self, method: &str) -> Vec<Value> {
        self.calls
            .lock()
            .await
            .iter()
            .filter(|call| call["method"] == method)
            .map(|call| call["params"].clone())
            .collect()
    }

    pub async fn emit(&self, events: Vec<Value>) {
        self.bidi
            .send("test.emitEvents", json!({ "events": events }))
            .await
            .unwrap();
    }

    pub async fn wait_for_method(&self, method: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(params) = self.params(method).await.into_iter().next() {
                    return params;
                }
                self.changed.notified().await;
            }
        })
        .await
        .expect("watcher must handle event")
    }

    pub async fn wait_for_request_action(&self, method: &str, request: &str) -> Value {
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(params) = self
                    .params(method)
                    .await
                    .into_iter()
                    .find(|p| p["request"] == request)
                {
                    return params;
                }
                self.changed.notified().await;
            }
        })
        .await
        .expect("watcher must resolve the intercepted request")
    }
}

pub fn cookie() -> Value {
    json!({ "name": "sid", "value": { "type": "string", "value": "example" },
        "domain": "app.example.test", "path": "/", "httpOnly": true, "secure": true,
        "sameSite": "strict", "expiry": 2_000_000_000_u64 })
}

fn mock_result(req: &Value) -> Value {
    match req["method"].as_str().unwrap() {
        "browser.createUserContext" => json!({ "userContext": "uc-1" }),
        "browsingContext.create" => json!({ "context": "root" }),
        "network.addIntercept" if req["params"]["phases"] == json!(["responseStarted"]) => json!({"intercept":"intercept-response"}),
        "network.addIntercept" => json!({ "intercept": "intercept-1" }),
        "network.addDataCollector" => json!({"collector": req["params"]["dataTypes"][0]}),
        "network.getData" if req["params"]["request"] == "bin" => json!({"bytes":{"type":"base64","value":"AP8="}}),
        "network.getData" if req["params"]["request"] == "hit" => json!({"bytes":{"type":"string","value":"GetUser"}}),
        "network.getData" if req["params"]["request"] == "response" => json!({"bytes":{"type":"string","value":"{\"a\":1}"}}),
        "script.addPreloadScript" => json!({ "script": format!("script-{}", req["id"]) }),
        "storage.getCookies" => {
            let mut cookie = cookie();
            cookie["value"] = json!({"type":"base64","value":"ZXhhbXBsZQ=="});
            json!({"cookies":[cookie],"partitionKey":{"userContext":"uc-1"}})
        }
        "browsingContext.getTree" => json!({ "contexts": [] }),
        "script.evaluate" => {
            let expr = req["params"]["expression"].as_str().unwrap();
            let value = if expr.contains("__farsiteCollectSnapshot") {
                json!({ "url": URL, "title": "Mock", "viewport": VIEWPORT, "nodes": [], "dirty_ids": [], "removed_refs": [], "iframe_rects": [] }).to_string()
            } else if expr.contains("__farsiteLastMutationAgeMs") {
                return json!({ "type": "success", "result": { "type": "number", "value": 100 } });
            } else if expr.contains("sessionStorage.getItem(") && expr.contains("=== 'done'") {
                return json!({"type":"success","result":{"type":"boolean","value":true}});
            } else if expr == "window.location.origin" {
                "https://app.example.test".to_owned()
            } else if expr.contains("localStorage") {
                json!({ "origin": "https://app.example.test", "local_storage": {}, "session_storage": {}, "indexed_db": [] })
                    .to_string()
            } else {
                "ok".to_owned()
            };
            json!({ "type": "success", "result": { "type": "string", "value": value } })
        }
        _ => json!({}),
    }
}

pub fn read_only() -> HttpPolicy {
    HttpPolicy {
        read_only_http: true,
        ..Default::default()
    }
}

pub fn request(context: &str, id: &str, method: &str, url: &str) -> Value {
    json!({ "type": "event", "method": "network.beforeRequestSent", "params": {
        "context": context, "isBlocked": true,
        "request": { "request": id, "method": method, "url": url, "headers": [] }
    } })
}

pub fn frame_created(context: &str, parent: &str) -> Value {
    json!({ "type": "event", "method": "browsingContext.contextCreated", "params": {
        "context": context, "parent": parent
    } })
}
