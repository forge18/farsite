//! End-to-end tests for `--framework bevy` (native BRP JSON-RPC + stock fallback).

mod common;

use common::{FastHost, InProcessTransport, StubComp, run_cli};
use farsite_game_adapter::SdkOverlayAdapter;
use farsite_game_bevy::BevyAdapter;
use farsite_game_cli::adapter_registry_with_host;
use farsite_game_daemon::{AdapterRegistry, CoreProviders};
use farsite_game_testkit::GameSandbox;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn start_mock_brp(rt: &tokio::runtime::Runtime) -> (String, Arc<Mutex<i64>>) {
    let health = Arc::new(Mutex::new(100i64));
    let health_srv = Arc::clone(&health);
    let addr = rt.block_on(async move {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let h = Arc::clone(&health_srv);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let sep = loop {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 { return; }
                        raw.extend_from_slice(&tmp[..n]);
                        if let Some(p) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break p;
                        }
                    };
                    let hdr = std::str::from_utf8(&raw[..sep]).unwrap_or("");
                    let cl: usize = hdr
                        .lines()
                        .find_map(|l| l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")).and_then(|(_, v)| v.trim().parse().ok()))
                        .unwrap_or(0);
                    while raw.len() < sep + 4 + cl {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 { break; }
                        raw.extend_from_slice(&tmp[..n]);
                    }
                    let req: Value = serde_json::from_slice(&raw[sep + 4..]).unwrap_or_default();
                    let id = req.get("id").cloned().unwrap_or(json!(1));
                    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
                    let result = match method {
                        "bevy/query" => json!([
                            {
                                "entity": 10,
                                "components": {
                                    "bevy_ecs::name::Name": "Player",
                                    "bevy_transform::components::transform::Transform": {
                                        "translation": [4.0, 2.0, -1.0],
                                        "rotation": [0.0, 0.0, 0.0, 1.0],
                                        "scale": [1.0, 1.0, 1.0]
                                    }
                                }
                            },
                            {
                                "entity": 11,
                                "components": {
                                    "bevy_ecs::name::Name": "MainCam",
                                    "bevy_render::camera::camera::Camera": { "is_active": true },
                                    "bevy_transform::components::transform::Transform": {
                                        "translation": [0.0, 6.0, 10.0],
                                        "rotation": [0.0, 0.0, 0.0, 1.0],
                                        "scale": [1.0, 1.0, 1.0]
                                    }
                                }
                            }
                        ]),
                        "bevy/list" => json!(["bevy_ecs::name::Name", "my_game::Health"]),
                        "bevy/get" => json!({ "components": { "bevy_ecs::name::Name": "Player", "my_game::Health": *h.lock().unwrap() } }),
                        "bevy/insert" => {
                            if let Some(v) = req["params"]["components"]["my_game::Health"].as_i64() {
                                *h.lock().unwrap() = v;
                            }
                            json!(null)
                        }
                        _ => json!(null),
                    };
                    let body = serde_json::to_vec(&json!({ "jsonrpc": "2.0", "id": id, "result": result })).unwrap();
                    let resp = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
                });
            }
        });
        format!("http://{addr}")
    });
    (addr, health)
}

#[test]
fn bevy_brp_e2e_covers_attach_map_find_inspect_set_and_diag() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (brp_url, health) = start_mock_brp(&rt);
    let tx = InProcessTransport::new(
        CoreProviders::default(),
        adapter_registry_with_host(Arc::new(FastHost)),
        rt,
    );

    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "bv-brp", "--framework", "bevy", "--ui", "bevy-ui", "--language", "rust", "--json", "attach", &brp_url]).0,
        0
    );
    let (mc, mout) = run_cli(&tx, &["farsite-game", "--session", "bv-brp", "--json", "map"]);
    assert_eq!(mc, 0);
    assert!(mout.contains("BevyWorld") && mout.contains(":e10"));

    let (fc, fout) = run_cli(&tx, &["farsite-game", "--session", "bv-brp", "--json", "find", "Player"]);
    assert_eq!(fc, 0);
    let player_ref = serde_json::from_str::<Value>(&fout).unwrap()["value"]["hits"][0]["ref"]
        .as_str()
        .unwrap()
        .to_string();

    let (ic, iout) = run_cli(&tx, &["farsite-game", "--session", "bv-brp", "--json", "inspect", &player_ref]);
    assert_eq!(ic, 0, "inspect failed: {iout}");
    assert!(iout.contains("100"));

    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "bv-brp", "--json", "set", &player_ref, "my_game::Health=75"]).0,
        0
    );
    assert_eq!(*health.lock().unwrap(), 75);

    let (dc, dout) = run_cli(&tx, &["farsite-game", "--session", "bv-brp", "--json", "diag"]);
    assert_eq!(dc, 0);
    let val = &serde_json::from_str::<Value>(&dout).unwrap()["value"];
    assert_eq!((val["framework"].as_str(), val["ui"].as_str()), (Some("bevy"), Some("bevy-ui")));
    assert_eq!(val["runtime_metadata"]["brp_connected"], json!(true));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-brp", "detach"]).0, 0);
}

