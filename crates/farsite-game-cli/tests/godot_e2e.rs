//! End-to-end `farsite-game` CLI + daemon tests against mock Godot 4.0 and Godot 4.5+
//! `--remote-debug` binary Variant TCP peers (zero injection).

use clap::Parser;
use farsite_core::image_ops::RenderedFrame;
use farsite_game_cli::{GameCli, GameSocketTransport, run_with_transport};
use farsite_game_daemon::{CoreProviders, GameDaemonServer, GameDaemonState};
use farsite_game_godot::protocol::{read_debugger_message, write_debugger_message};
use farsite_game_godot::{EnvelopeFormat, GodotAdapter, GodotVariant, GodotVersion};
use farsite_game_platform::{AccessibilityProvider, CompositorCaptureProvider};
use farsite_game_proto::{GameDiagnostic, Rect, UiActionOp, UiNode, UiState, Vec3};
use farsite_game_testkit::{GameSandbox, solid_frame};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use tokio::net::TcpListener;

struct FakeAccessKit;
impl AccessibilityProvider for FakeAccessKit {
    fn read_ui_tree(&self, _pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
        Ok(vec![UiNode {
            id: 501,
            parent_id: None,
            role: "button".into(),
            name: Some("Start Game".into()),
            value: None,
            rect: Some(Rect { x: 20.0, y: 20.0, width: 120.0, height: 36.0 }),
            states: vec![UiState::Visible, UiState::Enabled],
            actions: vec!["click".into()],
        }])
    }
    fn invoke_ui_action(&self, _pid: u32, _ui_id: u64, _op: &UiActionOp) -> Result<(), GameDiagnostic> {
        Ok(())
    }
}

struct FakeComp;
impl CompositorCaptureProvider for FakeComp {
    fn capture_window_rgba(&self, _pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
        Ok(solid_frame(128, 96, [30, 50, 70, 255]))
    }
}

async fn start_mock_godot_peer(
    envelope: EnvelopeFormat,
    six_field_tree: bool,
) -> (String, Arc<Mutex<BTreeMap<String, GodotVariant>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap().to_string();
    let live_props: Arc<Mutex<BTreeMap<String, GodotVariant>>> = Arc::new(Mutex::new(BTreeMap::from([
        ("hp".into(), GodotVariant::Int(100)),
        ("text".into(), GodotVariant::String("Play".into())),
        ("position".into(), GodotVariant::Vector3(Vec3 { x: 2.0, y: 0.0, z: -4.0 })),
    ])));
    let props_bg = Arc::clone(&live_props);

    tokio::spawn(async move {
        let Ok((mut stream, _)) = listener.accept().await else {
            return;
        };
        let _ = write_debugger_message(
            &mut stream,
            envelope,
            "performance:profile_frame",
            vec![GodotVariant::Float(60.0), GodotVariant::Float(0.016), GodotVariant::Int(42), GodotVariant::Int(12)],
        ).await;
        let _ = write_debugger_message(
            &mut stream,
            envelope,
            "servers:memory_usage",
            vec![GodotVariant::Int(128 * 1024 * 1024)],
        ).await;

        while let Ok(msg) = read_debugger_message(&mut stream).await {
            match msg.name.as_str() {
                "scene:request_scene_tree" => {
                    let mut tree = vec![
                        GodotVariant::Int(2),
                        GodotVariant::String("Main".into()),
                        GodotVariant::String("Node3D".into()),
                        GodotVariant::Int(100),
                        GodotVariant::String("res://scenes/Dungeon.tscn".into()),
                    ];
                    if six_field_tree { tree.push(GodotVariant::Int(3)); }
                    tree.extend([
                        GodotVariant::Int(0),
                        GodotVariant::String("Hero".into()),
                        GodotVariant::String("CharacterBody3D".into()),
                        GodotVariant::Int(101),
                        GodotVariant::String(String::new()),
                    ]);
                    if six_field_tree { tree.push(GodotVariant::Int(3)); }
                    tree.extend([
                        GodotVariant::Int(0),
                        GodotVariant::String("NameInput".into()),
                        GodotVariant::String("LineEdit".into()),
                        GodotVariant::Int(102),
                        GodotVariant::String(String::new()),
                    ]);
                    if six_field_tree { tree.push(GodotVariant::Int(3)); }
                    let _ = write_debugger_message(&mut stream, envelope, "scene:scene_tree", tree).await;
                }
                "scene:inspect_object" | "scene:inspect_objects" => {
                    let id = msg
                        .data
                        .first()
                        .and_then(|v| {
                            v.as_i64()
                                .or_else(|| v.as_array().and_then(|a| a.first()).and_then(GodotVariant::as_i64))
                        })
                        .unwrap_or(101);
                    let props = props_bg.lock().unwrap().clone();
                    let items: Vec<GodotVariant> = props
                        .into_iter()
                        .map(|(k, v)| GodotVariant::Array(vec![GodotVariant::String(k), v]))
                        .collect();
                    let _ = write_debugger_message(
                        &mut stream,
                        envelope,
                        &msg.name,
                        vec![GodotVariant::Int(id), GodotVariant::String("Node".into()), GodotVariant::Array(items)],
                    ).await;
                }
                "scene:set_object_property" | "scene:live_set_node_property" => {
                    if let (Some(k), Some(v)) = (msg.data.get(1).and_then(GodotVariant::as_str), msg.data.get(2)) {
                        props_bg.lock().unwrap().insert(k.to_string(), v.clone());
                    }
                }
                "scene:pick_point" => {
                    let _ = write_debugger_message(
                        &mut stream,
                        envelope,
                        "scene:remote_objects_selected",
                        vec![GodotVariant::Array(vec![GodotVariant::Int(101)])],
                    ).await;
                }
                "next" => {
                    let _ = write_debugger_message(
                        &mut stream,
                        envelope,
                        "error",
                        vec![
                            GodotVariant::Int(0), GodotVariant::Int(0), GodotVariant::Int(0), GodotVariant::Int(0),
                            GodotVariant::String("_physics_process".into()),
                            GodotVariant::String("res://hero.gd".into()),
                            GodotVariant::Int(42),
                            GodotVariant::String("Null target".into()),
                            GodotVariant::String("target is null".into()),
                            GodotVariant::Bool(false),
                        ],
                    ).await;
                }
                _ => {}
            }
        }
    });
    (format!("tcp://{addr}"), live_props)
}

