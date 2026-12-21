//! Convert parsed `GameCli` commands into `GameIpcRequest` payloads.

use crate::CliError;
use crate::commands::{
    AssertAudioSubcommand, AssertSubcommand, AudioSubcommand, AuditSubcommand, CliDiffMode,
    ClockSubcommand, DaemonSubcommand, GameCli, GameCommand, InputRecordSubcommand,
    InputSubcommand, SceneSubcommand, SessionSubcommand, TraceSubcommand, UiSubcommand,
};
use farsite_game_proto::{
    AudioAssertKind, AudioOp, BufferKind, ClockOp, CompareOp, EntityRef, FindGameQuery,
    GameAssertOp, GameIpcCommand, GameIpcRequest, GameProbeOp, GameRequestOptions, InputEvent,
    LaunchConfig, Rect, UiActionOp, WaitCondition, WaitGameSpec, ZoomScope,
};
use serde_json::Value;

pub fn cli_to_request(cli: &GameCli) -> Result<GameIpcRequest, CliError> {
    let mut options = GameRequestOptions {
        session: cli.session.clone(),
        engine: cli.engine.map(Into::into),
        timeout_ms: cli.timeout_ms,
    };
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
        GameCommand::Ui { op } => match op {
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
        },
        GameCommand::Input {
            filmstrip,
            watch,
            op,
        } => match op {
            InputSubcommand::Record { op } => {
                if *filmstrip || !watch.is_empty() {
                    return Err(CliError::Usage(
                        "--filmstrip and --watch are not supported on 'input record'".into(),
                    ));
                }
                match op {
                    InputRecordSubcommand::Start => GameIpcCommand::InputRecordStart,
                    InputRecordSubcommand::Stop { out } => {
                        GameIpcCommand::InputRecordStop { out: out.clone() }
                    }
                }
            }
            InputSubcommand::GamepadRead => {
                if *filmstrip || !watch.is_empty() {
                    return Err(CliError::Usage(
                        "--filmstrip and --watch are not supported on 'input gamepad-read'".into(),
                    ));
                }
                GameIpcCommand::InputGamepadReadTarget
            }
            InputSubcommand::Replay { file } => {
                if *filmstrip || !watch.is_empty() {
                    return Err(CliError::Usage(
                        "--filmstrip and --watch are not supported on 'input replay'".into(),
                    ));
                }
                GameIpcCommand::InputReplay { file: file.clone() }
            }
            other => GameIpcCommand::Input {
                event: match other {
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
                    InputSubcommand::Delta { dx, dy } => {
                        InputEvent::MouseDelta { dx: *dx, dy: *dy }
                    }
                    InputSubcommand::GamepadAxis {
                        axis,
                        value,
                        for_ms,
                    } => InputEvent::GamepadAxis {
                        axis: axis.clone(),
                        value: *value,
                        duration_ms: *for_ms,
                    },
                    InputSubcommand::GamepadButton { button, for_ms } => {
                        InputEvent::GamepadButton {
                            button: button.clone(),
                            duration_ms: *for_ms,
                        }
                    }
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
                            let val = v.trim().parse::<f32>().map_err(|_| {
                                CliError::Usage(format!("invalid --axis number '{v}'"))
                            })?;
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
                    | InputSubcommand::GamepadRead => {
                        unreachable!()
                    }
                },
                filmstrip: filmstrip.then(farsite_game_proto::FilmstripOptions::default),
                watch: watch.clone(),
            },
        },
        GameCommand::Audio { op } => GameIpcCommand::Audio(match op {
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
        }),
        GameCommand::Clock { op } => GameIpcCommand::Clock(match op {
            ClockSubcommand::Pause => ClockOp::Pause,
            ClockSubcommand::Resume => ClockOp::Resume,
            ClockSubcommand::Step { frames } => ClockOp::Step { frames: *frames },
            ClockSubcommand::Timescale { scale } => ClockOp::TimeScale { scale: *scale },
            ClockSubcommand::Status => ClockOp::Status,
        }),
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
            let mut conditions = Vec::new();
            if let Some(name) = scene {
                conditions.push(WaitCondition::Scene { name: name.clone() });
            }
            if let Some(text) = ui_text {
                conditions.push(WaitCondition::UiText { text: text.clone() });
            }
            if let Some(name) = entity {
                conditions.push(WaitCondition::EntityExists { name: name.clone() });
            }
            for expr in props {
                conditions.push(parse_wait_prop_expr(expr)?);
            }
            if *error {
                conditions.push(WaitCondition::ErrorLog);
            }
            if let Some(count) = ticks {
                conditions.push(WaitCondition::Ticks { count: *count });
            }
            if *audio {
                conditions.push(WaitCondition::AudioPlaying);
            }
            if conditions.is_empty() {
                return Err(CliError::Usage(
                    "wait requires at least one condition".into(),
                ));
            }
            if *timeout > 120_000 {
                return Err(CliError::Usage(
                    "wait --timeout exceeds maximum 120000ms".into(),
                ));
            }
            options.timeout_ms = Some(options.timeout_ms.unwrap_or(0).max(*timeout));
            GameIpcCommand::Wait(WaitGameSpec {
                conditions,
                any: *any,
                timeout_ms: *timeout,
            })
        }
        GameCommand::Assert { not, op } => GameIpcCommand::Assert {
            negate: *not,
            op: match op {
                AssertSubcommand::Prop {
                    target,
                    key,
                    cmp,
                    value,
                } => GameAssertOp::Prop {
                    target: parse_ref(target)?,
                    key: key.clone(),
                    op: (*cmp).into(),
                    value: parse_scalar_or_json(value),
                },
                AssertSubcommand::Exists { query, ui } => GameAssertOp::Exists {
                    query: query.clone(),
                    ui_only: *ui,
                },
                AssertSubcommand::Ui => GameAssertOp::UiAuditClean,
                AssertSubcommand::Wiring => GameAssertOp::WiringHealthy,
                AssertSubcommand::Fps { min } => GameAssertOp::FpsMin { min_fps: *min },
                AssertSubcommand::Vram { max_mb } => GameAssertOp::VramMax { max_mb: *max_mb },
                AssertSubcommand::FrameTimeP95 { max_ms } => {
                    GameAssertOp::FrameTimeP95 { max_ms: *max_ms }
                }
                AssertSubcommand::HitchRate {
                    max_pct,
                    threshold_ms,
                } => GameAssertOp::HitchRate {
                    max_pct: *max_pct,
                    threshold_ms: *threshold_ms,
                },
                AssertSubcommand::Pixel {
                    x,
                    y,
                    hex,
                    tolerance,
                } => GameAssertOp::Pixel {
                    x: *x,
                    y: *y,
                    hex: hex.clone(),
                    tolerance: *tolerance,
                },
                AssertSubcommand::MemGrowth {
                    max_mb,
                    max_mb_per_min,
                } => GameAssertOp::MemGrowth {
                    max_mb: *max_mb,
                    max_mb_per_min: *max_mb_per_min,
                },
                AssertSubcommand::DiffShot {
                    baseline,
                    crisp_ui,
                    mode,
                    threshold,
                    masks,
                } => {
                    let parsed_masks: Result<Vec<_>, _> =
                        masks.iter().map(|m| parse_roi_rect(m)).collect();
                    GameAssertOp::DiffShot {
                        baseline: baseline.clone(),
                        crisp_ui: *crisp_ui || matches!(mode, Some(CliDiffMode::CrispUi)),
                        threshold: *threshold,
                        masks: parsed_masks?,
                    }
                }
                AssertSubcommand::Audio { check } => GameAssertOp::Audio {
                    check: match check {
                        AssertAudioSubcommand::Playing => AudioAssertKind::Playing,
                        AssertAudioSubcommand::Silent => AudioAssertKind::Silent,
                        AssertAudioSubcommand::NoClipping => AudioAssertKind::NoClipping,
                        AssertAudioSubcommand::Source { name } => {
                            AudioAssertKind::Source { name: name.clone() }
                        }
                        AssertAudioSubcommand::Band {
                            min_hz,
                            max_hz,
                            min_db,
                            duration_ms,
                        } => AudioAssertKind::Band {
                            min_hz: *min_hz,
                            max_hz: *max_hz,
                            min_db: *min_db,
                            duration_ms: *duration_ms,
                        },
                    },
                },
            },
        },
        GameCommand::Probe {
            refs,
            at,
            pixel,
            padding,
            out,
            base64,
        } => {
            let op = if let Some(px) = pixel {
                let (xs, ys) = px
                    .split_once(',')
                    .ok_or_else(|| CliError::Usage(format!("expected --pixel x,y, got '{px}'")))?;
                let x = xs
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| CliError::Usage("invalid pixel x".into()))?;
                let y = ys
                    .trim()
                    .parse::<u32>()
                    .map_err(|_| CliError::Usage("invalid pixel y".into()))?;
                GameProbeOp::Pixel { x, y }
            } else if let Some(point) = at {
                let (xs, ys) = point
                    .split_once(',')
                    .ok_or_else(|| CliError::Usage(format!("expected --at x,y, got '{point}'")))?;
                let x = xs
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| CliError::Usage("invalid x".into()))?;
                let y = ys
                    .trim()
                    .parse::<f32>()
                    .map_err(|_| CliError::Usage("invalid y".into()))?;
                GameProbeOp::Point { x, y }
            } else {
                let parsed: Result<Vec<_>, _> = refs.iter().map(|r| parse_ref(r)).collect();
                GameProbeOp::Refs {
                    refs: parsed?,
                    padding: *padding,
                    out: out.clone(),
                    base64: *base64,
                }
            };
            GameIpcCommand::Probe(op)
        }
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
        GameCommand::Buffers { list, kinds } => {
            if *list
                || kinds.is_empty()
                || (kinds.len() == 1 && kinds[0].eq_ignore_ascii_case("list"))
            {
                GameIpcCommand::BuffersList
            } else {
                let slice = if kinds
                    .first()
                    .is_some_and(|k| k.eq_ignore_ascii_case("capture"))
                {
                    &kinds[1..]
                } else {
                    &kinds[..]
                };
                let mut parsed = Vec::with_capacity(slice.len());
                for raw in slice {
                    parsed.push(parse_buffer_kind(raw)?);
                }
                GameIpcCommand::Buffers { kinds: parsed }
            }
        }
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
        } => {
            let resolved_duration = match duration {
                Some(raw) => parse_duration_ms(raw)?,
                None => *duration_ms,
            };
            let (parsed_roi, parsed_target) = match (roi.as_deref(), target.as_deref()) {
                (Some(r), t) if r.trim_start().starts_with('@') => {
                    (None, Some(parse_ref(t.unwrap_or(r))?))
                }
                (Some(r), t) => (Some(parse_roi_rect(r)?), t.map(parse_ref).transpose()?),
                (None, t) => (None, t.map(parse_ref).transpose()?),
            };
            GameIpcCommand::Filmstrip(farsite_game_proto::FilmstripOptions {
                duration_ms: resolved_duration,
                frames: *frames,
                roi: parsed_roi,
                target: parsed_target,
                strip_out: strip_out.clone(),
            })
        }
        GameCommand::DiffShot {
            baseline,
            crisp_ui,
            mode,
            threshold,
            masks,
            out,
            base64,
        } => {
            let parsed_masks: Result<Vec<_>, _> = masks.iter().map(|m| parse_roi_rect(m)).collect();
            GameIpcCommand::DiffShot {
                baseline: baseline.clone(),
                crisp_ui: *crisp_ui || matches!(mode, Some(CliDiffMode::CrispUi)),
                threshold: *threshold,
                masks: parsed_masks?,
                out: out.clone(),
                base64: *base64,
            }
        }
        GameCommand::Scene { op } => match op {
            SceneSubcommand::Load { path } => GameIpcCommand::SceneLoad { path: path.clone() },
        },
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

