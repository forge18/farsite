//! End-to-end `farsite-game` CLI + daemon tests against a mock Unreal Engine 5
//! `RemoteControl` HTTP server + `MessageBus` UDP telemetry + Core Accessibility fallback.

use clap::Parser;
use farsite_core::image_ops::encode_png;
use farsite_game_cli::{GameCli, GameSocketTransport, run_with_transport};
use farsite_game_daemon::{AdapterRegistry, CoreProviders, GameDaemonServer, GameDaemonState};
use farsite_game_platform::AccessibilityProvider;
use farsite_game_proto::{DiagnosticCode, GameDiagnostic, GameEngineKind, UiActionOp, UiNode};
use farsite_game_testkit::{GameSandbox, solid_frame};
use farsite_game_unreal::UnrealAdapter;
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, UdpSocket};

struct FailingA11y;
impl AccessibilityProvider for FailingA11y {
    fn read_ui_tree(&self, _pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
        Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: "accessibility permission denied in test".into(),
            target: None,
        })
    }
    fn invoke_ui_action(&self, _pid: u32, _ui_id: u64, _op: &UiActionOp) -> Result<(), GameDiagnostic> {
        Err(GameDiagnostic {
            code: DiagnosticCode::Unsupported,
            message: "denied".into(),
            target: None,
        })
    }
}

struct MockUeState {
    hp: i64,
    console_cmds: Vec<String>,
    calls: Vec<String>,
    shot_dir: PathBuf,
}

async fn start_mock_unreal_rc(shot_dir: PathBuf) -> (String, Arc<Mutex<MockUeState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let shared = Arc::new(Mutex::new(MockUeState {
        hp: 100,
        console_cmds: Vec::new(),
        calls: Vec::new(),
        shot_dir,
    }));
    let bg = Arc::clone(&shared);

    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let st = Arc::clone(&bg);
            tokio::spawn(async move {
                let mut buf = vec![0u8; 16384];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                let path = raw.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/");
                let body_str = raw.split("\r\n\r\n").nth(1).unwrap_or("");
                let body: Value = serde_json::from_str(body_str).unwrap_or(Value::Null);
                let resp_json = handle_mock_ue_request(path, &body, &st);
                let resp_bytes = serde_json::to_vec(&resp_json).unwrap();
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    resp_bytes.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(&resp_bytes).await;
            });
        }
    });
    (format!("http://{addr}"), shared)
}

fn handle_mock_ue_request(path: &str, body: &Value, state: &Arc<Mutex<MockUeState>>) -> Value {
    let mut st = state.lock().unwrap();
    let hero_path = "/Game/Maps/Citadel.Citadel:PersistentLevel.BP_Hero_C_0";
    match path {
        "/remote/info" => json!({
            "EngineVersion": "5.4.2-33123+UE5",
            "ProjectName": "Citadel",
            "PID": 7777,
            "ScreenshotDir": st.shot_dir.to_string_lossy(),
        }),
        "/remote/batch" => json!({
            "Responses": [{
                "RequestId": 1,
                "ResponseCode": 200,
                "ResponseBody": {
                    "level": "Citadel",
                    "actors": [{
                        "path": hero_path,
                        "name": "BP_Hero",
                        "class": "ACharacter",
                        "location": [10.0, 20.0, 0.0],
                        "properties": { "Health": st.hp }
                    }],
                    "camera": { "name": "MainCam", "location": [0.0, 0.0, 5.0], "fov": 90.0 }
                }
            }]
        }),
        "/remote/object/property" => {
            if body.get("access").and_then(Value::as_str) == Some("WRITE_ACCESS")
                && let Some(v) = body.pointer("/propertyValue/Health").and_then(Value::as_i64)
            {
                st.hp = v;
            }
            json!({ "Health": st.hp })
        }
        "/remote/object/call" => {
            let fname = body.get("functionName").and_then(Value::as_str).unwrap_or("");
            st.calls.push(fname.to_string());
            if fname == "ExecuteConsoleCommand" {
                let cmd = body.pointer("/parameters/Command").and_then(Value::as_str).unwrap_or("");
                st.console_cmds.push(cmd.to_string());
                if let Some(name) = cmd.split("filename=").nth(1) {
                    let png = encode_png(&solid_frame(64, 64, [10, 120, 240, 255])).unwrap();
                    let _ = std::fs::write(st.shot_dir.join(name), png);
                }
            }
            json!({ "ReturnValue": "ok", "Called": fname })
        }
        _ => json!({ "ok": true }),
    }
}

