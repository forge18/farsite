//! End-to-end `farsite-game` CLI + daemon tests against mock Unity 6 `SDB` TCP
//! (serialized `VM_SUSPEND`/`VM_RESUME`) and `PlayerConnection` TCP peers.

use clap::Parser;
use farsite_core::image_ops::encode_png;
use farsite_game_cli::{GameCli, GameSocketTransport, run_with_transport};
use farsite_game_daemon::{AdapterRegistry, CoreProviders, GameDaemonServer, GameDaemonState};
use farsite_game_proto::GameEngineKind;
use farsite_game_testkit::{GameSandbox, solid_frame};
use farsite_game_unity::UnityAdapter;
use farsite_game_unity::client::{
    CMD_OBJ_GET_VALUES, CMD_OBJ_SET_VALUES, CMD_SET_OBJECT_REF, CMD_SET_VM, CMD_VM_INVOKE_METHOD,
    CMD_VM_RESUME, CMD_VM_SUSPEND, CMD_VM_VERSION, PC_GUID_FRAME_DBG, PC_GUID_LOG,
    PC_GUID_PROFILER, SDB_HANDSHAKE, encode_player_conn_packet, encode_sdb_reply,
    read_player_conn_packet, read_sdb_command,
};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

struct MockUnityState {
    hp: i64,
    suspends: usize,
    resumes: usize,
    invoked: Vec<String>,
    ui_clicks: usize,
}

async fn start_mock_sdb() -> (String, Arc<Mutex<MockUnityState>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let state = Arc::new(Mutex::new(MockUnityState {
        hp: 100,
        suspends: 0,
        resumes: 0,
        invoked: Vec::new(),
        ui_clicks: 0,
    }));
    let bg = Arc::clone(&state);

    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let mut hs = [0u8; 13];
        if stream.read_exact(&mut hs).await.is_err() || &hs != SDB_HANDSHAKE {
            return;
        }
        let _ = stream.write_all(SDB_HANDSHAKE).await;

        while let Ok(cmd) = read_sdb_command(&mut stream).await {
            let reply_bytes = handle_sdb_cmd(cmd.cmd_set, cmd.cmd, &cmd.payload, &bg);
            let pkt = encode_sdb_reply(cmd.id, 0, &reply_bytes);
            if stream.write_all(&pkt).await.is_err() {
                break;
            }
        }
    });
    (addr, state)
}

fn handle_sdb_cmd(cmd_set: u8, cmd: u8, payload: &[u8], state: &Arc<Mutex<MockUnityState>>) -> Vec<u8> {
    let mut st = state.lock().unwrap();
    match (cmd_set, cmd) {
        (CMD_SET_VM, CMD_VM_VERSION) => b"6000.0.23f1".to_vec(),
        (CMD_SET_VM, CMD_VM_SUSPEND) => {
            st.suspends += 1;
            Vec::new()
        }
        (CMD_SET_VM, CMD_VM_RESUME) => {
            st.resumes += 1;
            Vec::new()
        }
        (CMD_SET_VM, CMD_VM_INVOKE_METHOD) => {
            let req: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
            let method = req["method"].as_str().unwrap_or("");
            st.invoked.push(method.to_string());
            let body = match method {
                "GetActiveSceneSnapshot" => json!({
                    "scene": "BossRoom",
                    "timeScale": 1.0,
                    "gameObjects": [{
                        "instanceId": 401,
                        "name": "PlayerRig",
                        "path": "/PlayerRig",
                        "tag": "Player",
                        "components": ["Transform", "HealthController"],
                        "position": [3.0, 1.0, -2.0],
                        "properties": { "hp": st.hp }
                    }],
                    "ui": [{
                        "id": "ui:start-btn",
                        "role": "button",
                        "name": "Start Match",
                        "rect": { "x": 16.0, "y": 16.0, "width": 120.0, "height": 32.0 },
                        "visible": true,
                        "interactable": true
                    }],
                    "camera": { "name": "Main Camera", "position": [0.0, 2.0, -8.0], "fov": 60.0 }
                }),
                "RaycastScreenPoint" => json!({
                    "hits": [{ "instanceId": 401, "name": "PlayerRig", "distance": 6.5 }]
                }),
                "Click" => {
                    st.ui_clicks += 1;
                    json!({ "clicked": true })
                }
                _ => json!({ "ok": true, "method": method }),
            };
            serde_json::to_vec(&body).unwrap()
        }
        (CMD_SET_OBJECT_REF, CMD_OBJ_GET_VALUES) => serde_json::to_vec(&json!({ "hp": st.hp })).unwrap(),
        (CMD_SET_OBJECT_REF, CMD_OBJ_SET_VALUES) => {
            let req: Value = serde_json::from_slice(payload).unwrap_or(Value::Null);
            if let Some(v) = req["value"].as_i64() {
                st.hp = v;
            }
            Vec::new()
        }
        _ => Vec::new(),
    }
}

