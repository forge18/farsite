//! End-to-end tests for the engine-agnostic dev SDK (`farsite-game-sdk`),
//! `ExternalPluginAdapter`, agent-readable `trace` bundles, and cross-engine parity
//! (including degraded non-accessibility mode).

use clap::Parser;
use farsite_core::image_ops::RenderedFrame;
use farsite_game_adapter::{ExternalPluginAdapter, SdkAdapter};
use farsite_game_cli::{GameCli, GameSocketTransport, run_with_transport};
use farsite_game_daemon::{AdapterRegistry, CoreProviders, GameDaemonServer, GameDaemonState};
use farsite_game_platform::CompositorCaptureProvider;
use farsite_game_proto::{
    AudioSnapshot, AudioSourceState, GameDiagnostic, GameEngineKind, LogLevel, PerfMetrics, Rect,
    Transform3D, UiNode, UiState, Vec3, WorldEntity,
};
use farsite_game_sdk::{SdkServer, SdkWorldState};
use farsite_game_testkit::{GameSandbox, MockEngineAdapter, solid_frame};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;

struct StubComp;
impl CompositorCaptureProvider for StubComp {
    fn capture_window_rgba(&self, _pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
        Ok(solid_frame(128, 96, [30, 80, 120, 255]))
    }
}

fn build_sdk_state() -> SdkWorldState {
    let mut st = SdkWorldState::new("Custom Engine Demo", "LevelOne");
    st.perf = PerfMetrics {
        fps: Some(60.0),
        frame_time_ms: Some(16.6),
        ..Default::default()
    };
    let mut props = BTreeMap::new();
    props.insert("hp".into(), json!(100));
    st.entities.push(WorldEntity {
        id: 10,
        parent_id: None,
        name: "Avatar".into(),
        kind: "Player".into(),
        path: "/Avatar".into(),
        tags: vec!["player".into()],
        components: vec!["Transform".into(), "Health".into()],
        active: true,
        transform: Transform3D {
            position: Vec3 { x: 1.0, y: 2.0, z: 0.0 },
            ..Default::default()
        },
        screen_rect: Some(Rect { x: 40.0, y: 20.0, width: 32.0, height: 32.0 }),
        in_frustum: true,
        distance_to_camera: Some(5.0),
        properties: props,
    });
    st.ui.push(UiNode {
        id: 20,
        parent_id: None,
        role: "button".into(),
        name: Some("Respawn".into()),
        value: None,
        rect: Some(Rect { x: 12.0, y: 12.0, width: 100.0, height: 32.0 }),
        states: vec![UiState::Visible, UiState::Enabled],
        actions: vec!["click".into()],
    });
    st.push_log(LogLevel::Info, "sdk ready");
    st.audio = Some(AudioSnapshot {
        active_sources: vec![AudioSourceState {
            name: "Theme".into(),
            entity_id: None,
            clip: Some("theme.ogg".into()),
            playing: true,
            volume: Some(-6.0),
            bus: Some("Music".into()),
        }],
        rms_db: Some(-14.0),
        peak_db: Some(-6.0),
        silent: false,
        clipping: false,
        muted: false,
        latency_ms: Some(12.0),
        source: Some("sdk".into()),
    });
    st
}

fn run_cmd(transport: &GameSocketTransport, args: &[&str]) -> (i32, String) {
    let mut argv = vec!["farsite-game"];
    argv.extend_from_slice(args);
    let cli = GameCli::try_parse_from(argv).unwrap();
    let outcome = run_with_transport(&cli, transport).unwrap();
    (outcome.exit_code, outcome.output)
}

