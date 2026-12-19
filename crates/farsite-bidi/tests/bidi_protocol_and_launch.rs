use farsite_bidi::{BidiConnection, BidiError};
#[cfg(feature = "live-firefox")]
use farsite_bidi::{FirefoxLaunchOptions, FirefoxProcess, find_firefox_binary};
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
