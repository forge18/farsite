//! End-to-end `farsite-game` CLI + daemon IPC tests over `MockEngineAdapter` and Core Providers.

use clap::Parser;
use farsite_game_adapter::FrameCapture;
use farsite_game_cli::{GameCli, GameSocketTransport, run_with_transport};
use farsite_game_daemon::{CoreProviders, GameDaemonServer, GameDaemonState};
use farsite_game_platform::{
    AccessibilityProvider, AudioCaptureProvider, CompositorCaptureProvider, OsInputProvider,
};
use farsite_game_proto::{
    GameDiagnostic, InputEvent, PerfMetrics, Rect, Transform3D, UiActionOp, UiNode, UiState, Vec3,
    WorldEntity,
};
use farsite_game_testkit::{GameSandbox, MockEngineAdapter, flicker_sequence, solid_frame};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

struct FakeAudio;
impl AudioCaptureProvider for FakeAudio {
    fn capture_process_audio(
        &self,
        _pid: u32,
        _duration_ms: u64,
    ) -> Result<farsite_game_adapter::AudioCapture, GameDiagnostic> {
        let samples: Vec<f32> = (0..480)
            .map(|i| 0.35 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let snapshot = farsite_game_proto::AudioSnapshot::from_pcm_f32(&samples, "fake_loopback");
        let wav = farsite_game_proto::encode_wav_pcm16(&samples, 48_000, 1);
        Ok(farsite_game_adapter::AudioCapture {
            sample_rate: 48_000,
            channels: 1,
            samples,
            wav_bytes: Some(wav),
            snapshot,
        })
    }
}

struct FakeA11y {
    nodes: Mutex<Vec<UiNode>>,
    clicked: Mutex<Vec<u64>>,
}

impl AccessibilityProvider for FakeA11y {
    fn read_ui_tree(&self, _pid: u32) -> Result<Vec<UiNode>, GameDiagnostic> {
        Ok(self.nodes.lock().unwrap().clone())
    }
    fn invoke_ui_action(&self, _pid: u32, ui_id: u64, op: &UiActionOp) -> Result<(), GameDiagnostic> {
        self.clicked.lock().unwrap().push(ui_id);
        if let UiActionOp::SetValue { value } = op
            && let Some(n) = self.nodes.lock().unwrap().iter_mut().find(|n| n.id == ui_id)
        {
            n.value = Some(value.clone());
        }
        Ok(())
    }
}

struct FakeOsInput {
    events: Mutex<Vec<InputEvent>>,
}

impl OsInputProvider for FakeOsInput {
    fn send_input(&self, _pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic> {
        self.events.lock().unwrap().push(event.clone());
        Ok(())
    }
}

struct FakeCompositor {
    frames: Mutex<std::collections::VecDeque<farsite_core::image_ops::RenderedFrame>>,
    calls: Mutex<Vec<u32>>,
}

impl CompositorCaptureProvider for FakeCompositor {
    fn capture_window_rgba(
        &self,
        pid: u32,
    ) -> Result<farsite_core::image_ops::RenderedFrame, GameDiagnostic> {
        self.calls.lock().unwrap().push(pid);
        Ok(self
            .frames
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| solid_frame(128, 96, [25, 35, 45, 255])))
    }
}

fn build_mock_adapter(use_core_defaults: bool) -> MockEngineAdapter {
    let mut mock = MockEngineAdapter::new("BossArena");
    mock.use_core_ui = use_core_defaults;
    mock.use_core_input = use_core_defaults;
    mock.use_core_renderer = use_core_defaults;
    mock.snapshot.telemetry.perf = PerfMetrics { fps: Some(60.0), vram_mb: Some(256.0), ..Default::default() };
    let frame = solid_frame(128, 96, [40, 40, 50, 255]);
    mock.frame = Some(FrameCapture::Rgba { width: frame.width, height: frame.height, bytes: frame.rgba });
    mock.snapshot.ui = vec![UiNode {
        id: 1, parent_id: None, role: "button".into(), name: Some("Play".into()), value: None,
        rect: Some(Rect { x: 10.0, y: 10.0, width: 80.0, height: 30.0 }),
        states: vec![UiState::Visible, UiState::Enabled], actions: vec!["click".into()],
    }];
    let mut props = BTreeMap::new();
    props.insert("hp".into(), json!(100));
    mock.snapshot.entities = vec![WorldEntity {
        id: 10, parent_id: None, name: "Hero".into(), kind: "Player".into(),
        path: "/root/Hero".into(), tags: vec!["player".into()], components: vec!["Health".into()],
        active: true, transform: Transform3D { position: Vec3 { x: 1.0, y: 0.0, z: 0.0 }, ..Default::default() },
        screen_rect: Some(Rect { x: 40.0, y: 30.0, width: 24.0, height: 32.0 }),
        in_frustum: true, distance_to_camera: Some(4.0), properties: props,
    }];
    mock
}

fn run_cmd(transport: &GameSocketTransport, args: &[&str]) -> (i32, String) {
    let mut argv = vec!["farsite-game"];
    argv.extend_from_slice(args);
    let cli = GameCli::try_parse_from(argv).unwrap();
    let outcome = run_with_transport(&cli, transport).unwrap();
    (outcome.exit_code, outcome.output)
}

#[tokio::test]
async fn cli_socket_e2e_covers_map_find_set_clock_assert_shot_and_batch() {
    let sandbox = GameSandbox::new("e2e");
    let sock = sandbox.socket("game.sock");
    let state = Arc::new(GameDaemonState::new(
        CoreProviders::default(),
        Arc::new(|_| Some(Box::new(build_mock_adapter(false)))),
    ));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let shot_file = sandbox.file("annotated.png");
    let batch_file = sandbox.file("steps.txt");
    std::fs::write(&batch_file, "find Play --ui --strict\nui set $last_ref Ready\nassert ui\n").unwrap();
    let sock_clone = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_clone, false);
        let (c, out) = run_cmd(&tx, &["attach", "mock-1"]);
        assert_eq!(c, 0);
        assert!(out.contains("scene: BossArena"));

