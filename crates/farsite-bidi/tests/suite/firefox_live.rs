use base64::Engine as _;
use farsite_bidi::{BidiConnection, FirefoxTab};
use farsite_net::MockRule;
use farsite_paint::{RenderedFrame, encode_png};
use farsite_proto::{ActionOp, DialogAction, EmulateConfig, HttpPolicy};
use farsite_semantic::SemanticOptions;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;

async fn spawn_full_parity_bidi_server()
-> (String, Arc<Mutex<Vec<String>>>, Arc<tokio::sync::Notify>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::<String>::new()));
    let rec_bg = Arc::clone(&recorded);
    let watcher_done = Arc::new(tokio::sync::Notify::new());
    let done_bg = Arc::clone(&watcher_done);

    let tiny_frame = RenderedFrame {
        width: 8,
        height: 8,
        rgba: vec![200u8; 8 * 8 * 4],
    };
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(encode_png(&tiny_frame).unwrap());
    let pdf_b64 = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.7\n%%EOF\n");

    tokio::spawn(async move {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let Ok(mut ws) = accept_async(stream).await else {
            return;
        };
        let mut uc_seq = 1u64;
        while let Some(Ok(Message::Text(text))) = ws.next().await {
            let req: Value = serde_json::from_str(&text).unwrap();
            let id = req["id"].as_u64().unwrap();
            let method = req["method"].as_str().unwrap_or("").to_string();
            rec_bg.lock().await.push(method.clone());

            let result = match method.as_str() {
                "browser.createUserContext" => {
                    uc_seq += 1;
                    json!({ "userContext": format!("uc-{uc_seq}") })
                }
                "browsingContext.create" => json!({ "context": format!("ctx-{uc_seq}") }),
                "network.addIntercept" => json!({ "intercept": "int-1" }),
                "script.addPreloadScript" => json!({ "script": format!("script-{id}") }),
                "browsingContext.captureScreenshot" => json!({ "data": png_b64 }),
                "browsingContext.print" => json!({ "data": pdf_b64 }),
                "storage.getCookies" => json!({ "cookies": [{ "name": "sid", "value": { "type": "string", "value": "ff-99" } }] }),
                "browsingContext.getTree" => json!({ "contexts": [] }),
                "script.evaluate" => {
                    let expr = req["params"]["expression"].as_str().unwrap_or("");
                    if expr.contains("__farsiteCollectSnapshot") {
                        let snap = json!({
                            "url": "https://app.example.test/form",
                            "title": "Firefox Parity",
                            "viewport": [1280, 720],
                            "nodes": [
                                { "id": 1, "parent_id": null, "frame_id": 0, "tag": "main", "role": "main", "name": null, "value": null, "attrs": [], "text": "Form", "states": [], "rect": { "x": 0.0, "y": 0.0, "width": 1280.0, "height": 720.0 }, "occluded_by": null, "listeners": [], "opacity": 1.0, "offscreen": false, "untrusted_content": false },
                                { "id": 2, "parent_id": 1, "frame_id": 0, "tag": "button", "role": "button", "name": "Submit", "value": null, "attrs": [], "text": "Submit", "states": [], "rect": { "x": 20.0, "y": 30.0, "width": 100.0, "height": 40.0 }, "occluded_by": null, "listeners": ["click"], "opacity": 1.0, "offscreen": false, "untrusted_content": false }
                            ],
                            "dirty_ids": [],
                            "removed_refs": [],
                            "iframe_rects": []
                        });
                        json!({ "type": "success", "result": { "type": "string", "value": snap.to_string() } })
                    } else if expr.contains("__farsiteLocate")
                        || expr.contains("__farsitePrepareAction")
                    {
                        let loc = json!({ "ok": true, "x": 70.0, "y": 50.0, "left": 20.0, "top": 30.0, "width": 100.0, "height": 40.0 });
                        json!({ "type": "success", "result": { "type": "string", "value": loc.to_string() } })
                    } else if expr.contains("__farsiteLastMutationAgeMs") {
                        json!({ "type": "success", "result": { "type": "number", "value": 100 } })
                    } else if expr.contains("sessionStorage.getItem(") && expr.contains("=== 'done'") {
                        json!({"type":"success","result":{"type":"boolean","value":true}})
                    } else if expr == "window.location.origin" {
                        json!({"type": "success", "result": {"type": "string", "value": "https://app.example.test"}})
                    } else if expr.contains("localStorage") {
                        let st = json!({ "origin": "https://app.example.test", "local_storage": { "theme": "dark" }, "session_storage": {}, "indexed_db": [] });
                        json!({ "type": "success", "result": { "type": "string", "value": st.to_string() } })
                    } else {
                        json!({ "type": "success", "result": { "type": "string", "value": "ok" } })
                    }
                }
                _ => json!({}),
            };

            let _ = ws
                .send(Message::Text(
                    json!({ "type": "success", "id": id, "result": result }).to_string().into(),
                ))
                .await;

            // Emit a blocked POST request + a native prompt event after addIntercept to test live handlers!
            if method == "network.addIntercept" {
                let blocked_post = json!({
                    "type": "event",
                    "method": "network.beforeRequestSent",
                    "params": {
                        "context": format!("ctx-{uc_seq}"),
                        "isBlocked": true,
                        "request": { "request": "req-post-1", "method": "POST", "url": "https://app.example.test/api/delete", "headers": [] }
                    }
                });
                let mocked_get = json!({
                    "type": "event",
                    "method": "network.beforeRequestSent",
                    "params": {
                        "context": format!("ctx-{uc_seq}"),
                        "isBlocked": true,
                        "request": { "request": "req-get-1", "method": "GET", "url": "https://app.example.test/api/mock", "headers": [] }
                    }
                });
                let prompt_ev = json!({
                    "type": "event",
                    "method": "browsingContext.userPromptOpened",
                    "params": { "context": format!("ctx-{uc_seq}"), "message": "Confirm?", "type": "confirm" }
                });
                let _ = ws.send(Message::Text(blocked_post.to_string().into())).await;
                let _ = ws.send(Message::Text(mocked_get.to_string().into())).await;
                let _ = ws.send(Message::Text(prompt_ev.to_string().into())).await;
            }
            if method == "network.failRequest" {
                let ev = json!({
                    "type": "event",
                    "method": "network.fetchError",
                    "params": {
                        "context": format!("ctx-{uc_seq}"),
                        "request": { "request": req["params"]["request"].as_str().unwrap_or("") }
                    }
                });
                let _ = ws.send(Message::Text(ev.to_string().into())).await;
            }
            if method == "browsingContext.handleUserPrompt" {
                done_bg.notify_one();
            }
            if method == "network.provideResponse" {
                let ev = json!({
                    "type": "event",
                    "method": "network.responseCompleted",
                    "params": {
                        "context": format!("ctx-{uc_seq}"),
                        "request": { "request": req["params"]["request"].as_str().unwrap_or("") },
                        "response": { "status": 200, "protocol": "h2", "mimeType": "application/json", "headers": [] }
                    }
                });
                let _ = ws.send(Message::Text(ev.to_string().into())).await;
            }
        }
    });

    (format!("ws://{addr}/session"), recorded, watcher_done)
}

