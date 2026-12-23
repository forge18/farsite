//! Convert parsed `GameCli` commands into `GameIpcRequest` payloads.

mod inspect;
mod interact;
mod verify;

pub use inspect::parse_scalar_or_json;

use crate::CliError;
use crate::commands::{
    AuditSubcommand, DaemonSubcommand, GameCli, GameCommand, SessionSubcommand, TraceSubcommand,
};
use farsite_game_proto::{
    FindGameQuery, GameIpcCommand, GameIpcRequest, GameRequestOptions, LaunchConfig,
};
use inspect::{parse_ref, parse_zoom_scope};
use interact::{convert_audio, convert_clock, convert_input, convert_scene, convert_ui};
use verify::{
    convert_assert, convert_buffers, convert_diff_shot, convert_filmstrip, convert_probe,
    convert_wait,
};

pub fn cli_to_request(cli: &GameCli) -> Result<GameIpcRequest, CliError> {
    let mut options = GameRequestOptions {
        session: cli.session.clone(),
        engine: cli.engine.map(Into::into),
        framework: cli.framework.map(Into::into),
        ui: cli.ui.map(Into::into),
        language: cli.language.map(Into::into),
        timeout_ms: cli.timeout_ms,
    };
    options.resolve_target().map_err(CliError::Usage)?;
    let command = match &cli.command {
        GameCommand::Targets => GameIpcCommand::Targets,
        GameCommand::Launch {
            target,
            accessibility,
            no_accessibility,
            args,
        } => GameIpcCommand::Launch(LaunchConfig {
            engine: cli.engine.map(Into::into).unwrap_or_default(),
            target_path: target.clone(),
            args: args.clone(),
            enable_accessibility: *accessibility && !*no_accessibility,
        }),
        GameCommand::Attach { target } => GameIpcCommand::Attach {
            target: target.clone(),
        },
        GameCommand::Detach => GameIpcCommand::Detach,
        GameCommand::Map => GameIpcCommand::Map,
        GameCommand::Zoom { scope } => GameIpcCommand::Zoom(parse_zoom_scope(scope)?),
        GameCommand::Find {
            query,
            ui,
            world,
            kind,
            near,
            within,
            in_frustum,
            strict,
            limit,
        } => GameIpcCommand::Find(FindGameQuery {
            query: query.clone(),
            ui_only: *ui,
            world_only: *world,
            kind: kind.clone(),
            near: near.as_deref().map(parse_ref).transpose()?,
            within: *within,
            in_frustum: *in_frustum,
            strict: *strict,
            limit: *limit,
        }),
        GameCommand::Inspect { target } => GameIpcCommand::Inspect {
            target: parse_ref(target)?,
        },
        GameCommand::Set { target, assignment } => {
            let (key, raw_val) = assignment.split_once('=').ok_or_else(|| {
                CliError::Usage(format!("expected key=value assignment, got '{assignment}'"))
            })?;
            GameIpcCommand::SetProp {
                target: parse_ref(target)?,
                key: key.trim().to_string(),
                value: parse_scalar_or_json(raw_val),
            }
        }
        GameCommand::Call {
            target,
            method,
            args,
        } => GameIpcCommand::Call {
            target: target.clone(),
            method: method.clone(),
            args: args.iter().map(|a| parse_scalar_or_json(a)).collect(),
        },
        GameCommand::Ui { op } => convert_ui(op)?,
        GameCommand::Input {
            filmstrip,
            watch,
            op,
        } => convert_input(*filmstrip, watch, op)?,
        GameCommand::Audio { op } => convert_audio(op.as_ref()),
        GameCommand::Clock { op } => convert_clock(op),
        GameCommand::Wait {
            scene,
            ui_text,
            entity,
            props,
            error,
            ticks,
            audio,
            any,
            timeout,
        } => {
            let spec = convert_wait(
                scene.as_ref(),
                ui_text.as_ref(),
                entity.as_ref(),
                props,
                *error,
                *ticks,
                *audio,
                *any,
                *timeout,
            )?;
            options.timeout_ms = Some(options.timeout_ms.unwrap_or(0).max(*timeout));
            GameIpcCommand::Wait(spec)
        }
        GameCommand::Assert { not, op } => convert_assert(*not, op)?,
        GameCommand::Probe {
            refs,
            at,
            pixel,
            padding,
            out,
            base64,
        } => convert_probe(refs, at.as_ref(), pixel.as_ref(), *padding, out.as_ref(), *base64)?,
        GameCommand::Shot {
            annotate,
            target,
            format,
            out,
            base64,
        } => GameIpcCommand::Shot {
            annotate: *annotate,
            target: target.as_deref().map(parse_ref).transpose()?,
            format: (*format).into(),
            out: out.clone(),
            base64: *base64,
        },
        GameCommand::Buffers { list, kinds } => convert_buffers(*list, kinds)?,
        GameCommand::DebugDraw { mode } => GameIpcCommand::DebugDraw {
            mode: (*mode).into(),
        },
        GameCommand::Filmstrip {
            duration_ms,
            duration,
            frames,
            roi,
            target,
            strip_out,
        } => convert_filmstrip(
            *duration_ms,
            duration.as_ref(),
            *frames,
            roi.as_ref(),
            target.as_ref(),
            strip_out.as_ref(),
        )?,
        GameCommand::DiffShot {
            baseline,
            crisp_ui,
            mode,
            threshold,
            masks,
            out,
            base64,
        } => convert_diff_shot(
            baseline,
            *crisp_ui,
            *mode,
            *threshold,
            masks,
            out.as_ref(),
            *base64,
        )?,
        GameCommand::Scene { op } => convert_scene(op),
        GameCommand::Console { command } => GameIpcCommand::Console {
            command: command.join(" "),
        },
        GameCommand::Audit { op } => match op {
            AuditSubcommand::Ui => GameIpcCommand::AuditUi,
            AuditSubcommand::Wiring => GameIpcCommand::AuditWiring,
        },
        GameCommand::Diag => GameIpcCommand::Diag,
        GameCommand::Trace { op } => match op {
            TraceSubcommand::Start => GameIpcCommand::TraceStart,
            TraceSubcommand::Stop { out } => GameIpcCommand::TraceStop { out: out.clone() },
            TraceSubcommand::Inspect { file, failures } => GameIpcCommand::TraceInspect {
                file: file.clone(),
                failures_only: *failures,
            },
        },
        GameCommand::Session { op } => match op {
            SessionSubcommand::List => GameIpcCommand::SessionList,
            SessionSubcommand::Close { name } => {
                GameIpcCommand::SessionClose { name: name.clone() }
            }
        },
        GameCommand::Daemon { op } => match op {
            Some(DaemonSubcommand::Status) => GameIpcCommand::DaemonStatus,
            Some(DaemonSubcommand::Stop) => GameIpcCommand::DaemonStop,
            None => {
                return Err(CliError::Usage(
                    "daemon server mode is handled directly".into(),
                ));
            }
        },
        GameCommand::Batch { .. }
        | GameCommand::Skill { .. }
        | GameCommand::Sdk { .. }
        | GameCommand::Doctor { .. }
        | GameCommand::Setup { .. } => {
            return Err(CliError::Usage("command is handled directly by CLI".into()));
        }
    };
    Ok(GameIpcRequest { options, command })
}