        let (c, _) = run_cmd(&tx, &["set", "@s1:t1:e10", "hp=45"]);
        assert_eq!(c, 0);
        let (c, _) = run_cmd(&tx, &["assert", "prop", "@s1:t1:e10", "hp", "lt", "50"]);
        assert_eq!(c, 0);
        let (c, _) = run_cmd(&tx, &["clock", "step", "3"]);
        assert_eq!(c, 0);
        let (c, _) = run_cmd(&tx, &["assert", "prop", "@s1:t1:e10", "hp", "eq", "45"]);
        assert_eq!(c, 2); // stale tick fails closed!
        let (c, _) = run_cmd(&tx, &["shot", "--annotate", "--out", &shot_file.to_string_lossy()]);
        assert_eq!(c, 0);
        assert!(shot_file.is_file());
        let (c, out) = run_cmd(&tx, &["--json", "batch", "--file", &batch_file.to_string_lossy()]);
        assert_eq!(c, 0);
        assert!(out.contains("\"ok\": true"));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn core_default_fallback_routes_ui_and_input_to_platform_providers() {
    let sandbox = GameSandbox::new("fallback");
    let sock = sandbox.socket("game.sock");
    let a11y = Arc::new(FakeA11y {
        nodes: Mutex::new(vec![UiNode {
            id: 77, parent_id: None, role: "button".into(), name: Some("Continue".into()), value: None,
            rect: Some(Rect { x: 10.0, y: 10.0, width: 90.0, height: 32.0 }),
            states: vec![UiState::Visible, UiState::Enabled], actions: vec!["click".into()],
        }]),
        clicked: Mutex::new(Vec::new()),
    });
    let os_input = Arc::new(FakeOsInput { events: Mutex::new(Vec::new()) });
    let comp = Arc::new(FakeCompositor {
        frames: Mutex::new(flicker_sequence(128, 96, Rect { x: 10.0, y: 10.0, width: 32.0, height: 32.0 }, 4).into()),
        calls: Mutex::new(Vec::new()),
    });
    let providers = CoreProviders {
        accessibility: Some(a11y.clone()), audio: Some(Arc::new(FakeAudio)),
        os_input: Some(os_input.clone()), compositor: Some(comp.clone()), telemetry: None,
    };
    let state = Arc::new(GameDaemonState::new(providers, Arc::new(|_| Some(Box::new(build_mock_adapter(true))))));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let (sock_clone, wav_out) = (sock.clone(), sandbox.file("mock_audio.wav"));

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_clone, false);
        let (c, out) = run_cmd(&tx, &["attach", "mock-1"]);
        assert_eq!(c, 0);
        assert!(out.contains("Continue"));
        assert_eq!(run_cmd(&tx, &["ui", "click", "@s1:t1:e77"]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "key", "W", "--for-ms", "200"]).0, 0);
        let (c, out) = run_cmd(&tx, &["--json", "filmstrip", "--frames", "4"]);
        assert_eq!(c, 0);
        assert!(out.contains("\"flicker\""));
        assert_eq!(run_cmd(&tx, &["shot"]).0, 0);
        let (c, out) = run_cmd(&tx, &["--json", "audio"]);
        assert_eq!(c, 0);
        assert!(out.contains("\"silent\": false"));
        assert_eq!(run_cmd(&tx, &["assert", "audio", "playing"]).0, 0);
        assert_eq!(run_cmd(&tx, &["assert", "audio", "no-clipping"]).0, 0);
        assert_eq!(run_cmd(&tx, &["assert", "audio", "silent"]).0, 1);
        assert_eq!(run_cmd(&tx, &["wait", "--audio", "--timeout", "200"]).0, 0);
        let (c, _) = run_cmd(&tx, &["audio", "capture", "--duration-ms", "100", "--out", &wav_out.to_string_lossy()]);
        assert_eq!(c, 0);
        assert!(std::fs::read(&wav_out).unwrap().starts_with(b"RIFF"));
    })
    .await
    .unwrap();

    assert_eq!(*a11y.clicked.lock().unwrap(), vec![77]);
    assert_eq!(os_input.events.lock().unwrap().len(), 1);
    assert_eq!(comp.calls.lock().unwrap().len(), 5);
}

