//! End-to-end CLI -> Daemon -> FrameworkAdapter tests for SDL3, Raylib, and MonoGame.

mod common;

use clap::Parser;
use common::{InProcessTransport, StubComp, run_cli};
use farsite_game_cli::{GameCli, GameDaemonTransport, cli_to_request};
use farsite_game_daemon::CoreProviders;
use farsite_game_platform::{AudioCaptureProvider, OsInputProvider};
use farsite_game_proto::{
    DiagnosticCode, GameFrameworkKind, GameIpcResponse, GameLanguageKind, GameUiKind, InputEvent,
};
use farsite_game_testkit::GameSandbox;
use std::sync::{Arc, Mutex};

struct StubInput(Mutex<Vec<InputEvent>>);
impl OsInputProvider for StubInput {
    fn send_input(&self, _pid: Option<u32>, ev: &InputEvent) -> Result<(), farsite_game_proto::GameDiagnostic> {
        self.0.lock().unwrap().push(ev.clone());
        Ok(())
    }
}

struct StubAudio;
impl AudioCaptureProvider for StubAudio {
    fn capture_process_audio(&self, _pid: u32, _ms: u64) -> Result<farsite_game_adapter::AudioCapture, farsite_game_proto::GameDiagnostic> {
        let samples: Vec<f32> = (0..480)
            .map(|i| 0.3 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 48_000.0).sin())
            .collect();
        let snapshot = farsite_game_proto::AudioSnapshot::from_pcm_f32(&samples, "stub_loopback");
        let wav = farsite_game_proto::encode_wav_pcm16(&samples, 48_000, 1);
        Ok(farsite_game_adapter::AudioCapture { sample_rate: 48_000, channels: 1, samples, wav_bytes: Some(wav), snapshot })
    }
}

fn hold_script(sb: &GameSandbox, tag: &str, body: &str) -> String {
    let fifo = sb.file(&format!("{tag}.fifo"));
    format!("mkfifo '{}'; {body}; read _ < '{}'", fifo.display(), fifo.display())
}

fn diag_until_log(tx: &InProcessTransport, session: &str, needle: &str) -> serde_json::Value {
    for _ in 0..50_000 {
        let (code, out) = run_cli(tx, &["farsite-game", "--session", session, "--json", "diag"]);
        assert_eq!(code, 0, "diag failed: {out}");
        let val = serde_json::from_str::<serde_json::Value>(&out).unwrap()["value"].clone();
        if val["logs"]
            .as_array()
            .is_some_and(|ls| ls.iter().any(|l| l["message"].as_str().unwrap_or("").contains(needle)))
        {
            return val;
        }
        std::thread::yield_now();
    }
    panic!("session '{session}' never emitted log containing '{needle}'");
}

#[test]
fn daemon_rejects_invalid_engine_framework_ui_language_combinations() {
    let tx = InProcessTransport::with_providers(CoreProviders::default());
    let base = GameCli::try_parse_from(["farsite-game", "targets"]).unwrap();

    for (engine, fw, ui, lang) in [
        (None, Some(GameFrameworkKind::Raylib), Some(GameUiKind::ImGui), None),
        (None, None, None, Some(GameLanguageKind::Rust)),
        (Some(farsite_game_proto::GameEngineKind::Godot), Some(GameFrameworkKind::Sdl3), Some(GameUiKind::RmlUi), Some(GameLanguageKind::Cpp)),
    ] {
        let mut req = cli_to_request(&base).unwrap();
        req.options.engine = engine;
        req.options.framework = fw;
        req.options.ui = ui;
        req.options.language = lang;
        let resp = tx.send(&req).unwrap();
        assert!(matches!(resp, GameIpcResponse::Error { ref diagnostic } if diagnostic.code == DiagnosticCode::InvalidQuery));
    }
}

#[test]
fn launch_rejects_directories_without_invoking_build_tools() {
    let tx = InProcessTransport::with_providers(CoreProviders::default());
    let sb = GameSandbox::new("dirrej");
    let proj = sb.dir("rust_proj");
    std::fs::write(proj.join("Cargo.toml"), "[package]\nname=\"demo\"\n").unwrap();

    let (code, out) = run_cli(
        &tx,
        &["farsite-game", "--session", "dir-rej", "--framework", "raylib", "--ui", "custom", "--language", "rust", "--json", "launch", proj.to_str().unwrap()],
    );
    assert_ne!(code, 0);
    assert!(out.contains("build the game first"), "got: {out}");
}

