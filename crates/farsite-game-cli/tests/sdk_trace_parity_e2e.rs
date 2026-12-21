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

type RecordedEvents = Arc<std::sync::Mutex<Vec<String>>>;

fn build_conformance_sdk_state(
    buf_png: &std::path::Path,
) -> (SdkWorldState, RecordedEvents, RecordedEvents) {
    let mut st = build_sdk_state();
    st.perf.memory_mb = Some(64.0);
    st.camera = Some(farsite_game_proto::CameraState {
        name: "MainCam".into(),
        transform: Transform3D::default(),
        fov_deg: 60.0,
        orthographic: false,
        viewport: (32, 32),
    });
    let got_input = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let got_input_c = Arc::clone(&got_input);
    st.on_send_input = Some(Arc::new(move |ev| {
        got_input_c.lock().unwrap().push(format!("{ev:?}"));
    }));
    let got_dd = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let got_dd_c = Arc::clone(&got_dd);
    st.on_set_debug_draw = Some(Arc::new(move |mode| {
        got_dd_c.lock().unwrap().push(format!("{mode:?}"));
    }));
    let buf_png_s = buf_png.to_string_lossy().to_string();
    st.on_capture_buffers = Some(Arc::new(move |_kinds| {
        json!({
            "buffers": [{
                "kind": "depth",
                "frame": { "transport": "file_path", "path": buf_png_s, "width": 32, "height": 32 }
            }]
        })
    }));
    st.on_audio_capture = Some(Arc::new(move |_dur| {
        let sr = 16_000u32;
        let samples: Vec<f32> = (0..4096)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let wav = farsite_game_proto::encode_wav_pcm16(&samples, sr, 1);
        let snap = farsite_game_proto::AudioSnapshot::from_pcm_f32(&samples, "sdk");
        Some(json!({
            "sample_rate": sr,
            "channels": 1,
            "samples": samples,
            "wav_bytes": wav,
            "snapshot": snap,
        }))
    }));
    (st, got_input, got_dd)
}

#[tokio::test]
async fn rust_sdk_conformance_covers_audio_input_debug_draw_buffers_and_new_asserts() {
    let sandbox = GameSandbox::new("sdk-conf");
    let sock = sandbox.socket("c.sock");
    let buf_png = sandbox.file("depth.png");
    let png = farsite_core::image_ops::encode_png(&solid_frame(32, 32, [40, 80, 120, 255])).unwrap();
    std::fs::write(&buf_png, &png).unwrap();

    let (st, got_input, got_dd) = build_conformance_sdk_state(&buf_png);
    let sdk = SdkServer::start("127.0.0.1:0", st).unwrap();
    let endpoint = sdk.endpoint().to_string();
    let providers = CoreProviders {
        accessibility: None,
        audio: None,
        os_input: None,
        compositor: Some(Arc::new(StubComp)),
        telemetry: None,
    };
    let state = Arc::new(GameDaemonState::new(
        providers,
        Arc::new(|_| Some(Box::new(SdkAdapter::new_sdk()))),
    ));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        assert_eq!(run_cmd(&tx, &["--engine", "sdk", "attach", &endpoint]).0, 0);
        assert_eq!(
            run_cmd(&tx, &["input", "gamepad-state", "--axis", "left_x=0.8", "--button", "a", "--for-ms", "10"]).0,
            0
        );
        assert_eq!(run_cmd(&tx, &["debug-draw", "wireframe"]).0, 0);
        let (c, bufs) = run_cmd(&tx, &["--json", "buffers", "depth"]);
        assert_eq!(c, 0);
        assert!(bufs.contains("depth"));
        assert_eq!(run_cmd(&tx, &["audio", "mute"]).0, 0);
        let (c, band_ok) = run_cmd(&tx, &["--json", "assert", "audio", "band", "400", "500", "--min-db", "-15"]);
        assert_eq!(c, 0);
        assert!(band_ok.contains("\"passed\": true") || band_ok.contains("\"passed\":true"));
        let (c, pix_ok) = run_cmd(&tx, &["--json", "assert", "pixel", "4", "4", "#1e5078", "--tolerance", "4"]);
        assert_eq!(c, 0);
        assert!(pix_ok.contains("\"passed\": true") || pix_ok.contains("\"passed\":true"));
        let (c, mem_ok) = run_cmd(&tx, &["--json", "assert", "mem-growth", "10"]);
        assert_eq!(c, 0);
        assert!(mem_ok.contains("\"passed\": true") || mem_ok.contains("\"passed\":true"));
    })
    .await
    .unwrap();

    assert_eq!(got_input.lock().unwrap().len(), 1);
    assert_eq!(got_dd.lock().unwrap().as_slice(), &["Wireframe"]);
}
