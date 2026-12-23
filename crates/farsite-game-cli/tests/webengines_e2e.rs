//! End-to-end tests for `--engine gamemaker`, `--engine rpgmaker`, and `--engine gdevelop`.

mod common;

use common::{FastHost, InProcessTransport, StubComp, encode_solid_png_b64, run_cli};
use farsite_game_cli::adapter_registry_with_host;
use farsite_game_daemon::{AdapterRegistry, CoreProviders};
use farsite_game_testkit::GameSandbox;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;

#[derive(Default)]
struct MockWebEngineState {
    last_eval: Vec<String>,
    keys: Vec<String>,
}

fn start_mock_web_cdp(
    rt: &tokio::runtime::Runtime,
    snapshot: Value,
) -> (String, Arc<Mutex<MockWebEngineState>>) {
    let st = Arc::new(Mutex::new(MockWebEngineState::default()));
    let st_srv = Arc::clone(&st);
    let png = encode_solid_png_b64([25, 160, 90, 255]);
    let ws = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let st = Arc::clone(&st_srv);
                let snap = snapshot.clone();
                let p = png.clone();
                tokio::spawn(async move {
                    let Ok(ws) = tokio_tungstenite::accept_async(stream).await else { return };
                    let (mut tx, mut rx) = ws.split();
                    while let Some(Ok(Message::Text(txt))) = rx.next().await {
                        let req: Value = serde_json::from_str(&txt).unwrap_or_default();
                        let id = req.get("id").and_then(Value::as_u64).unwrap_or(0);
                        let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                        let result = match method {
                            "Runtime.evaluate" => {
                                let expr = req["params"]["expression"].as_str().unwrap_or("");
                                if expr.contains("setValue(")
                                    || expr.contains("getInstanceByUid")
                                    || expr.contains("o.setX(")
                                    || expr.contains("rt.timeScale =")
                                    || expr.contains("setTimeScale?.(")
                                    || expr.contains("SceneManager?.stop")
                                {
                                    st.lock().unwrap().last_eval.push(expr.to_string());
                                    json!({ "result": { "value": true } })
                                } else {
                                    json!({ "result": { "value": snap } })
                                }
                            }
                            "Page.captureScreenshot" => json!({ "data": p }),
                            "Input.dispatchKeyEvent" => {
                                if req["params"]["type"] == "keyDown"
                                    && let Some(k) = req["params"]["key"].as_str()
                                {
                                    let code = req["params"]["code"].as_str().unwrap_or("");
                                    st.lock().unwrap().keys.push(format!("{k}:{code}"));
                                }
                                json!({})
                            }
                            _ => json!({}),
                        };
                        let _ = tx.send(Message::Text(json!({ "id": id, "result": result }).to_string().into())).await;
                    }
                });
            }
        });
        format!("ws://{addr}/devtools/page/1")
    });
    (ws, st)
}

fn engine_registry() -> AdapterRegistry {
    adapter_registry_with_host(Arc::new(FastHost))
}

#[test]
fn rpgmaker_cdp_e2e_covers_player_events_variables_switches_and_clock() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let snap = json!({
        "scene": "Scene_Map", "version": "1.8.0", "renderer": "WebGL", "viewport": [816, 624],
        "entities": [{ "id": 1, "name": "Player", "kind": "Game_Player", "x": 8.0, "y": 5.0, "props": { "map_id": 2 } }],
        "extras": { "gold": 500, "map_id": 2 }
    });
    let (ws, st) = start_mock_web_cdp(&rt, snap);
    let tx = InProcessTransport::new(CoreProviders::default(), engine_registry(), rt);

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "rm", "--engine", "rpgmaker", "--json", "attach", &ws]).0, 0);
    let (_, mout) = run_cli(&tx, &["farsite-game", "--session", "rm", "--json", "map"]);
    let pref = serde_json::from_str::<Value>(&mout).unwrap()["clusters"][0]["sample_ref"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "rm", "--json", "set", &pref, "var:5=99"]).0, 0);
    let (_, mout2) = run_cli(&tx, &["farsite-game", "--session", "rm", "--json", "map"]);
    let pref2 = serde_json::from_str::<Value>(&mout2).unwrap()["clusters"][0]["sample_ref"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "rm", "--json", "set", &pref2, "switch:2=true"]).0, 0);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "rm", "--json", "clock", "pause"]).0, 0);

    let evals = st.lock().unwrap().last_eval.join("\n");
    assert!(evals.contains("$gameVariables.setValue(5, 99)") && evals.contains("$gameSwitches.setValue(2, Boolean(true))"));
    let (_, dout) = run_cli(&tx, &["farsite-game", "--session", "rm", "--json", "diag"]);
    assert!(dout.contains("500") && dout.contains("1.8.0"));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "rm", "detach"]).0, 0);
}