#[test]
fn raylib_framework_adapter_launch_diag_and_actionable_unsupported_errors() {
    let tx = InProcessTransport::with_providers(CoreProviders::default());
    let sb = GameSandbox::new("rle2e");
    let script = hold_script(
        &sb,
        "rl",
        "echo 'INFO: Initializing raylib 5.5'; echo 'INFO:     > Screen size:  960 x 540'; echo 'WARNING: test warning'; echo \"INFO: dn=$DOTNET_EnableDiagnostics\"",
    );
    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "rl-e2e", "--framework", "raylib", "--ui", "imgui", "--language", "csharp", "--json", "launch", "/bin/sh", "--", "-c", &script]).0,
        0
    );

    let val = diag_until_log(&tx, "rl-e2e", "dn=1");
    assert_eq!((val["framework"].as_str(), val["ui"].as_str(), val["language"].as_str()), (Some("raylib"), Some("imgui"), Some("csharp")));
    assert_eq!(val["viewport"], serde_json::json!([960, 540]));
    assert_eq!(val["runtime_metadata"]["framework_version"], "5.5");

    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "rl-e2e", "--json", "clock", "status"]).0, 0);
    let (pc, pout) = run_cli(&tx, &["farsite-game", "--session", "rl-e2e", "--json", "clock", "pause"]);
    assert_ne!(pc, 0);
    assert!(pout.contains("Raylib") && pout.contains("ui=imgui") && pout.contains("farsite-game sdk install --language csharp"));

    let (dc, dout) = run_cli(&tx, &["farsite-game", "--session", "rl-e2e", "--json", "debug-draw", "wireframe"]);
    assert_ne!(dc, 0);
    assert!(dout.contains("Raylib"));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "rl-e2e", "detach"]).0, 0);
}

#[test]
fn sdl3_and_monogame_launch_set_official_zero_injection_env_and_parse_logs() {
    let tx = InProcessTransport::with_providers(CoreProviders::default());
    let sb = GameSandbox::new("sdlmg");

    let sdl_script = hold_script(&sb, "sdl", "echo \"INFO: SDL_LOGGING=$SDL_LOGGING RUST_BACKTRACE=$RUST_BACKTRACE\"; echo 'INFO: Created renderer: metal'");
    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "sdl3-e2e", "--framework", "sdl3", "--ui", "rmlui", "--language", "rust", "--json", "launch", "/bin/sh", "--", "-c", &sdl_script]).0,
        0
    );
    let sdl = diag_until_log(&tx, "sdl3-e2e", "Created renderer: metal");
    assert_eq!(sdl["runtime_metadata"]["renderer"], "metal");
    assert!(sdl["logs"].as_array().unwrap().iter().any(|l| {
        let m = l["message"].as_str().unwrap_or("");
        m.contains("SDL_LOGGING=*=info") && m.contains("RUST_BACKTRACE=1")
    }));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "sdl3-e2e", "detach"]).0, 0);

    let mg_script = hold_script(&sb, "mg", "echo \"INFO: diag=$DOTNET_EnableDiagnostics\"; echo 'Unhandled exception. System.InvalidOperationException: boom' >&2");
    assert_eq!(
        run_cli(&tx, &["farsite-game", "--session", "mg-e2e", "--framework", "monogame", "--ui", "custom", "--language", "csharp", "--json", "launch", "/bin/sh", "--", "-c", &mg_script]).0,
        0
    );
    let mg = diag_until_log(&tx, "mg-e2e", "InvalidOperationException");
    assert!(mg["logs"].as_array().unwrap().iter().any(|l| l["message"].as_str().unwrap_or("").contains("diag=1")));
    assert!(mg["logs"].as_array().unwrap().iter().any(|l| l["level"] == "error" && l["message"].as_str().unwrap_or("").contains("InvalidOperationException")));
    assert_eq!(run_cli(&tx, &["farsite-game", "--session", "mg-e2e", "detach"]).0, 0);
}