fn parse_ref(raw: &str) -> Result<EntityRef, CliError> {
    raw.parse().map_err(|e| CliError::Usage(format!("{e}")))
}

fn parse_zoom_scope(raw: &str) -> Result<ZoomScope, CliError> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "ui" {
        return Ok(ZoomScope::Ui);
    }
    if lower == "frustum" {
        return Ok(ZoomScope::Frustum);
    }
    if let Some(rest) = lower.strip_prefix("radius:") {
        let meters = rest
            .trim_end_matches('m')
            .parse::<f32>()
            .map_err(|_| CliError::Usage(format!("invalid radius scope '{raw}'")))?;
        return Ok(ZoomScope::Radius { meters });
    }
    Ok(ZoomScope::Entity {
        target: parse_ref(raw)?,
    })
}

pub fn parse_scalar_or_json(raw: &str) -> Value {
    let trimmed = raw.trim();
    serde_json::from_str(trimmed).unwrap_or_else(|_| Value::String(trimmed.to_string()))
}

fn parse_wait_prop_expr(raw: &str) -> Result<WaitCondition, CliError> {
    let bytes = raw.as_bytes();
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let mut found: Option<(usize, usize, CompareOp)> = None;
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && (in_single || in_double) {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if !in_single && !in_double {
            let rest = &raw[i..];
            let matched = if rest.starts_with("==") {
                Some((2, CompareOp::Eq))
            } else if rest.starts_with("!=") {
                Some((2, CompareOp::Ne))
            } else if rest.starts_with("<=") {
                Some((2, CompareOp::Le))
            } else if rest.starts_with(">=") {
                Some((2, CompareOp::Ge))
            } else if rest.starts_with("~=") {
                Some((2, CompareOp::Contains))
            } else if rest.starts_with('<') {
                Some((1, CompareOp::Lt))
            } else if rest.starts_with('>') {
                Some((1, CompareOp::Gt))
            } else if rest.starts_with('=') {
                Some((1, CompareOp::Eq))
            } else {
                None
            };
            if let Some((len, op)) = matched {
                found = Some((i, len, op));
                break;
            }
        }
        i += 1;
    }
    let Some((pos, len, op)) = found else {
        return Err(CliError::Usage(format!(
            "invalid --prop '{raw}': expected @s<scene>:t<tick>:e<id>.<key><op><value>"
        )));
    };
    let lhs = raw[..pos].trim();
    let rhs = raw[pos + len..].trim();
    let (ref_part, key_part) = lhs.rsplit_once('.').ok_or_else(|| {
        CliError::Usage(format!(
            "invalid --prop '{raw}': expected '@ref.key' before operator"
        ))
    })?;
    Ok(WaitCondition::Prop {
        target: parse_ref(ref_part)?,
        key: key_part.trim().to_string(),
        op,
        value: parse_scalar_or_json(rhs),
    })
}

