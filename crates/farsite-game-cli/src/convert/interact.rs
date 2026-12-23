//! CLI-to-IPC conversion for interaction commands (UI, input, audio, clock, scene).

use super::inspect::parse_ref;
use crate::CliError;
use crate::commands::{
    AudioSubcommand, ClockSubcommand, InputRecordSubcommand, InputSubcommand, SceneSubcommand,
    UiSubcommand,
};
use farsite_game_proto::{AudioOp, ClockOp, GameIpcCommand, InputEvent, UiActionOp};

pub(super) fn convert_ui(op: &UiSubcommand) -> Result<GameIpcCommand, CliError> {
    Ok(match op {
        UiSubcommand::Click { target } => GameIpcCommand::UiAction {
            target: parse_ref(target)?,
            op: UiActionOp::Click,
        },
        UiSubcommand::Focus { target } => GameIpcCommand::UiAction {
            target: parse_ref(target)?,
            op: UiActionOp::Focus,
        },
        UiSubcommand::Set { target, value } => GameIpcCommand::UiAction {
            target: parse_ref(target)?,
            op: UiActionOp::SetValue {
                value: value.clone(),
            },
        },
    })
}

pub(super) fn convert_input(
    filmstrip: bool,
    watch: &[String],
    op: &InputSubcommand,
) -> Result<GameIpcCommand, CliError> {
    match op {
        InputSubcommand::Record { op } => {
            if filmstrip || !watch.is_empty() {
                return Err(CliError::Usage(
                    "--filmstrip and --watch are not supported on 'input record'".into(),
                ));
            }
            Ok(match op {
                InputRecordSubcommand::Start => GameIpcCommand::InputRecordStart,
                InputRecordSubcommand::Stop { out } => {
                    GameIpcCommand::InputRecordStop { out: out.clone() }
                }
            })
        }
        InputSubcommand::GamepadRead => {
            if filmstrip || !watch.is_empty() {
                return Err(CliError::Usage(
                    "--filmstrip and --watch are not supported on 'input gamepad-read'".into(),
                ));
            }
            Ok(GameIpcCommand::InputGamepadReadTarget)
        }
        InputSubcommand::Replay { file } => {
            if filmstrip || !watch.is_empty() {
                return Err(CliError::Usage(
                    "--filmstrip and --watch are not supported on 'input replay'".into(),
                ));
            }
            Ok(GameIpcCommand::InputReplay { file: file.clone() })
        }
        other => Ok(GameIpcCommand::Input {
            event: convert_input_event(other)?,
            filmstrip: filmstrip.then(farsite_game_proto::FilmstripOptions::default),
            watch: watch.to_vec(),
        }),
    }
}

fn convert_input_event(op: &InputSubcommand) -> Result<InputEvent, CliError> {
    Ok(match op {
        InputSubcommand::Key { key, for_ms } => InputEvent::KeyPress {
            key: key.clone(),
            duration_ms: *for_ms,
        },
        InputSubcommand::Hold { key, for_ms } => InputEvent::KeyPress {
            key: key.clone(),
            duration_ms: Some(*for_ms),
        },
        InputSubcommand::Down { key } => InputEvent::KeyDown { key: key.clone() },
        InputSubcommand::Up { key } => InputEvent::KeyUp { key: key.clone() },
        InputSubcommand::Type { text } => InputEvent::TextType { text: text.clone() },
        InputSubcommand::Chord { keys, for_ms } => InputEvent::KeyChord {
            keys: keys.clone(),
            duration_ms: *for_ms,
        },
        InputSubcommand::Click { x, y, button } => InputEvent::MouseClick {
            x: *x,
            y: *y,
            button: button.clone(),
        },
        InputSubcommand::Move { x, y } => InputEvent::MouseMove { x: *x, y: *y },
        InputSubcommand::Drag {
            from_x,
            from_y,
            to_x,
            to_y,
            button,
            for_ms,
        } => InputEvent::MouseDrag {
            from_x: *from_x,
            from_y: *from_y,
            to_x: *to_x,
            to_y: *to_y,
            button: button.clone(),
            duration_ms: *for_ms,
        },
        InputSubcommand::Scroll { dx, dy, x, y } => InputEvent::MouseScroll {
            dx: *dx,
            dy: *dy,
            x: *x,
            y: *y,
        },
        InputSubcommand::Delta { dx, dy } => InputEvent::MouseDelta { dx: *dx, dy: *dy },
        InputSubcommand::GamepadAxis {
            axis,
            value,
            for_ms,
        } => InputEvent::GamepadAxis {
            axis: axis.clone(),
            value: *value,
            duration_ms: *for_ms,
        },
        InputSubcommand::GamepadButton { button, for_ms } => InputEvent::GamepadButton {
            button: button.clone(),
            duration_ms: *for_ms,
        },
        InputSubcommand::GamepadState {
            axes,
            buttons,
            for_ms,
        } => {
            let mut parsed_axes = Vec::with_capacity(axes.len());
            for raw in axes {
                let Some((k, v)) = raw.split_once('=') else {
                    return Err(CliError::Usage(format!(
                        "invalid --axis '{raw}': expected axis=value"
                    )));
                };
                let val = v
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| CliError::Usage(format!("invalid --axis number '{v}'")))?;
                parsed_axes.push((k.trim().to_string(), val));
            }
            InputEvent::GamepadState {
                axes: parsed_axes,
                buttons: buttons.clone(),
                duration_ms: *for_ms,
            }
        }
        InputSubcommand::Record { .. }
        | InputSubcommand::Replay { .. }
        | InputSubcommand::GamepadRead => unreachable!(),
    })
}

pub(super) fn convert_audio(op: Option<&AudioSubcommand>) -> GameIpcCommand {
    GameIpcCommand::Audio(match op {
        None | Some(AudioSubcommand::Status) => AudioOp::Status,
        Some(AudioSubcommand::Mute) => AudioOp::Mute,
        Some(AudioSubcommand::Unmute) => AudioOp::Unmute,
        Some(AudioSubcommand::Capture {
            duration_ms,
            out,
            base64,
        }) => AudioOp::Capture {
            duration_ms: *duration_ms,
            out: out.clone(),
            base64: *base64,
        },
    })
}

pub(super) fn convert_clock(op: &ClockSubcommand) -> GameIpcCommand {
    GameIpcCommand::Clock(match op {
        ClockSubcommand::Pause => ClockOp::Pause,
        ClockSubcommand::Resume => ClockOp::Resume,
        ClockSubcommand::Step { frames } => ClockOp::Step { frames: *frames },
        ClockSubcommand::Timescale { scale } => ClockOp::TimeScale { scale: *scale },
        ClockSubcommand::Status => ClockOp::Status,
    })
}

pub(super) fn convert_scene(op: &SceneSubcommand) -> GameIpcCommand {
    match op {
        SceneSubcommand::Load { path } => GameIpcCommand::SceneLoad { path: path.clone() },
    }
}
