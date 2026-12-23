//! End-to-end tests for `--framework phaser` via direct localhost CDP WebSocket.

mod common;

use common::{FastHost, InProcessTransport, encode_solid_png_b64, run_cli};
use farsite_game_cli::adapter_registry_with_host;
use farsite_game_daemon::CoreProviders;
use farsite_game_testkit::GameSandbox;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

#[derive(Default)]
struct MockPhaserState {
    hero_x: f64,
    clicked_dom: bool,
    focused_dom: bool,
    dom_value: String,
    keys_received: Vec<String>,
    mouse_events: usize,
    typed_text: String,
    paused: bool,
}

fn start_mock_cdp(rt: &tokio::runtime::Runtime) -> (String, Arc<Mutex<MockPhaserState>>) {
    let st = Arc::new(Mutex::new(MockPhaserState { hero_x: 120.0, ..Default::default() }));
    let st_srv = Arc::clone(&st);
    let png_b64 = encode_solid_png_b64([40, 120, 200, 255]);
    let ws_url = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = Arc::clone(&st_srv);
                let png = png_b64.clone();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else { return };
                    let (mut tx, mut rx) = ws.split();
                    while let Some(Ok(Message::Text(txt))) = rx.next().await {
                        let req: Value = serde_json::from_str(&txt).unwrap_or_default();
                        let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        if method == "Runtime.enable" {
                            let evt = json!({
                                "method": "Runtime.consoleAPICalled",
                                "params": { "type": "log", "args": [{ "value": "Phaser v3.87.0 ready" }] }
                            });
                            let ex = json!({
                                "method": "Runtime.exceptionThrown",
                                "params": { "exceptionDetails": { "text": "Uncaught", "exception": { "description": "ReferenceError: badSprite" } } }
                            });
                            let _ = tx.send(Message::Text(evt.to_string().into())).await;
                            let _ = tx.send(Message::Text(ex.to_string().into())).await;
                        }
                        let result = match method {
                            "Runtime.evaluate" => {
                                let expr = req["params"]["expression"].as_str().unwrap_or("");
                                if expr.contains("children.list[0]") && expr.contains("250") {
                                    st.lock().unwrap().hero_x = 250.0;
                                    json!({ "result": { "value": true } })
                                } else if expr.contains("el.click()") {
                                    st.lock().unwrap().clicked_dom = true;
                                    json!({ "result": { "value": true } })
                                } else if expr.contains("el.focus()") {
                                    st.lock().unwrap().focused_dom = true;
                                    json!({ "result": { "value": true } })
                                } else if expr.contains("dispatchEvent(new Event('input'") {
                                    st.lock().unwrap().dom_value = expr.to_string();
                                    json!({ "result": { "value": true } })
                                } else if expr.contains("loop?.sleep") {
                                    st.lock().unwrap().paused = true;
                                    json!({ "result": { "value": true } })
                                } else if expr.contains("loop?.wake") {
                                    st.lock().unwrap().paused = false;
                                    json!({ "result": { "value": true } })
                                } else if expr.contains("g?.step?.") {
                                    json!({ "result": { "value": true } })
                                } else {
                                    let hx = st.lock().unwrap().hero_x;
                                    json!({
                                        "result": {
                                            "value": {
                                                "scene": "PlayScene", "version": "3.87.0", "renderer": "WebGL",
                                                "fps": 60.0, "paused": false, "viewport": [800, 600],
                                                "camera": { "name": "main", "x": 0.0, "y": 0.0, "zoom": 1.0, "w": 800, "h": 600 },
                                                "entities": [{
                                                    "id": 1, "name": "hero", "kind": "Sprite", "x": hx, "y": 240.0,
                                                    "sx": 1.0, "sy": 1.0, "active": true, "visible": true,
                                                    "rect": [104.0, 224.0, 32.0, 32.0],
                                                    "props": { "velocity": [50.0, 0.0], "texture": "knight" }
                                                }],
                                                "dom_ui": [{
                                                    "id": 10001, "role": "button", "name": "Play", "value": null,
                                                    "rect": [10.0, 10.0, 80.0, 30.0], "disabled": false
                                                }]
                                            }
                                        }
                                    })
                                }
                            }
                            "Page.captureScreenshot" => json!({ "data": png }),
                            "Input.dispatchKeyEvent" => {
                                if req["params"]["type"] == "keyDown"
                                    && let Some(k) = req["params"]["key"].as_str()
                                {
                                    st.lock().unwrap().keys_received.push(k.to_string());
                                }
                                json!({})
                            }
                            "Input.dispatchMouseEvent" => {
                                st.lock().unwrap().mouse_events += 1;
                                json!({})
                            }
                            "Input.insertText" => {
                                if let Some(t) = req["params"]["text"].as_str() {
                                    st.lock().unwrap().typed_text.push_str(t);
                                }
                                json!({})
                            }
                            _ => json!({}),
                        };
                        let resp = json!({ "id": id, "result": result });
                        let _ = tx.send(Message::Text(resp.to_string().into())).await;
                    }
                });
            }
        });
        format!("ws://{addr}/devtools/page/1")
    });
    (ws_url, st)
}