async fn start_mock_player_conn(buf_dir: PathBuf) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let prof = encode_player_conn_packet(
            &PC_GUID_PROFILER,
            br#"{"fps":120.0,"vram_mb":320.0,"draw_calls":88}"#,
        );
        let log = encode_player_conn_packet(
            &PC_GUID_LOG,
            br#"{"level":"error","message":"NullReferenceException","stack":"Enemy.Update()"}"#,
        );
        let _ = stream.write_all(&prof).await;
        let _ = stream.write_all(&log).await;

        while let Ok((guid, _)) = read_player_conn_packet(&mut stream).await {
            if guid == PC_GUID_FRAME_DBG {
                let c_path = buf_dir.join("color.png");
                let d_path = buf_dir.join("depth.png");
                let png = encode_png(&solid_frame(64, 64, [20, 180, 90, 255])).unwrap();
                let _ = std::fs::write(&c_path, &png);
                let _ = std::fs::write(&d_path, &png);
                let body = serde_json::to_vec(&json!({
                    "buffers": [
                        { "kind": "color", "path": c_path.to_string_lossy() },
                        { "kind": "depth", "path": d_path.to_string_lossy() }
                    ]
                }))
                .unwrap();
                let _ = stream.write_all(&encode_player_conn_packet(&PC_GUID_FRAME_DBG, &body)).await;
            }
        }
    });
    addr
}

fn run_cmd(transport: &GameSocketTransport, args: &[&str]) -> (i32, String) {
    let mut argv = vec!["farsite-game"];
    argv.extend_from_slice(args);
    let cli = GameCli::try_parse_from(argv).unwrap();
    let outcome = run_with_transport(&cli, transport).unwrap();
    (outcome.exit_code, outcome.output)
}

#[tokio::test]
async fn unity_6_e2e_covers_sdb_lock_ui_raycast_call_clock_and_player_conn_buffers() {
    let sandbox = GameSandbox::new("u6");
    let sock = sandbox.socket("u.sock");
    let buf_dir = sandbox.dir("fdbg");
    let (sdb_addr, sdb_state) = start_mock_sdb().await;
    let pc_addr = start_mock_player_conn(buf_dir).await;
    let target = format!("sdb://{sdb_addr}?player={pc_addr}");

    let registry = AdapterRegistry::new().register(GameEngineKind::Unity, || Box::new(UnityAdapter::new()));
    let state = Arc::new(GameDaemonState::with_registry(CoreProviders::default(), registry));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        let (c, out) = run_cmd(&tx, &["attach", &target]);
        assert_eq!(c, 0);
        assert!(out.contains("scene: BossRoom"));
        assert!(out.contains("Start Match"));

        let (_, find_w) = run_cmd(&tx, &["--json", "find", "PlayerRig", "--world"]);
        let hero_ref = serde_json::from_str::<Value>(&find_w).unwrap()["value"]["hits"][0]["ref"]
            .as_str().unwrap().to_string();
        let (_, find_ui) = run_cmd(&tx, &["--json", "find", "Start Match", "--ui"]);
        let btn_ref = serde_json::from_str::<Value>(&find_ui).unwrap()["value"]["hits"][0]["ref"]
            .as_str().unwrap().to_string();

        assert_eq!(run_cmd(&tx, &["set", &hero_ref, "hp=33"]).0, 0);
        assert_eq!(run_cmd(&tx, &["call", &hero_ref, "TakeDamage", "15"]).0, 0);
        assert_eq!(run_cmd(&tx, &["ui", "click", &btn_ref]).0, 0);
        assert_eq!(run_cmd(&tx, &["clock", "pause"]).0, 0);
        let (c, probe) = run_cmd(&tx, &["--json", "probe", "--at", "100,100"]);
        assert_eq!(c, 0);
        assert!(probe.contains("PlayerRig"));
        let (c, bufs) = run_cmd(&tx, &["--json", "buffers", "color", "depth"]);
        assert_eq!(c, 0);
        assert!(bufs.contains("\"count\": 2"));
        let (c, diag) = run_cmd(&tx, &["--json", "diag"]);
        assert_eq!(c, 0);
        assert!(diag.contains("NullReferenceException"));
        assert!(diag.contains("120.0"));
    })
    .await
    .unwrap();

    let st = sdb_state.lock().unwrap();
    assert_eq!(st.hp, 33);
    assert_eq!(st.ui_clicks, 1);
    assert!(st.suspends > 0 && st.suspends == st.resumes);
    assert!(st.invoked.iter().any(|m| m == "TakeDamage"));
}
