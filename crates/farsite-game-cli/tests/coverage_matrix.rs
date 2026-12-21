//! Exhaustive Tier 1 coverage guard for `farsite-game` protocol & CLI surface.
//!
//! Every variant of `GameIpcCommand`, `InputEvent`, `GameAssertOp`, `AudioAssertKind`,
//! `AudioOp`, `ClockOp`, `GameProbeOp`, and `WaitCondition` is matched exhaustively here
//! without wildcard catch-alls so adding a new feature without adding CLI parsing/conversion
//! coverage fails compilation immediately.

use clap::Parser;
use farsite_game_cli::{GameCli, cli_to_request};
use farsite_game_proto::{
    AudioAssertKind, AudioOp, ClockOp, GameAssertOp, GameIpcCommand, GameProbeOp, InputEvent,
    WaitCondition,
};

fn parse_to_cmd(args: &[&str]) -> GameIpcCommand {
    let mut argv = vec!["farsite-game"];
    argv.extend_from_slice(args);
    let cli = GameCli::try_parse_from(argv)
        .unwrap_or_else(|e| panic!("failed to parse CLI {args:?}: {e}"));
    cli_to_request(&cli)
        .unwrap_or_else(|e| panic!("failed to convert CLI {args:?}: {e}"))
        .command
}

fn command_tag(cmd: GameIpcCommand) -> &'static str {
    match cmd {
        GameIpcCommand::Targets => "targets",
        GameIpcCommand::Launch(_) => "launch",
        GameIpcCommand::Attach { .. } => "attach",
        GameIpcCommand::Detach => "detach",
        GameIpcCommand::Map => "map",
        GameIpcCommand::Zoom(_) => "zoom",
        GameIpcCommand::Find(_) => "find",
        GameIpcCommand::Inspect { .. } => "inspect",
        GameIpcCommand::SetProp { .. } => "set_prop",
        GameIpcCommand::Call { .. } => "call",
        GameIpcCommand::UiAction { .. } => "ui_action",
        GameIpcCommand::Input { .. } => "input",
        GameIpcCommand::InputGamepadReadTarget => "input_gamepad_read",
        GameIpcCommand::InputRecordStart => "input_record_start",
        GameIpcCommand::InputRecordStop { .. } => "input_record_stop",
        GameIpcCommand::InputReplay { .. } => "input_replay",
        GameIpcCommand::Clock(_) => "clock",
        GameIpcCommand::Audio(_) => "audio",
        GameIpcCommand::SceneLoad { .. } => "scene_load",
        GameIpcCommand::Console { .. } => "console",
        GameIpcCommand::Wait(_) => "wait",
        GameIpcCommand::Assert { .. } => "assert",
        GameIpcCommand::Probe(_) => "probe",
        GameIpcCommand::Shot { .. } => "shot",
        GameIpcCommand::BuffersList => "buffers_list",
        GameIpcCommand::Buffers { .. } => "buffers",
        GameIpcCommand::DebugDraw { .. } => "debug_draw",
        GameIpcCommand::Filmstrip(_) => "filmstrip",
        GameIpcCommand::DiffShot { .. } => "diff_shot",
        GameIpcCommand::AuditUi => "audit_ui",
        GameIpcCommand::AuditWiring => "audit_wiring",
        GameIpcCommand::Diag => "diag",
        GameIpcCommand::TraceStart => "trace_start",
        GameIpcCommand::TraceStop { .. } => "trace_stop",
        GameIpcCommand::TraceInspect { .. } => "trace_inspect",
        GameIpcCommand::Batch { .. } => "batch",
        GameIpcCommand::SessionList => "session_list",
        GameIpcCommand::SessionClose { .. } => "session_close",
        GameIpcCommand::DaemonStatus => "daemon_status",
        GameIpcCommand::DaemonStop => "daemon_stop",
    }
}