#[tokio::test]
async fn filmstrip_detects_flicker_and_diff_shot_flags_regression() {
    let sandbox = GameSandbox::new("vis");
    let sock = sandbox.socket("game.sock");
    let strip_file = sandbox.file("strip.png");
    let base_file = sandbox.file("base.png");
    let diff_file = sandbox.file("diff.png");
    let box_rect = Rect { x: 40.0, y: 30.0, width: 24.0, height: 32.0 };

    let mut mock = build_mock_adapter(false);
    for f in flicker_sequence(128, 96, box_rect, 4) {
        mock.frame_queue.push_back(FrameCapture::Rgba { width: f.width, height: f.height, bytes: f.rgba });
    }
    let state = Arc::new(GameDaemonState::new(
        CoreProviders::default(),
        Arc::new(move |_| Some(Box::new(mock.clone()))),
    ));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_clone = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_clone, false);
        assert_eq!(run_cmd(&tx, &["attach", "mock-1"]).0, 0);
        let (c, out) = run_cmd(&tx, &["--json", "filmstrip", "--frames", "4", "--strip-out", &strip_file.to_string_lossy()]);
        assert_eq!(c, 0);
        assert!(out.contains("\"flicker\""));
        assert!(strip_file.is_file());
        assert_eq!(run_cmd(&tx, &["shot", "--out", &base_file.to_string_lossy()]).0, 0);
        assert_eq!(run_cmd(&tx, &["diff-shot", &base_file.to_string_lossy()]).0, 0);
        let alt = solid_frame(128, 96, [200, 10, 10, 255]);
        std::fs::write(&base_file, farsite_core::image_ops::encode_png(&alt).unwrap()).unwrap();
        let (c, _) = run_cmd(&tx, &["diff-shot", &base_file.to_string_lossy(), "--out", &diff_file.to_string_lossy()]);
        assert_eq!(c, 1);
        assert!(diff_file.is_file());
    })
    .await
    .unwrap();
}