#[tokio::test]
async fn sdk_adapter_and_trace_bundles_work_end_to_end() {
    let sandbox = GameSandbox::new("sdk");
    let sock = sandbox.socket("s.sock");
    let trace_file = sandbox.file("trace.json");
    let sdk = SdkServer::start("127.0.0.1:0", build_sdk_state()).unwrap();
    let endpoint = sdk.endpoint().to_string();

    let registry = AdapterRegistry::new()
        .register(GameEngineKind::Sdk, || Box::new(SdkAdapter::new_sdk()))
        .register(GameEngineKind::External, || {
            Box::new(ExternalPluginAdapter::new_external())
        });
    let state = Arc::new(GameDaemonState::with_registry(CoreProviders::default(), registry));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();
    let trace_str = trace_file.to_string_lossy().into_owned();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        let (c, out) = run_cmd(&tx, &["attach", &endpoint]);
        assert_eq!(c, 0);
        assert!(out.contains("scene: LevelOne"));
        assert!(out.contains("Respawn"));

        assert_eq!(run_cmd(&tx, &["trace", "start"]).0, 0);
        assert_eq!(run_cmd(&tx, &["set", "@s1:t1:e10", "hp=40"]).0, 0);
        assert_eq!(run_cmd(&tx, &["ui", "click", "@s1:t1:e20"]).0, 0);
        assert_eq!(run_cmd(&tx, &["clock", "step", "2"]).0, 0);
        assert_eq!(run_cmd(&tx, &["assert", "prop", "@s1:t3:e10", "hp", "gt", "90"]).0, 1);

        let (c, stop_out) = run_cmd(&tx, &["--json", "trace", "stop", &trace_str]);
        assert_eq!(c, 0);
        assert!(trace_file.is_file());
        let digest: Value = serde_json::from_str(&stop_out).unwrap();
        assert_eq!(digest["value"]["failed_steps"], json!(1));

        let (c, insp) = run_cmd(&tx, &["--json", "trace", "inspect", &trace_str, "--failures"]);
        assert_eq!(c, 0);
        assert!(insp.contains("\"command\": \"assert\""));

        assert_eq!(run_cmd(&tx, &["assert", "audio", "playing"]).0, 0);
        assert_eq!(run_cmd(&tx, &["assert", "audio", "source", "Theme"]).0, 0);
        assert_eq!(run_cmd(&tx, &["assert", "audio", "no-clipping"]).0, 0);
        assert_eq!(run_cmd(&tx, &["audio", "mute"]).0, 0);
        assert_eq!(run_cmd(&tx, &["assert", "audio", "silent"]).0, 0);
        assert_eq!(run_cmd(&tx, &["audio", "unmute"]).0, 0);
    })
    .await
    .unwrap();

    let st = sdk.state();
    let locked = st.lock().unwrap();
    assert_eq!(locked.entities[0].properties.get("hp"), Some(&json!(40)));
    assert_eq!(locked.ui_actions.len(), 1);
    assert_eq!(locked.clock.tick, 3);
}

#[tokio::test]
async fn external_plugin_and_degraded_non_a11y_mode_preserve_cli_parity() {
    let sandbox = GameSandbox::new("par");
    let sock = sandbox.socket("p.sock");
    let plugin_srv = SdkServer::start("127.0.0.1:0", build_sdk_state()).unwrap();
    let plugin_ep = plugin_srv.endpoint().replace("sdk://", "plugin://");

    let mut degraded = MockEngineAdapter::new("DegradedArena");
    degraded.use_core_ui = true;
    degraded.use_core_renderer = true;
    degraded.snapshot.entities = build_sdk_state().entities;

    let registry = AdapterRegistry::new()
        .register(GameEngineKind::External, || {
            Box::new(ExternalPluginAdapter::new_external())
        })
        .register(GameEngineKind::Godot, move || Box::new(degraded.clone()));
    let providers = CoreProviders {
        accessibility: None,
        audio: None,
        os_input: None,
        compositor: Some(Arc::new(StubComp)),
        telemetry: None,
    };
    let state = Arc::new(GameDaemonState::with_registry(providers, registry));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        let (c, out) = run_cmd(&tx, &["--session", "ext", "attach", &plugin_ep]);
        assert_eq!(c, 0);
        assert!(out.contains("scene: LevelOne"));
        assert_eq!(run_cmd(&tx, &["--session", "ext", "call", "@s1:t1:e10", "Heal", "5"]).0, 0);

        let (c, out2) = run_cmd(&tx, &["--session", "deg", "--engine", "godot", "attach", "m1"]);
        assert_eq!(c, 0);
        assert!(out2.contains("scene: DegradedArena"));
        assert_eq!(run_cmd(&tx, &["--session", "deg", "shot"]).0, 0);
        assert_eq!(run_cmd(&tx, &["--session", "deg", "audit", "wiring"]).0, 0);
    })
    .await
    .unwrap();
}