fn run_cmd(transport: &GameSocketTransport, args: &[&str]) -> (i32, String) {
    let mut argv = vec!["farsite-game"];
    argv.extend_from_slice(args);
    let cli = GameCli::try_parse_from(argv).unwrap();
    let outcome = run_with_transport(&cli, transport).unwrap();
    (outcome.exit_code, outcome.output)
}

#[tokio::test]
async fn godot_4_0_legacy_protocol_supports_scene_tree_control_ui_set_clock_and_diag() {
    let sandbox = GameSandbox::new("g40");
    let sock = sandbox.socket("g.sock");
    let (peer, props) = start_mock_godot_peer(EnvelopeFormat::V40Legacy, false).await;
    let state = Arc::new(GameDaemonState::new(
        CoreProviders::default(),
        Arc::new(|_| Some(Box::new(GodotAdapter::new().with_version(GodotVersion::V4_0)))),
    ));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        let (c, out) = run_cmd(&tx, &["--engine", "godot", "attach", &peer]);
        assert_eq!(c, 0);
        assert!(out.contains("scene: Dungeon"));
        assert!(out.contains("NameInput"));
        assert_eq!(run_cmd(&tx, &["inspect", "@s1:t1:e101"]).0, 0);
        assert_eq!(run_cmd(&tx, &["set", "@s1:t1:e101", "hp=55"]).0, 0);
        assert_eq!(run_cmd(&tx, &["ui", "set", "@s1:t1:e102", "Alice"]).0, 0);
        assert_eq!(run_cmd(&tx, &["clock", "pause"]).0, 0);
        assert_eq!(run_cmd(&tx, &["clock", "step", "1"]).0, 0);
        assert_eq!(run_cmd(&tx, &["debug-draw", "wireframe"]).0, 0);
        let (c, diag_out) = run_cmd(&tx, &["--json", "diag"]);
        assert_eq!(c, 0);
        assert!(diag_out.contains("128.0"));
    })
    .await
    .unwrap();

    assert_eq!(props.lock().unwrap().get("hp"), Some(&GodotVariant::Int(55)));
    assert_eq!(props.lock().unwrap().get("text"), Some(&GodotVariant::String("Alice".into())));
}

#[tokio::test]
async fn godot_4_5_threaded_protocol_supports_six_field_tree_raycast_and_core_fallbacks() {
    let sandbox = GameSandbox::new("g45");
    let sock = sandbox.socket("g.sock");
    let (peer, _) = start_mock_godot_peer(EnvelopeFormat::V42Threaded, true).await;
    let providers = CoreProviders {
        accessibility: Some(Arc::new(FakeAccessKit)),
        audio: None,
        os_input: None,
        compositor: Some(Arc::new(FakeComp)),
        telemetry: None,
    };
    let state = Arc::new(GameDaemonState::new(
        providers,
        Arc::new(|_| Some(Box::new(GodotAdapter::new().with_version(GodotVersion::V4_5)))),
    ));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        let peer_with_pid = format!("{peer}?pid=1");
        let (c, out) = run_cmd(&tx, &["--engine", "godot", "attach", &peer_with_pid]);
        assert_eq!(c, 0);
        assert!(out.contains("scene: Dungeon"));
        let (c, probe_out) = run_cmd(&tx, &["--json", "probe", "--at", "64,30"]);
        assert_eq!(c, 0);
        assert!(probe_out.contains("Start Game"));
        let (c, find_out) = run_cmd(&tx, &["--json", "find", "Hero", "--world"]);
        assert_eq!(c, 0);
        assert!(find_out.contains("CharacterBody3D"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn godot_attach_version_query_selects_legacy_dialect_automatically() {
    let sandbox = GameSandbox::new("gver");
    let sock = sandbox.socket("g.sock");
    let (peer, _) = start_mock_godot_peer(EnvelopeFormat::V40Legacy, false).await;
    // Adapter defaults to Godot 4.5, but `?version=4.0` overrides it to legacy 4.0 dialect.
    let state = Arc::new(GameDaemonState::new(
        CoreProviders::default(),
        Arc::new(|_| Some(Box::new(GodotAdapter::new()))),
    ));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        let peer_ver = format!("{peer}?version=4.0");
        let (c, out) = run_cmd(&tx, &["--engine", "godot", "attach", &peer_ver]);
        assert_eq!(c, 0);
        assert!(out.contains("scene: Dungeon"));
        assert!(out.contains("NameInput"));
    })
    .await
    .unwrap();
}