#[test]
fn gdevelop_cdp_e2e_covers_instances_set_timescale_and_shot() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let sb = GameSandbox::new("webeng");
    let gd_snap = json!({ "scene": "MainScene", "renderer": "PixiJS", "viewport": [1280, 720], "entities": [{ "id": 9, "name": "Knight", "kind": "Sprite", "x": 30.0, "y": 40.0 }] });
    let (gd_ws, gd_st) = start_mock_web_cdp(&rt, gd_snap);
    let tx = InProcessTransport::new(CoreProviders::default(), engine_registry(), rt);

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gd", "--engine", "gdevelop", "--json", "attach", &gd_ws]).0, 0);
    let (_, mout) = run_cli(&tx, &["farsite-game", "--session", "gd", "--json", "map"]);
    let eref = serde_json::from_str::<Value>(&mout).unwrap()["clusters"][0]["sample_ref"].as_str().unwrap().to_string();
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gd", "--json", "set", &eref, "x=320"]).0, 0);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gd", "--json", "clock", "timescale", "0.5"]).0, 0);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gd", "--json", "input", "key", "Space"]).0, 0);
    let shot = sb.file("gd.png");
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gd", "--json", "shot", "--out", shot.to_str().unwrap()]).0, 0);
    assert!(shot.is_file());
    let evals = gd_st.lock().unwrap().last_eval.join("\n");
    assert!(evals.contains("o.setX(320)") && gd_st.lock().unwrap().keys.contains(&" :Space".to_string()));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gd", "detach"]).0, 0);
}

#[test]
fn gamemaker_native_e2e_covers_launch_gml_errors_shot_and_unsupported_hints() {
    let providers = CoreProviders { compositor: Some(Arc::new(StubComp::default())), ..CoreProviders::default() };
    let tx = InProcessTransport::with_providers(providers);
    let sb = GameSandbox::new("gm");
    let fifo = sb.file("hold.fifo");
    let script = format!(
        "mkfifo '{}'; echo 'FATAL ERROR in action number 1 of Step Event0'; echo 'at gml_Object_obj_player_Step_0 (line 14)'; read _ < '{}'",
        fifo.display(),
        fifo.display()
    );
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gm-1", "--engine", "gamemaker", "--json", "launch", "/bin/sh", "--", "-c", &script]).0, 0);

    let shot = sb.file("gm.png");
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gm-1", "--json", "shot", "--out", shot.to_str().unwrap()]).0, 0);
    assert!(shot.is_file());

    let mut saw_gml = false;
    for _ in 0..50_000 {
        let (_, dout) = run_cli(&tx, &["farsite-game", "--session", "gm-1", "--json", "diag"]);
        let val = serde_json::from_str::<Value>(&dout).unwrap()["value"].clone();
        if val["logs"].as_array().is_some_and(|ls| ls.iter().any(|l| l["level"] == "error" && l["message"].as_str().unwrap_or("").contains("gml_Object_obj_player"))) {
            saw_gml = true;
            break;
        }
        std::thread::yield_now();
    }
    assert!(saw_gml, "expected GML fatal error log in diag");
    let (pc, pout) = run_cli(&tx, &["farsite-game", "--session", "gm-1", "--json", "clock", "pause"]);
    assert_ne!(pc, 0);
    assert!(pout.contains("GameMaker") && pout.contains("farsite-game sdk install --language cpp"));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "gm-1", "detach"]).0, 0);
}