#[test]
fn bevy_stock_fallback_without_brp_parses_tracing_logs_and_captures_frames() {
    let providers = CoreProviders {
        compositor: Some(Arc::new(StubComp::default())),
        ..CoreProviders::default()
    };
    let tx = InProcessTransport::with_providers(providers);
    let sb = GameSandbox::new("bvstk");
    let fifo = sb.file("hold.fifo");
    let script = format!(
        "mkfifo '{}'; echo \"INFO bevy_render::renderer: AdapterInfo {{ name: \\\"Apple M3\\\", backend: Metal }} bt=$RUST_BACKTRACE\"; read _ < '{}'",
        fifo.display(),
        fifo.display()
    );
    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "bv-stk", "--framework", "bevy", "--ui", "egui", "--language", "rust", "--json", "launch", "/bin/sh", "--", "-c", &script]).0,
        0
    );
    let shot = sb.file("bevy.png");
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-stk", "--json", "shot", "--out", shot.to_str().unwrap()]).0, 0);
    assert!(shot.is_file());

    let mut renderer = None;
    for _ in 0..50_000 {
        let (_, dout) = run_cli(&tx, &["farsite-game", "--session", "bv-stk", "--json", "diag"]);
        let val = serde_json::from_str::<Value>(&dout).unwrap()["value"].clone();
        if val["runtime_metadata"]["renderer"].as_str() == Some("Apple M3") {
            renderer = Some(val);
            break;
        }
        std::thread::yield_now();
    }
    let val = renderer.expect("Bevy renderer metadata parsed");
    assert!(val["logs"].as_array().unwrap().iter().any(|l| l["message"].as_str().unwrap_or("").contains("bt=1")));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-stk", "detach"]).0, 0);
}

#[test]
fn bevy_auto_probes_brp_after_pid_attach_supports_brp_scheme_and_rejects_remote() {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let (brp_url, _) = start_mock_brp(&rt);
    let probe_url = brp_url.clone();
    let registry = AdapterRegistry::new().with_framework_factory(move |spec| {
        let bevy = BevyAdapter::with_host(spec, Arc::new(FastHost)).with_brp_probe_url(Some(probe_url.clone()));
        Box::new(SdkOverlayAdapter::new(Box::new(bevy)))
    });
    let tx = InProcessTransport::new(CoreProviders::default(), registry, rt);

    let (rc, rout) = run_cli(&tx, &["farsite-game", "--session", "bv-rem", "--framework", "bevy", "--ui", "bevy-ui", "--language", "rust", "--json", "attach", "http://192.168.1.9:15702"]);
    assert_ne!(rc, 0);
    assert!(rout.contains("non-loopback"));

    let brp_scheme = brp_url.replacen("http://", "brp://", 1);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-s", "--framework", "bevy", "--ui", "bevy-ui", "--language", "rust", "--json", "attach", &brp_scheme]).0, 0);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-s", "detach"]).0, 0);

    let pid_arg = format!("pid:{}", std::process::id());
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-pid", "--framework", "bevy", "--ui", "bevy-ui", "--language", "rust", "--json", "attach", &pid_arg]).0, 0);
    let (mc, mout) = run_cli(&tx, &["farsite-game", "--session", "bv-pid", "--json", "map"]);
    assert_eq!(mc, 0);
    assert!(mout.contains(":e10"), "expected BRP entity after pid auto-probe: {mout}");
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-pid", "detach"]).0, 0);
}

#[test]
fn bevy_stock_auto_composes_same_pid_rust_sdk() {
    let mut world = farsite_game_sdk::SdkWorldState::new("Bevy SDK", "Arena");
    world.entities.push(farsite_game_proto::WorldEntity {
        id: 7, parent_id: None, name: "Bot".into(), kind: "Actor".into(), path: "/Bot".into(),
        tags: vec![], components: vec![], active: true, transform: Default::default(),
        screen_rect: None, in_frustum: true, distance_to_camera: Some(4.0), properties: Default::default(),
    });
    let sdk = farsite_game_sdk::SdkServer::start("127.0.0.1:0", world).unwrap();
    let port: u16 = sdk.endpoint().rsplit(':').next().unwrap().parse().unwrap();
    let my_pid = std::process::id();
    let registry = AdapterRegistry::new().with_framework_factory(move |spec| {
        Box::new(
            SdkOverlayAdapter::new(Box::new(BevyAdapter::with_host(spec, Arc::new(FastHost))))
                .with_probe_config(Some(port), std::time::Duration::ZERO, move |_| Some(my_pid)),
        )
    });
    let tx = InProcessTransport::new(
        CoreProviders::default(),
        registry,
        tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap(),
    );
    let pid_arg = format!("pid:{my_pid}");
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-sdk", "--framework", "bevy", "--ui", "egui", "--language", "rust", "--json", "attach", &pid_arg]).0, 0);
    let (mc, mout) = run_cli(&tx, &["farsite-game", "--session", "bv-sdk", "--json", "map"]);
    assert_eq!(mc, 0);
    assert!(mout.contains("Arena") && mout.contains(":e7"));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-sdk", "--json", "clock", "step", "2"]).0, 0);
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "bv-sdk", "detach"]).0, 0);
    drop(sdk);
}