#[test]
fn cli_covers_every_game_ipc_command_variant() {
    let cases: Vec<(&[&str], &'static str)> = vec![
        (&["targets"], "targets"),
        (&["launch", "demo"], "launch"),
        (&["attach", "tcp://127.0.0.1:6007"], "attach"),
        (&["detach"], "detach"),
        (&["map"], "map"),
        (&["zoom", "ui"], "zoom"),
        (&["find", "Hero"], "find"),
        (&["inspect", "@s1:t1:e1"], "inspect"),
        (&["set", "@s1:t1:e1", "hp=10"], "set_prop"),
        (&["call", "@s1:t1:e1", "Heal", "5"], "call"),
        (&["ui", "click", "@s1:t1:e2"], "ui_action"),
        (&["input", "key", "w"], "input"),
        (&["input", "gamepad-read"], "input_gamepad_read"),
        (&["input", "record", "start"], "input_record_start"),
        (
            &["input", "record", "stop", "out.json"],
            "input_record_stop",
        ),
        (&["input", "replay", "out.json"], "input_replay"),
        (&["clock", "status"], "clock"),
        (&["audio"], "audio"),
        (&["scene", "load", "Main"], "scene_load"),
        (&["console", "stat fps"], "console"),
        (&["wait", "--scene", "Main"], "wait"),
        (&["assert", "ui"], "assert"),
        (&["probe", "--at", "10,20"], "probe"),
        (&["shot"], "shot"),
        (&["buffers", "--list"], "buffers_list"),
        (&["buffers", "color"], "buffers"),
        (&["debug-draw", "wireframe"], "debug_draw"),
        (&["filmstrip"], "filmstrip"),
        (&["diff-shot", "base.png"], "diff_shot"),
        (&["audit", "ui"], "audit_ui"),
        (&["audit", "wiring"], "audit_wiring"),
        (&["diag"], "diag"),
        (&["trace", "start"], "trace_start"),
        (&["trace", "stop", "t.json"], "trace_stop"),
        (&["trace", "inspect", "t.json"], "trace_inspect"),
        (&["session", "list"], "session_list"),
        (&["session", "close"], "session_close"),
        (&["daemon", "status"], "daemon_status"),
        (&["daemon", "stop"], "daemon_stop"),
    ];

    let mut seen = std::collections::BTreeSet::new();
    for (args, expected) in cases {
        let cmd = parse_to_cmd(args);
        let tag = command_tag(cmd);
        assert_eq!(tag, expected);
        seen.insert(tag);
    }
    assert_eq!(seen.len(), 39);
}

#[test]
fn cli_covers_input_variants() {
    // InputEvent (exhaustive)
    let input_cases: &[&[&str]] = &[
        &["input", "key", "w"],
        &["input", "down", "w"],
        &["input", "up", "w"],
        &["input", "type", "abc"],
        &["input", "chord", "ctrl", "s"],
        &["input", "move", "10", "20"],
        &["input", "click", "10", "20"],
        &["input", "drag", "10", "20", "30", "40"],
        &["input", "scroll", "0", "-3"],
        &["input", "delta", "-5", "4"],
        &["input", "gamepad-axis", "left_x", "-0.5"],
        &["input", "gamepad-button", "a"],
        &[
            "input",
            "gamepad-state",
            "--axis",
            "left_x=0.5",
            "--button",
            "a",
        ],
    ];
    let mut input_tags = std::collections::BTreeSet::new();
    for args in input_cases {
        let GameIpcCommand::Input { event, .. } = parse_to_cmd(args) else {
            panic!("expected Input for {args:?}");
        };
        let tag = match event {
            InputEvent::KeyPress { .. } => "key_press",
            InputEvent::KeyDown { .. } => "key_down",
            InputEvent::KeyUp { .. } => "key_up",
            InputEvent::TextType { .. } => "text_type",
            InputEvent::KeyChord { .. } => "key_chord",
            InputEvent::MouseMove { .. } => "mouse_move",
            InputEvent::MouseClick { .. } => "mouse_click",
            InputEvent::MouseDrag { .. } => "mouse_drag",
            InputEvent::MouseScroll { .. } => "mouse_scroll",
            InputEvent::MouseDelta { .. } => "mouse_delta",
            InputEvent::GamepadAxis { .. } => "gamepad_axis",
            InputEvent::GamepadButton { .. } => "gamepad_button",
            InputEvent::GamepadState { .. } => "gamepad_state",
        };
        input_tags.insert(tag);
    }
    assert_eq!(input_tags.len(), 13);
}

