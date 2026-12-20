use farsite_bidi::{BidiConnection, BidiError, FirefoxTab};
#[cfg(feature = "live-firefox")]
use farsite_bidi::{FirefoxLaunchOptions, FirefoxProcess, find_firefox_binary};
use farsite_proto::HttpPolicy;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpListener;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_mock_bidi_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(&text).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap_or("");
            let resp = match method {
                "session.new" => json!({
                    "type": "success",
                    "id": id,
                    "result": { "sessionId": "ff-sess-1", "capabilities": { "browserName": "firefox" } }
                }),
                "session.status" => json!({
                    "type": "success",
                    "id": id,
                    "result": { "ready": true, "message": "ok" }
                }),
                "bad.method" => json!({
                    "type": "error",
                    "id": id,
                    "error": "unknown command",
                    "message": "method bad.method not found"
                }),
                _ => json!({ "type": "success", "id": id, "result": {} }),
            };
            let _ = ws.send(Message::Text(resp.to_string().into())).await;
            if method == "session.new" {
                let ev = json!({
                    "type": "event",
                    "method": "browsingContext.load",
                    "params": { "context": "ctx-1", "url": "https://example.test/" }
                });
                let _ = ws.send(Message::Text(ev.to_string().into())).await;
            }
        }
    });
    format!("ws://{addr}/session")
}

#[tokio::test]
async fn bidi_websocket_multiplexes_commands_errors_and_events() {
    let ws_url = spawn_mock_bidi_server().await;
    let bidi = BidiConnection::connect(&ws_url).await.unwrap();
    let mut events = bidi.subscribe();

    let sess = bidi.send("session.new", json!({})).await.unwrap();
    assert_eq!(sess["sessionId"], "ff-sess-1");

    let ev = events.recv().await.unwrap();
    assert_eq!(ev.method, "browsingContext.load");
    assert_eq!(ev.params["context"], "ctx-1");

    let err = bidi.send("bad.method", json!({})).await.unwrap_err();
    assert!(matches!(err, BidiError::Protocol { .. }));
}

#[tokio::test]
async fn bidi_context_retry_recovers_from_discarded_browsing_context() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        let mut attempts = 0usize;
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(&text).unwrap();
            let id = req["id"].as_u64().unwrap();
            attempts += 1;
            let resp = if attempts <= 2 {
                json!({
                    "type": "error",
                    "id": id,
                    "error": "no such frame",
                    "message": "DiscardedBrowsingContextError: BrowsingContext does no longer exist"
                })
            } else {
                json!({
                    "type": "success",
                    "id": id,
                    "result": { "type": "string", "value": "recovered" }
                })
            };
            let _ = ws.send(Message::Text(resp.to_string().into())).await;
        }
    });
    let bidi = BidiConnection::connect(&format!("ws://{addr}/session"))
        .await
        .unwrap();
    let res = bidi
        .send_context_retry("script.evaluate", json!({}))
        .await
        .unwrap();
    assert_eq!(res["value"], "recovered");
}

async fn spawn_discarded_context_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        let mut ctx_seq = 0u64;
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(&text).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap_or("");
            let resp = match method {
                "browser.createUserContext" => {
                    json!({ "type": "success", "id": id, "result": { "userContext": format!("uc-{ctx_seq}") } })
                }
                "browsingContext.create" => {
                    ctx_seq += 1;
                    json!({ "type": "success", "id": id, "result": { "context": format!("ctx-{ctx_seq}") } })
                }
                "browsingContext.navigate" if req["params"]["context"] == "ctx-1" => json!({
                    "type": "error",
                    "id": id,
                    "error": "no such frame",
                    "message": "DiscardedBrowsingContextError: BrowsingContext does no longer exist"
                }),
                "script.evaluate" => {
                    let expr = req["params"]["expression"].as_str().unwrap_or("");
                    let result = if expr.contains("__farsiteCollectSnapshot") {
                        let snap = json!({
                            "url": "https://example.test/",
                            "title": "Recovered",
                            "viewport": [1280, 720],
                            "nodes": [],
                            "dirty_ids": [],
                            "removed_refs": [],
                            "iframe_rects": []
                        });
                        json!({ "type": "success", "result": { "type": "string", "value": snap.to_string() } })
                    } else if expr.contains("__farsiteLastMutationAgeMs") {
                        json!({ "type": "success", "result": { "type": "number", "value": 100 } })
                    } else {
                        json!({ "type": "success", "result": { "type": "string", "value": "ok" } })
                    };
                    json!({ "type": "success", "id": id, "result": result })
                }
                _ => json!({ "type": "success", "id": id, "result": {} }),
            };
            let _ = ws.send(Message::Text(resp.to_string().into())).await;
        }
    });
    format!("ws://{addr}/session")
}

#[tokio::test]
async fn firefox_tab_open_recreates_context_when_initial_context_is_discarded() {
    let ws_url = spawn_discarded_context_server().await;
    let bidi = BidiConnection::connect(&ws_url).await.unwrap();
    let tab = FirefoxTab::open(
        bidi,
        1,
        "https://example.test/",
        (1280, 720),
        false,
        HttpPolicy::default(),
        Vec::new(),
        None,
    )
    .await
    .unwrap();
    assert_eq!(tab.context_id(), "ctx-2");
    assert_eq!(tab.title(), "Recovered");
}

#[cfg(feature = "live-firefox")]
#[tokio::test]
async fn live_firefox_bidi_launches_and_responds_to_session_status() {
    assert!(
        find_firefox_binary().is_some(),
        "live-firefox feature enabled but no Firefox binary found"
    );
    let ff = FirefoxProcess::launch(FirefoxLaunchOptions::default())
        .await
        .expect("launch real Firefox");
    let st = ff.bidi().send("session.status", json!({})).await;
    assert!(st.is_ok());
    ff.close().await;
}