#[cfg(test)]
mod tests {
    use super::cli_to_request;
    use crate::commands::GameCli;
    use clap::Parser;
    use farsite_game_proto::{GameAssertOp, GameIpcCommand, GameProbeOp, InputEvent};

    fn parse_cmd(args: &[&str]) -> GameIpcCommand {
        let mut full = vec!["farsite-game"];
        full.extend_from_slice(args);
        let cli = GameCli::try_parse_from(full).expect("CLI should parse");
        cli_to_request(&cli)
            .expect("command should convert")
            .command
    }

    #[test]
    fn new_input_cli_commands_convert_to_expected_ipc_payloads() {
        assert!(matches!(
            parse_cmd(&["input", "down", "w"]),
            GameIpcCommand::Input { event: InputEvent::KeyDown { ref key }, .. } if key == "w"
        ));
        assert!(matches!(
            parse_cmd(&["input", "up", "w"]),
            GameIpcCommand::Input { event: InputEvent::KeyUp { ref key }, .. } if key == "w"
        ));
        assert!(matches!(
            parse_cmd(&["input", "type", "hello"]),
            GameIpcCommand::Input { event: InputEvent::TextType { ref text }, .. } if text == "hello"
        ));
        assert!(matches!(
            parse_cmd(&["input", "move", "100", "200"]),
            GameIpcCommand::Input { event: InputEvent::MouseMove { x, y }, .. }
                if (x - 100.0).abs() < 0.01 && (y - 200.0).abs() < 0.01
        ));
        assert!(matches!(
            parse_cmd(&["input", "drag", "10", "20", "80", "90", "--for-ms", "250"]),
            GameIpcCommand::Input {
                event: InputEvent::MouseDrag {
                    duration_ms: Some(250),
                    ..
                },
                ..
            }
        ));
        assert!(matches!(
            parse_cmd(&["input", "scroll", "0", "-3"]),
            GameIpcCommand::Input { event: InputEvent::MouseScroll { dy, .. }, .. }
                if (dy + 3.0).abs() < 0.01
        ));
    }