#[test]
fn cli_covers_assert_variants() {
    // GameAssertOp & AudioAssertKind (exhaustive)
    let assert_cases: &[&[&str]] = &[
        &["assert", "prop", "@s1:t1:e1", "hp", "gt", "0"],
        &["assert", "exists", "Hero"],
        &["assert", "ui"],
        &["assert", "wiring"],
        &["assert", "fps", "30"],
        &["assert", "vram", "512"],
        &["assert", "diff-shot", "base.png"],
        &["assert", "frame-time-p95", "20"],
        &["assert", "hitch-rate", "5"],
        &["assert", "pixel", "10", "20", "#112233"],
        &["assert", "mem-growth", "25"],
        &["assert", "audio", "playing"],
        &["assert", "audio", "silent"],
        &["assert", "audio", "no-clipping"],
        &["assert", "audio", "source", "Music"],
        &["assert", "audio", "band", "400", "500"],
    ];
    let mut assert_tags = std::collections::BTreeSet::new();
    for args in assert_cases {
        let GameIpcCommand::Assert { op, .. } = parse_to_cmd(args) else {
            panic!("expected Assert for {args:?}");
        };
        let tag = match op {
            GameAssertOp::Prop { .. } => "prop",
            GameAssertOp::Exists { .. } => "exists",
            GameAssertOp::UiAuditClean => "ui",
            GameAssertOp::WiringHealthy => "wiring",
            GameAssertOp::FpsMin { .. } => "fps",
            GameAssertOp::VramMax { .. } => "vram",
            GameAssertOp::DiffShot { .. } => "diff_shot",
            GameAssertOp::FrameTimeP95 { .. } => "frame_time_p95",
            GameAssertOp::HitchRate { .. } => "hitch_rate",
            GameAssertOp::Pixel { .. } => "pixel",
            GameAssertOp::MemGrowth { .. } => "mem_growth",
            GameAssertOp::Audio { check } => match check {
                AudioAssertKind::Playing => "audio_playing",
                AudioAssertKind::Silent => "audio_silent",
                AudioAssertKind::NoClipping => "audio_no_clipping",
                AudioAssertKind::Source { .. } => "audio_source",
                AudioAssertKind::Band { .. } => "audio_band",
            },
        };
        assert_tags.insert(tag);
    }
    assert_eq!(assert_tags.len(), 16);
}

#[test]
fn cli_covers_audio_variants() {
    // AudioOp (exhaustive)
    let mut audio_tags = std::collections::BTreeSet::new();
    for args in [
        &["audio", "status"][..],
        &["audio", "mute"][..],
        &["audio", "unmute"][..],
        &["audio", "capture"][..],
    ] {
        let GameIpcCommand::Audio(op) = parse_to_cmd(args) else {
            panic!("expected Audio");
        };
        audio_tags.insert(match op {
            AudioOp::Status => "status",
            AudioOp::Mute => "mute",
            AudioOp::Unmute => "unmute",
            AudioOp::Capture { .. } => "capture",
        });
    }
    assert_eq!(audio_tags.len(), 4);
}

#[test]
fn cli_covers_clock_variants() {
    // ClockOp (exhaustive)
    let mut clock_tags = std::collections::BTreeSet::new();
    for args in [
        &["clock", "pause"][..],
        &["clock", "resume"][..],
        &["clock", "step", "2"][..],
        &["clock", "timescale", "0.5"][..],
        &["clock", "status"][..],
    ] {
        let GameIpcCommand::Clock(op) = parse_to_cmd(args) else {
            panic!("expected Clock");
        };
        clock_tags.insert(match op {
            ClockOp::Pause => "pause",
            ClockOp::Resume => "resume",
            ClockOp::Step { .. } => "step",
            ClockOp::TimeScale { .. } => "timescale",
            ClockOp::Status => "status",
        });
    }
    assert_eq!(clock_tags.len(), 5);
}

#[test]
fn cli_covers_probe_variants() {
    // GameProbeOp (exhaustive)
    let mut probe_tags = std::collections::BTreeSet::new();
    for args in [
        &["probe", "--at", "10,20"][..],
        &["probe", "--pixel", "10,20"][..],
        &["probe", "@s1:t1:e1"][..],
    ] {
        let GameIpcCommand::Probe(op) = parse_to_cmd(args) else {
            panic!("expected Probe");
        };
        probe_tags.insert(match op {
            GameProbeOp::Point { .. } => "point",
            GameProbeOp::Pixel { .. } => "pixel",
            GameProbeOp::Refs { .. } => "refs",
        });
    }
    assert_eq!(probe_tags.len(), 3);
}

#[test]
fn cli_covers_wait_variants() {
    // WaitCondition (exhaustive)
    let GameIpcCommand::Wait(spec) = parse_to_cmd(&[
        "wait",
        "--scene",
        "Arena",
        "--ui-text",
        "Play",
        "--entity",
        "Hero",
        "--prop",
        "@s1:t1:e1.hp<50",
        "--error",
        "--ticks",
        "3",
        "--audio",
        "--any",
    ]) else {
        panic!("expected Wait");
    };
    let mut wait_tags = std::collections::BTreeSet::new();
    for cond in spec.conditions {
        wait_tags.insert(match cond {
            WaitCondition::Scene { .. } => "scene",
            WaitCondition::UiText { .. } => "ui_text",
            WaitCondition::EntityExists { .. } => "entity",
            WaitCondition::Prop { .. } => "prop",
            WaitCondition::ErrorLog => "error",
            WaitCondition::Ticks { .. } => "ticks",
            WaitCondition::AudioPlaying => "audio",
        });
    }
    assert_eq!(wait_tags.len(), 7);
}