fn run_cmd(transport: &GameSocketTransport, args: &[&str]) -> (i32, String) {
    let mut argv = vec!["farsite-game"];
    argv.extend_from_slice(args);
    let cli = GameCli::try_parse_from(argv).unwrap();
    let outcome = run_with_transport(&cli, transport).unwrap();
    (outcome.exit_code, outcome.output)
}

#[tokio::test]
async fn unreal_e2e_covers_auto_infer_uproperty_call_buffers_input_and_nonfatal_a11y() {
    let sandbox = GameSandbox::new("ue5");
    let sock = sandbox.socket("u.sock");
    let shot_dir = sandbox.dir("shots");
    let (endpoint, ue_state) = start_mock_unreal_rc(shot_dir).await;

    let registry = AdapterRegistry::new().register(GameEngineKind::Unreal, || Box::new(UnrealAdapter::new()));
    let providers = CoreProviders {
        accessibility: Some(Arc::new(FailingA11y)),
        audio: None,
        os_input: None,
        compositor: None,
        telemetry: None,
    };
    let state = Arc::new(GameDaemonState::with_registry(providers, registry));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        // `--engine auto` infers Unreal from http://... endpoint and survives denied a11y!
        let (c, map_out) = run_cmd(&tx, &["attach", &endpoint]);
        assert_eq!(c, 0);
        assert!(map_out.contains("scene: Citadel"));

        let (c, find_out) = run_cmd(&tx, &["--json", "find", "BP_Hero", "--world"]);
        assert_eq!(c, 0);
        let parsed: Value = serde_json::from_str(&find_out).unwrap();
        let hero_ref = parsed["value"]["hits"][0]["ref"].as_str().unwrap().to_string();

        assert_eq!(run_cmd(&tx, &["set", &hero_ref, "Health=42"]).0, 0);
        assert_eq!(run_cmd(&tx, &["call", &hero_ref, "TriggerAbility", r#"{"Slot":1}"#]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "key", "W"]).0, 0);
        assert_eq!(run_cmd(&tx, &["console", "stat fps"]).0, 0);
        assert_eq!(run_cmd(&tx, &["scene", "load", "ArenaMap"]).0, 0);
        assert_eq!(run_cmd(&tx, &["debug-draw", "wireframe"]).0, 0);
        let (c, buf_out) = run_cmd(&tx, &["--json", "buffers", "depth", "basecolor"]);
        assert_eq!(c, 0);
        assert!(buf_out.contains("\"count\": 2"));
        let (c, diag_out) = run_cmd(&tx, &["--json", "diag"]);
        assert_eq!(c, 0);
        assert!(diag_out.contains("accessibility permission denied"));
    })
    .await
    .unwrap();

    let st = ue_state.lock().unwrap();
    assert_eq!(st.hp, 42);
    assert!(st.calls.iter().any(|c| c == "TriggerAbility"));
    assert!(st.console_cmds.iter().any(|c| c == "Input.+key W"));
    assert!(st.console_cmds.iter().any(|c| c == "viewmode wireframe"));
}

#[tokio::test]
async fn unreal_message_bus_udp_receiver_ingests_perf_and_error_logs() {
    let mut adapter = UnrealAdapter::new();
    let addr = adapter.bind_message_bus("127.0.0.1:0").await.unwrap();
    let sender = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let pkt = br#"{"fps":59.5,"vram_mb":512.0,"level":"error","message":"Null Pawn"}"#;
    sender.send_to(pkt, &addr).await.unwrap();

    adapter
        .wait_message_bus(std::time::Duration::from_secs(1))
        .await;
    use farsite_game_adapter::EngineAdapter as _;
    let _ = adapter.sync_snapshot().await.unwrap();
    let farsite_game_adapter::AdapterDispatch::Handled(logs) = adapter.drain_logs(0).await.unwrap() else {
        panic!("expected handled logs");
    };
    let farsite_game_adapter::AdapterDispatch::Handled(perf) = adapter.perf_metrics().await.unwrap() else {
        panic!("expected handled perf");
    };
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].message, "Null Pawn");
    assert_eq!(perf.fps, Some(59.5));
}