fn build_tier1_fixture(base_file: &std::path::Path) -> MockEngineAdapter {
    let mut mock = build_mock_adapter(false);
    mock.snapshot.telemetry.perf.fps = Some(60.0);
    mock.snapshot.telemetry.perf.frame_time_ms = Some(16.6);
    mock.snapshot.telemetry.perf.memory_mb = Some(128.0);
    let base_frame = solid_frame(64, 64, [20, 40, 60, 255]);
    std::fs::write(base_file, farsite_core::image_ops::encode_png(&base_frame).unwrap()).unwrap();
    let mut hud_frame = base_frame.clone();
    for y in 8..24usize {
        for x in 8..24usize {
            let i = (y * 64 + x) * 4;
            hud_frame.rgba[i..i + 4].copy_from_slice(&[240, 20, 20, 255]);
        }
    }
    mock.frame = Some(FrameCapture::Rgba {
        width: hud_frame.width,
        height: hud_frame.height,
        bytes: hud_frame.rgba,
    });
    mock
}

#[tokio::test]
async fn tier1_covers_scene_load_console_record_replay_wait_any_masks_and_perf_asserts() {
    let sandbox = GameSandbox::new("tier1-full");
    let sock = sandbox.socket("game.sock");
    let rec_file = sandbox.file("recorded.json");
    let base_file = sandbox.file("base.png");

    let mock = build_tier1_fixture(&base_file);
    let state = Arc::new(GameDaemonState::new(
        CoreProviders::default(),
        Arc::new(move |_| Some(Box::new(mock.clone()))),
    ));
    let _server = GameDaemonServer::start(&sock, state).await.unwrap();
    let sock_c = sock.clone();

    tokio::task::spawn_blocking(move || {
        let tx = GameSocketTransport::new(&sock_c, false);
        assert_eq!(run_cmd(&tx, &["attach", "mock-1"]).0, 0);

        assert_eq!(run_cmd(&tx, &["scene", "load", "Arena2"]).0, 0);
        let (c, out) = run_cmd(&tx, &["wait", "--scene", "Arena2", "--error", "--any", "--timeout", "300"]);
        assert_eq!(c, 0);
        assert!(out.contains("Arena2"));
        let (c, cons) = run_cmd(&tx, &["--json", "console", "stat fps"]);
        assert_eq!(c, 0);
        assert!(cons.contains("stat fps"));

        // Input recording + all extended input variants + replay
        assert_eq!(run_cmd(&tx, &["input", "record", "start"]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "down", "w"]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "up", "w"]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "type", "hi"]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "move", "10", "20"]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "drag", "10", "20", "40", "50", "--for-ms", "10"]).0, 0);
        assert_eq!(run_cmd(&tx, &["input", "scroll", "0", "-2"]).0, 0);
        assert_eq!(
            run_cmd(&tx, &["input", "gamepad-state", "--axis", "left_x=0.5", "--button", "a", "--for-ms", "10"]).0,
            0
        );
        assert_eq!(run_cmd(&tx, &["input", "record", "stop", &rec_file.to_string_lossy()]).0, 0);
        assert!(rec_file.is_file());
        assert_eq!(run_cmd(&tx, &["input", "replay", &rec_file.to_string_lossy()]).0, 0);

        // Pixel probe + pixel assert + masked diff-shot
        let (c, px) = run_cmd(&tx, &["--json", "probe", "--pixel", "12,12"]);
        assert_eq!(c, 0);
        assert!(px.contains("#f01414ff"));
        assert_eq!(run_cmd(&tx, &["assert", "pixel", "12", "12", "#f01414", "--tolerance", "2"]).0, 0);
        assert_eq!(run_cmd(&tx, &["diff-shot", &base_file.to_string_lossy(), "--mode", "ui"]).0, 1);
        assert_eq!(
            run_cmd(&tx, &["diff-shot", &base_file.to_string_lossy(), "--mode", "ui", "--mask", "8,8,16,16"]).0,
            0
        );

        assert_windowed_perf(&tx);
    })
    .await
    .unwrap();
}

fn assert_windowed_perf(tx: &GameSocketTransport) {
    // Windowed perf & memory assertions
    assert_eq!(run_cmd(tx, &["assert", "frame-time-p95", "25"]).0, 0);
    assert_eq!(run_cmd(tx, &["assert", "hitch-rate", "10", "--threshold-ms", "33.3"]).0, 0);
    assert_eq!(run_cmd(tx, &["assert", "mem-growth", "25", "--max-mb-per-min", "10"]).0, 0);
}