    #[test]
    fn new_scene_probe_and_perf_assert_cli_commands_convert() {
        assert!(matches!(
            parse_cmd(&["scene", "load", "res://Main.tscn"]),
            GameIpcCommand::SceneLoad { ref path } if path == "res://Main.tscn"
        ));
        assert!(matches!(
            parse_cmd(&["console", "stat fps"]),
            GameIpcCommand::Console { ref command } if command == "stat fps"
        ));
        assert!(matches!(
            parse_cmd(&["probe", "--pixel", "32,64"]),
            GameIpcCommand::Probe(GameProbeOp::Pixel { x: 32, y: 64 })
        ));
        assert!(matches!(
            parse_cmd(&["diff-shot", "base.png", "--mask", "0,0,100,40"]),
            GameIpcCommand::DiffShot { ref masks, .. } if masks.len() == 1
        ));
        assert!(matches!(
            parse_cmd(&["assert", "frame-time-p95", "16.7"]),
            GameIpcCommand::Assert { op: GameAssertOp::FrameTimeP95 { max_ms }, .. }
                if (max_ms - 16.7).abs() < 0.01
        ));
        assert!(matches!(
            parse_cmd(&["assert", "hitch-rate", "5"]),
            GameIpcCommand::Assert { op: GameAssertOp::HitchRate { max_pct, .. }, .. }
                if (max_pct - 5.0).abs() < 0.01
        ));
    }

    #[test]
    fn new_gamepad_pixel_mem_and_audio_band_cli_commands_convert() {
        assert!(matches!(
            parse_cmd(&["input", "gamepad-state", "--axis", "left_x=0.75", "--button", "a", "--for-ms", "120"]),
            GameIpcCommand::Input {
                event: InputEvent::GamepadState { ref axes, ref buttons, duration_ms: Some(120) },
                ..
            } if axes.len() == 1 && axes[0].0 == "left_x" && buttons == &vec!["a".to_string()]
        ));
        assert!(matches!(
            parse_cmd(&["assert", "pixel", "10", "20", "#385f61", "--tolerance", "6"]),
            GameIpcCommand::Assert { op: GameAssertOp::Pixel { x: 10, y: 20, ref hex, tolerance: 6 }, .. } if hex == "#385f61"
        ));
        assert!(matches!(
            parse_cmd(&["assert", "mem-growth", "25", "--max-mb-per-min", "10"]),
            GameIpcCommand::Assert { op: GameAssertOp::MemGrowth { max_mb, max_mb_per_min: Some(slope) }, .. }
                if (max_mb - 25.0).abs() < 0.01 && (slope - 10.0).abs() < 0.01
        ));
        assert!(matches!(
            parse_cmd(&["assert", "audio", "band", "400", "500", "--min-db", "-20"]),
            GameIpcCommand::Assert { op: GameAssertOp::Audio { check: farsite_game_proto::AudioAssertKind::Band { min_hz, max_hz, min_db, .. } }, .. }
                if (min_hz - 400.0).abs() < 0.01 && (max_hz - 500.0).abs() < 0.01 && (min_db + 20.0).abs() < 0.01
        ));
    }
}