#[test]
fn phaser_cdp_e2e_covers_scene_dom_ui_set_shot_input_clock_and_diag() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (ws_url, st) = start_mock_cdp(&rt);
    let tx = InProcessTransport::new(
        CoreProviders::default(),
        adapter_registry_with_host(Arc::new(FastHost)),
        rt,
    );
    let sb = GameSandbox::new("phaser");

    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "ph-1", "--framework", "phaser", "--ui", "dom", "--language", "ts", "--json", "attach", &ws_url]).0,
        0
    );
    let (mc, mout) = run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "map"]);
    assert_eq!(mc, 0);
    let map_val: Value = serde_json::from_str(&mout).unwrap();
    assert_eq!(map_val["scene"], "PlayScene");
    let hero_ref = map_val["clusters"][0]["sample_ref"].as_str().unwrap().to_string();

    let (ic, iout) = run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "inspect", &hero_ref]);
    assert_eq!(ic, 0, "inspect failed: {iout}");
    assert!(iout.contains("velocity") && iout.contains("50.0"));

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "set", &hero_ref, "x=250"]).0, 0);
    assert_eq!(st.lock().unwrap().hero_x, 250.0);

    let (_, mout2) = run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "map"]);
    let ui_ref = serde_json::from_str::<Value>(&mout2).unwrap()["ui"][0]["ref"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "ui", "click", &ui_ref]).0, 0);
    assert!(st.lock().unwrap().clicked_dom);

    let shot = sb.file("phaser.png");
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "shot", "--out", shot.to_str().unwrap()]).0, 0);
    assert!(shot.is_file());

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "input", "key", "ArrowRight"]).0, 0);
    assert!(st.lock().unwrap().keys_received.contains(&"ArrowRight".to_string()));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "clock", "step", "3"]).0, 0);

    let (dc, dout) = run_cli(&tx, &["farsite-game", "--session", "ph-1", "--json", "diag"]);
    assert_eq!(dc, 0);
    let val = &serde_json::from_str::<Value>(&dout).unwrap()["value"];
    assert_eq!((val["framework"].as_str(), val["ui"].as_str()), (Some("phaser"), Some("dom")));
    assert_eq!(val["runtime_metadata"]["framework_version"], "3.87.0");
    assert!(val["logs"].as_array().unwrap().iter().any(|l| l["message"].as_str().unwrap_or("").contains("Phaser v3.87.0 ready")));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-1", "detach"]).0, 0);
}

#[test]
fn phaser_rejects_remote_cdp_hosts_and_disallowed_property_names() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (ws_url, _) = start_mock_cdp(&rt);
    let tx = InProcessTransport::new(
        CoreProviders::default(),
        adapter_registry_with_host(Arc::new(FastHost)),
        rt,
    );

    let (rc, rout) = run_cli(
        &tx,
        &["farsite-game", "--session", "ph-sec", "--framework", "phaser", "--ui", "dom", "--language", "js", "--json", "attach", "ws://192.168.1.9:9222/devtools/page/1"],
    );
    assert_ne!(rc, 0);
    assert!(rout.contains("non-loopback"));

    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "ph-sec", "--framework", "phaser", "--ui", "dom", "--language", "js", "--json", "attach", &ws_url]).0,
        0
    );
    let (_, mout) = run_cli(&tx, &["farsite-game", "--session", "ph-sec", "--json", "map"]);
    let hero_ref = serde_json::from_str::<Value>(&mout).unwrap()["clusters"][0]["sample_ref"].as_str().unwrap().to_string();
    let (sc, sout) = run_cli(&tx, &["farsite-game", "--session", "ph-sec", "--json", "set", &hero_ref, "__proto__=1"]);
    assert_ne!(sc, 0);
    assert!(sout.contains("unsupported Phaser property"), "got: {sout}");
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-sec", "detach"]).0, 0);
}

fn start_cdp_discovery_http(rt: &tokio::runtime::Runtime, ws_url: String) -> String {
    rt.block_on(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let ws = ws_url.clone();
                tokio::spawn(async move {
                    let mut b = [0u8; 1024];
                    let _ = s.read(&mut b).await;
                    let body = format!(r#"[{{"type":"page","webSocketDebuggerUrl":"{ws}"}}]"#);
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = s.write_all(resp.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}")
    })
}

#[test]
fn phaser_http_discovery_covers_dom_set_mouse_text_clock_and_exceptions() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (ws_url, st) = start_mock_cdp(&rt);
    let http_url = start_cdp_discovery_http(&rt, ws_url);
    let tx = InProcessTransport::new(
        CoreProviders::default(),
        adapter_registry_with_host(Arc::new(FastHost)),
        rt,
    );

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--framework", "phaser", "--ui", "dom", "--language", "ts", "--json", "attach", &http_url]).0, 0);
    let (_, mout) = run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "map"]);
    let ui_ref = serde_json::from_str::<Value>(&mout).unwrap()["ui"][0]["ref"].as_str().unwrap().to_string();

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "ui", "focus", &ui_ref]).0, 0);
    assert!(st.lock().unwrap().focused_dom);
    let (_, mout2) = run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "map"]);
    let ui_ref2 = serde_json::from_str::<Value>(&mout2).unwrap()["ui"][0]["ref"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "ui", "set", &ui_ref2, "Alice"]).0, 0);
    assert!(st.lock().unwrap().dom_value.contains("Alice"));

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "input", "click", "20", "30"]).0, 0);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "input", "move", "50", "60"]).0, 0);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "input", "type", "hello"]).0, 0);
    assert!(st.lock().unwrap().mouse_events >= 3 && st.lock().unwrap().typed_text == "hello");

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "clock", "pause"]).0, 0);
    assert!(st.lock().unwrap().paused);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "clock", "resume"]).0, 0);
    assert!(!st.lock().unwrap().paused);
    let (sc, sout) = run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "clock", "timescale", "0.5"]);
    assert_ne!(sc, 0);
    assert!(sout.contains("farsite-game sdk install --language typescript"));

    let (_, dout) = run_cli(&tx, &["farsite-game", "--session", "ph-http", "--json", "diag"]);
    assert!(dout.contains("ReferenceError: badSprite"));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "ph-http", "detach"]).0, 0);
}
