//! Fast, deterministic in-process mock CDP WebSocket server tests (<0.05s, no real Chrome).

use base64::Engine as _;
use farsite_cdp::CdpConnection;
use farsite_paint::{ActiveBackend, RenderedFrame, encode_png};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_mock_cdp_server() -> (String, Arc<Mutex<Vec<(String, Option<String>)>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let seen_bg = Arc::clone(&seen);

    let frame = RenderedFrame {
        width: 4,
        height: 4,
        rgba: vec![120u8; 4 * 4 * 4],
        backend: ActiveBackend::Cpu,
    };
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(encode_png(&frame).unwrap());

    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let mut ws = accept_async(stream).await.unwrap();
        while let Some(Ok(Message::Text(txt))) = ws.next().await {
            let req: Value = serde_json::from_str(&txt).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap_or("").to_string();
            let sid = req["sessionId"].as_str().map(ToString::to_string);
            seen_bg.lock().await.push((method.clone(), sid.clone()));

            let resp = match method.as_str() {
                "Browser.getVersion" => json!({
                    "id": id,
                    "result": { "product": "MockChrome/135.0", "protocolVersion": "1.3" }
                }),
                "Page.captureScreenshot" => json!({
                    "id": id,
                    "sessionId": sid,
                    "result": { "data": png_b64 }
                }),
                "Test.emitEvent" => {
                    let ev = json!({
                        "method": "Page.javascriptDialogOpening",
                        "sessionId": sid,
                        "params": { "message": "hello-from-cdp", "type": "alert" }
                    });
                    let _ = ws.send(Message::Text(ev.to_string().into())).await;
                    json!({ "id": id, "sessionId": sid, "result": {} })
                }
                "Test.fail" => json!({
                    "id": id,
                    "error": { "code": -32000, "message": "synthetic CDP failure" }
                }),
                _ => json!({ "id": id, "sessionId": sid, "result": {} }),
            };
            let _ = ws.send(Message::Text(resp.to_string().into())).await;
        }
    });

    (format!("ws://{addr}/devtools/browser/mock"), seen)
}

#[tokio::test]
async fn cdp_transport_routes_sessions_errors_and_events_without_chrome() {
    let (ws_url, seen) = spawn_mock_cdp_server().await;
    let cdp = CdpConnection::connect(&ws_url).await.unwrap();
    let mut events = cdp.subscribe();

    let ver = cdp
        .send(None, "Browser.getVersion", json!({}))
        .await
        .unwrap();
    assert_eq!(ver["product"], "MockChrome/135.0");

    let shot = cdp
        .send(Some("sess-42"), "Page.captureScreenshot", json!({}))
        .await
        .unwrap();
    assert!(!shot["data"].as_str().unwrap().is_empty());

    let _ = cdp
        .send(Some("sess-42"), "Test.emitEvent", json!({}))
        .await
        .unwrap();
    let ev = events.recv().await.unwrap();
    assert_eq!(ev.method, "Page.javascriptDialogOpening");
    assert_eq!(ev.session_id.as_deref(), Some("sess-42"));
    assert_eq!(ev.params["message"], "hello-from-cdp");

    let err = cdp.send(None, "Test.fail", json!({})).await.unwrap_err();
    assert!(err.to_string().contains("synthetic CDP failure"));

    let recorded = seen.lock().await;
    assert_eq!(recorded[1], ("Page.captureScreenshot".into(), Some("sess-42".into())));
}
