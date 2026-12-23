//! CLI-to-IPC conversion for verification, wait, probe, buffers, filmstrip, and visual diff.

use super::inspect::{parse_ref, parse_scalar_or_json};
use crate::CliError;
use crate::commands::{AssertAudioSubcommand, AssertSubcommand, CliDiffMode};
use farsite_game_proto::{
    AudioAssertKind, BufferKind, CompareOp, FilmstripOptions, GameAssertOp, GameIpcCommand,
    GameProbeOp, Rect, WaitCondition, WaitGameSpec,
};

#[allow(clippy::too_many_arguments)]
pub(super) fn convert_wait(
    scene: Option<&String>,
    ui_text: Option<&String>,
    entity: Option<&String>,
    props: &[String],
    error: bool,
    ticks: Option<u64>,
    audio: bool,
    any: bool,
    timeout: u64,
) -> Result<WaitGameSpec, CliError> {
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
    if error {
        conditions.push(WaitCondition::ErrorLog);
    }
    if let Some(count) = ticks {
        conditions.push(WaitCondition::Ticks { count });
    }
    if audio {
        conditions.push(WaitCondition::AudioPlaying);
    }
    if conditions.is_empty() {
        return Err(CliError::Usage(
            "wait requires at least one condition".into(),
        ));
    }
    if timeout > 120_000 {
        return Err(CliError::Usage(
            "wait --timeout exceeds maximum 120000ms".into(),
        ));
    }
    Ok(WaitGameSpec {
        conditions,
        any,
        timeout_ms: timeout,
    })
}

pub(super) fn convert_assert(not: bool, op: &AssertSubcommand) -> Result<GameIpcCommand, CliError> {
    let assert_op = match op {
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
        AssertSubcommand::FrameTimeP95 { max_ms } => GameAssertOp::FrameTimeP95 { max_ms: *max_ms },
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
            let parsed_masks: Result<Vec<_>, _> = masks.iter().map(|m| parse_roi_rect(m)).collect();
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
    };
    Ok(GameIpcCommand::Assert {
        negate: not,
        op: assert_op,
    })
}

pub(super) fn convert_probe(
    refs: &[String],
    at: Option<&String>,
    pixel: Option<&String>,
    padding: u32,
    out: Option<&String>,
    base64: bool,
) -> Result<GameIpcCommand, CliError> {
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
            padding,
            out: out.cloned(),
            base64,
        }
    };
    Ok(GameIpcCommand::Probe(op))
}

pub(super) fn convert_buffers(list: bool, kinds: &[String]) -> Result<GameIpcCommand, CliError> {
    if list
        || kinds.is_empty()
        || (kinds.len() == 1 && kinds[0].eq_ignore_ascii_case("list"))
    {
        return Ok(GameIpcCommand::BuffersList);
    }
    let slice = if kinds
        .first()
        .is_some_and(|k| k.eq_ignore_ascii_case("capture"))
    {
        &kinds[1..]
    } else {
        kinds
    };
    let mut parsed = Vec::with_capacity(slice.len());
    for raw in slice {
        parsed.push(parse_buffer_kind(raw)?);
    }
    Ok(GameIpcCommand::Buffers { kinds: parsed })
}

pub(super) fn convert_filmstrip(
    duration_ms: u64,
    duration: Option<&String>,
    frames: Option<u32>,
    roi: Option<&String>,
    target: Option<&String>,
    strip_out: Option<&String>,
) -> Result<GameIpcCommand, CliError> {
    let resolved_duration = match duration {
        Some(raw) => parse_duration_ms(raw)?,
        None => duration_ms,
    };
    let (parsed_roi, parsed_target) = match (roi.map(String::as_str), target.map(String::as_str)) {
        (Some(r), t) if r.trim_start().starts_with('@') => (None, Some(parse_ref(t.unwrap_or(r))?)),
        (Some(r), t) => (Some(parse_roi_rect(r)?), t.map(parse_ref).transpose()?),
        (None, t) => (None, t.map(parse_ref).transpose()?),
    };
    Ok(GameIpcCommand::Filmstrip(FilmstripOptions {
        duration_ms: resolved_duration,
        frames,
        roi: parsed_roi,
        target: parsed_target,
        strip_out: strip_out.cloned(),
    }))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn convert_diff_shot(
    baseline: &str,
    crisp_ui: bool,
    mode: Option<CliDiffMode>,
    threshold: f64,
    masks: &[String],
    out: Option<&String>,
    base64: bool,
) -> Result<GameIpcCommand, CliError> {
    let parsed_masks: Result<Vec<_>, _> = masks.iter().map(|m| parse_roi_rect(m)).collect();
    Ok(GameIpcCommand::DiffShot {
        baseline: baseline.to_string(),
        crisp_ui: crisp_ui || matches!(mode, Some(CliDiffMode::CrispUi)),
        threshold,
        masks: parsed_masks?,
        out: out.cloned(),
        base64,
    })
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