fn parse_roi_rect(raw: &str) -> Result<Rect, CliError> {
    let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
    if parts.len() != 4 {
        return Err(CliError::Usage(format!(
            "invalid --roi '{raw}': expected x,y,w,h"
        )));
    }
    let parse_f = |s: &str| {
        s.parse::<f32>()
            .map_err(|_| CliError::Usage(format!("invalid --roi number '{s}'")))
    };
    Ok(Rect {
        x: parse_f(parts[0])?,
        y: parse_f(parts[1])?,
        width: parse_f(parts[2])?,
        height: parse_f(parts[3])?,
    })
}

fn parse_duration_ms(raw: &str) -> Result<u64, CliError> {
    let s = raw.trim().to_ascii_lowercase();
    if let Some(ms) = s.strip_suffix("ms") {
        ms.trim()
            .parse::<u64>()
            .map_err(|_| CliError::Usage(format!("invalid --duration '{raw}'")))
    } else if let Some(secs) = s.strip_suffix('s') {
        let v = secs
            .trim()
            .parse::<f64>()
            .map_err(|_| CliError::Usage(format!("invalid --duration '{raw}'")))?;
        Ok((v.max(0.0) * 1000.0).round() as u64)
    } else {
        s.parse::<u64>()
            .map_err(|_| CliError::Usage(format!("invalid --duration '{raw}'")))
    }
}

fn parse_buffer_kind(raw: &str) -> Result<BufferKind, CliError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "color" => Ok(BufferKind::Color),
        "depth" => Ok(BufferKind::Depth),
        "normals" => Ok(BufferKind::Normals),
        "basecolor" | "base_color" | "base-color" => Ok(BufferKind::BaseColor),
        "roughness" => Ok(BufferKind::Roughness),
        "customdepth" | "custom_depth" | "custom-depth" => Ok(BufferKind::CustomDepth),
        "gbuffer" | "g_buffer" | "g-buffer" => Ok(BufferKind::GBuffer),
        other => Err(CliError::Usage(format!("unknown buffer kind '{other}'"))),
    }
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
