//! Convert parsed `GameCli` commands into `GameIpcRequest` payloads.

use crate::CliError;
use crate::commands::{
    AssertSubcommand, AuditSubcommand, ClockSubcommand, DaemonSubcommand, GameCli, GameCommand,
    InputSubcommand, SessionSubcommand, TraceSubcommand, UiSubcommand,
};
use farsite_game_proto::{
    ClockOp, EntityRef, FindGameQuery, GameAssertOp, GameIpcCommand, GameIpcRequest, GameProbeOp,
    GameRequestOptions, InputEvent, LaunchConfig, UiActionOp, WaitCondition, WaitGameSpec,
    ZoomScope,
};
use serde_json::Value;

pub fn cli_to_request(cli: &GameCli) -> Result<GameIpcRequest, CliError> {
    let options = GameRequestOptions {
        session: cli.session.clone(),
        engine: cli.engine.map(Into::into),
        timeout_ms: cli.timeout_ms,
    };
    let command = match &cli.command {
        GameCommand::Targets => GameIpcCommand::Targets,
        GameCommand::Launch {
            target,
            accessibility,
            args,
        } => GameIpcCommand::Launch(LaunchConfig {
            engine: cli.engine.map(Into::into).unwrap_or_default(),
            target_path: target.clone(),
            args: args.clone(),
            enable_accessibility: *accessibility,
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
        GameCommand::Input { op } => GameIpcCommand::Input {
            event: match op {
                InputSubcommand::Key { key, for_ms } => InputEvent::KeyPress {
                    key: key.clone(),
                    duration_ms: *for_ms,
                },
                InputSubcommand::Chord { keys, for_ms } => InputEvent::KeyChord {
                    keys: keys.clone(),
                    duration_ms: *for_ms,
                },
                InputSubcommand::Click { x, y, button } => InputEvent::MouseClick {
                    x: *x,
                    y: *y,
                    button: button.clone(),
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
            },
            filmstrip: None,
        },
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
            error,
            ticks,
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
            if *error {
                conditions.push(WaitCondition::ErrorLog);
            }
            if let Some(count) = ticks {
                conditions.push(WaitCondition::Ticks { count: *count });
            }
            if conditions.is_empty() {
                return Err(CliError::Usage("wait requires at least one condition".into()));
            }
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
            },
        },
        GameCommand::Probe {
            refs,
            at,
            padding,
            out,
            base64,
        } => {
            let op = if let Some(point) = at {
                let (xs, ys) = point.split_once(',').ok_or_else(|| {
                    CliError::Usage(format!("expected --at x,y, got '{point}'"))
                })?;
                let x = xs.trim().parse::<f32>().map_err(|_| CliError::Usage("invalid x".into()))?;
                let y = ys.trim().parse::<f32>().map_err(|_| CliError::Usage("invalid y".into()))?;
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
            format,
            out,
            base64,
        } => GameIpcCommand::Shot {
            annotate: *annotate,
            format: (*format).into(),
            out: out.clone(),
            base64: *base64,
        },
        GameCommand::Buffers { kinds } => GameIpcCommand::Buffers {
            kinds: kinds.iter().copied().map(Into::into).collect(),
        },
        GameCommand::DebugDraw { mode } => GameIpcCommand::DebugDraw {
            mode: (*mode).into(),
        },
        GameCommand::Filmstrip {
            duration_ms,
            frames,
            target,
            strip_out,
        } => GameIpcCommand::Filmstrip(farsite_game_proto::FilmstripOptions {
            duration_ms: *duration_ms,
            frames: *frames,
            roi: None,
            target: target.as_deref().map(parse_ref).transpose()?,
            strip_out: strip_out.clone(),
        }),
        GameCommand::DiffShot {
            baseline,
            crisp_ui,
            threshold,
            out,
            base64,
        } => GameIpcCommand::DiffShot {
            baseline: baseline.clone(),
            crisp_ui: *crisp_ui,
            threshold: *threshold,
            out: out.clone(),
            base64: *base64,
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
            None => return Err(CliError::Usage("daemon server mode is handled directly".into())),
        },
        GameCommand::Batch { .. } | GameCommand::Skill { .. } => {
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