fn verify_core_framework_flow(
    tx: &InProcessTransport,
    input: &StubInput,
    sb: &GameSandbox,
    spec: (&str, &str, &str, &str, &str, &str),
) {
    let (session, fw, ui, lang, body, expected_env) = spec;
    let before = input.0.lock().unwrap().len();
    let script = hold_script(sb, session, body);
    assert_eq!(
        run_cli(tx, &["farsite-game", "--session", session, "--framework", fw, "--ui", ui, "--language", lang, "--json", "launch", "/bin/sh", "--", "-c", &script]).0,
        0
    );

    let shot = sb.file(&format!("{session}.png"));
    assert_eq!(run_cli(tx, &["farsite-game", "--session", session, "--json", "shot", "--out", shot.to_str().unwrap()]).0, 0);
    assert!(shot.is_file());

    let (pc, pout) = run_cli(tx, &["farsite-game", "--session", session, "--json", "probe", "--pixel", "10,10"]);
    assert_eq!(pc, 0);
    assert!(pout.contains("40") && pout.contains("120") && pout.contains("200"));

    assert_eq!(run_cli(tx, &["farsite-game", "--session", session, "--json", "input", "key", "W", "--for-ms", "10"]).0, 0);
    assert!(input.0.lock().unwrap().len() > before);

    let (ac, aout) = run_cli(tx, &["farsite-game", "--session", session, "--json", "audio"]);
    assert_eq!(ac, 0);
    assert!(aout.contains("stub_loopback"));

    let val = diag_until_log(tx, session, expected_env);
    assert_eq!((val["framework"].as_str(), val["ui"].as_str(), val["language"].as_str()), (Some(fw), Some(ui), Some(lang)));
    assert_eq!(run_cli(tx, &["farsite-game", "--session", session, "detach"]).0, 0);
}

#[test]
fn all_three_frameworks_support_shot_pixel_probe_input_audio_and_language_env_e2e() {
    let input = Arc::new(StubInput(Mutex::new(Vec::new())));
    let providers = CoreProviders {
        compositor: Some(Arc::new(StubComp::default())),
        os_input: Some(input.clone()),
        audio: Some(Arc::new(StubAudio)),
        telemetry: Some(farsite_game_platform::native_process_telemetry_provider()),
        ..CoreProviders::default()
    };
    let tx = InProcessTransport::with_providers(providers);
    let sb = GameSandbox::new("all3");

    for case in [
        ("sdl3-py", "sdl3", "rmlui", "python", "echo \"INFO: env=$SDL_LOGGING|$PYTHONUNBUFFERED|$PYTHONFAULTHANDLER\"", "env=*=info|1|1"),
        ("raylib-go", "raylib", "raygui", "go", "echo \"INFO: env=$GOTRACEBACK\"", "env=all"),
        ("monogame-cs", "monogame", "myra", "csharp", "echo \"INFO: env=$SDL_LOGGING|$DOTNET_EnableDiagnostics\"", "env=*=info|1"),
        ("libgdx-java", "libgdx", "scene2d", "java", "echo '[INFO] libGDX 1.13.0 ready'", "libGDX 1.13.0 ready"),
        ("love-lua", "love", "custom", "lua", "echo \"LOVE 11.5 sdl=$SDL_LOGGING\"", "sdl=*=info"),
        ("sfml-cpp", "sfml", "imgui", "cpp", "echo 'SFML 3.0.0 OpenGL 4.1'", "SFML 3.0.0"),
        ("fna-cs", "fna", "myra", "csharp", "echo \"FNA 25.02 env=$SDL_LOGGING|$DOTNET_EnableDiagnostics\"", "env=*=info|1"),
        ("pygame-py", "pygame", "pygame_gui", "python", "echo \"pygame 2.6.1 env=$SDL_LOGGING|$PYTHONUNBUFFERED\"", "env=*=info|1"),
        ("cocos-cpp", "cocos2dx", "cocos-ui", "cpp", "echo 'cocos2d: cocos2d-x-4.0 ready'", "cocos2d-x-4.0"),
        ("renpy-py", "renpy", "renpy-screens", "python", "echo \"Ren'Py 8.3.4 env=$SDL_LOGGING|$PYTHONUNBUFFERED\"", "env=*=info|1"),
    ] {
        verify_core_framework_flow(&tx, &input, &sb, case);
    }
}