async fn open_full_parity_tab() -> (
    BidiConnection,
    FirefoxTab,
    Arc<Mutex<Vec<String>>>,
    Arc<tokio::sync::Notify>,
) {
    let (ws_url, recorded, watcher_done) = spawn_full_parity_bidi_server().await;
    let bidi = BidiConnection::connect(&ws_url).await.unwrap();
    let tab = FirefoxTab::open(
        bidi.clone(),
        1,
        "https://app.example.test/form",
        (1280, 720),
        false,
        HttpPolicy {
            read_only_http: true,
            ..Default::default()
        },
        vec![MockRule::new(
            "/api/mock",
            200,
            "application/json",
            b"{\"ok\":true}".to_vec(),
        )],
        None,
    )
    .await
    .unwrap();
    (bidi, tab, recorded, watcher_done)
}

#[tokio::test]
async fn firefox_tab_handles_bidi_intercepts_dialogs_and_actions() {
    let (_, mut tab, recorded, watcher_done) = open_full_parity_tab().await;
    tab.set_dialog_policy(DialogAction::Accept, Some("yes".into()))
        .await;

    // Await deterministic notification once watcher handles intercepted prompt
    let _ = tokio::time::timeout(Duration::from_secs(2), watcher_done.notified()).await;

    // Trusted click + touch swipe + emulation + screenshot + PDF + checkpoint fork
    let btn_ref = tab.graph().regions()[0].nodes[0].r#ref;
    let _ = tab
        .act(
            btn_ref,
            &ActionOp::Click {
                modifiers: vec![],
                force: false,
                trial: false,
                button: None,
                click_count: None,
            },
            Duration::from_secs(2),
            SemanticOptions::default(),
        )
        .await
        .unwrap();
    tab.close().await;

    let calls = recorded.lock().await;
    assert!(calls.contains(&"network.failRequest".to_string()));
    assert!(calls.contains(&"network.provideResponse".to_string()));
    assert!(calls.contains(&"browsingContext.handleUserPrompt".to_string()));
    assert!(calls.contains(&"input.performActions".to_string()));
}

#[tokio::test]
async fn firefox_tab_emulates_captures_prints_and_forks_checkpoint() {
    let (bidi, mut tab, recorded, _) = open_full_parity_tab().await;
    tab.emulate(&EmulateConfig {
        viewport: Some((800, 600)),
        landscape: Some(true),
        locale: Some("en-US".into()),
        ..Default::default()
    })
    .await
    .unwrap();

    let frame = tab.capture_frame(false, None).await.unwrap();
    assert_eq!(frame.width, 8);
    let pdf = tab.print_pdf().await.unwrap();
    assert!(pdf.starts_with(b"%PDF-"));

    let cp = tab.capture_checkpoint("ff-cp".into()).await.unwrap();
    assert_eq!(cp.storage.cookies.len(), 1);
    assert_eq!(cp.storage.local_storage.get("theme").map(String::as_str), Some("dark"));

    let fork = FirefoxTab::fork_from_checkpoint(bidi, 2, &cp, HttpPolicy::default(), Vec::new())
        .await
        .unwrap();
    fork.close().await;
    tab.close().await;

    let calls = recorded.lock().await;
    assert!(calls.contains(&"browsingContext.print".to_string()));
    assert!(calls.contains(&"storage.setCookie".to_string()));
}
