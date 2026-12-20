//! Batch pipeline parsing (`parse_batch_input`) and CLI value parsers (`viewport`, `geo`, timestamps, OS paths).

use crate::CliError;
use crate::commands::Cli;
use clap::Parser;
use farsite_proto::{BatchStep, BatchStepOptions, IpcCommand, format_display_path, normalize_os_path};
use serde_json::Value;

pub(crate) fn parse_viewport(raw: &str) -> Result<(u32, u32), CliError> {
    let (w, h) = raw
        .split_once('x')
        .or_else(|| raw.split_once('X'))
        .ok_or_else(|| CliError::InvalidArgument(format!("viewport '{raw}': expected WxH")))?;
    let width = w
        .parse::<u32>()
        .map_err(|_| CliError::InvalidArgument(format!("viewport width '{w}'")))?;
    let height = h
        .parse::<u32>()
        .map_err(|_| CliError::InvalidArgument(format!("viewport height '{h}'")))?;
    Ok((width, height))
}

pub(crate) fn parse_geo(raw: &str) -> Result<(f64, f64), CliError> {
    let (lat, lon) = raw
        .split_once(',')
        .ok_or_else(|| CliError::InvalidArgument(format!("geo '{raw}': expected LAT,LON")))?;
    let la = lat
        .trim()
        .parse::<f64>()
        .map_err(|_| CliError::InvalidArgument(format!("latitude '{lat}'")))?;
    let lo = lon
        .trim()
        .parse::<f64>()
        .map_err(|_| CliError::InvalidArgument(format!("longitude '{lon}'")))?;
    Ok((la, lo))
}

pub(crate) fn norm_path(raw: &str) -> String {
    format_display_path(&normalize_os_path(raw))
}

pub fn parse_batch_input(raw: &str) -> Result<Vec<IpcCommand>, CliError> {
    let mut commands = Vec::new();
    for (i, line) in raw.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let command = parse_batch_line(trimmed).map_err(|error| {
            CliError::InvalidArgument(format!("batch line {}: {error}", i + 1))
        })?;
        commands.push(command);
    }
    Ok(commands)
}

fn parse_batch_line(line: &str) -> Result<IpcCommand, CliError> {
    let invalid = |error: serde_json::Error| CliError::InvalidArgument(error.to_string());
    if line.starts_with('{') {
        let value: Value = serde_json::from_str(line).map_err(invalid)?;
        if value.get("command").is_some() {
            let step: BatchStep = serde_json::from_value(value).map_err(invalid)?;
            return Ok(IpcCommand::BatchStep(step));
        }
        if contains_ref_variable(&value) {
            return Ok(IpcCommand::BatchStep(BatchStep {
                command: value,
                options: BatchStepOptions::default(),
            }));
        }
        return serde_json::from_value(value).map_err(invalid);
    }

    // Clap expects a SnapshotRef at parse time. Temporarily replace only complete
    // reference arguments, and restore them in the serialized declarative command.
    let mut argv = vec!["farsite".to_string()];
    let mut replacements = Vec::new();
    for mut token in split_batch_line(line) {
        let (prefix, value) = token.split_once('=').map_or(("", token.as_str()), |(key, value)| {
            (key, value)
        });
        if is_ref_variable(value) {
            let sentinel = format!("@g{}:e{}", u64::MAX, replacements.len());
            let variable = value.to_owned();
            token = if prefix.is_empty() { sentinel.clone() } else { format!("{prefix}={sentinel}") };
            replacements.push((sentinel, variable));
        }
        argv.push(token);
    }
    let sub = Cli::try_parse_from(argv)
        .map_err(|error| CliError::InvalidArgument(error.to_string()))?;
    let request = sub.to_ipc_request()?;
    let options = BatchStepOptions {
        engine: if sub.engine.is_some() || matches!(request.command, IpcCommand::Cdp { .. } | IpcCommand::Bidi { .. }) {
            Some(request.options.engine)
        } else {
            None
        },
        dry_run: request.options.dry_run,
        confirm_writes: request.options.confirm_writes,
        expect: request.options.expect,
        frame: request.options.frame,
        timeout_ms: request.options.timeout_ms,
    };
    if replacements.is_empty() && options == BatchStepOptions::default() {
        return Ok(request.command);
    }
    let mut command = serde_json::to_value(request.command).map_err(invalid)?;
    restore_variables(&mut command, &replacements);
    Ok(IpcCommand::BatchStep(BatchStep { command, options }))
}

fn is_ref_variable(value: &str) -> bool {
    value == "$last_ref" || value.strip_prefix("$step")
        .and_then(|value| value.strip_suffix(".ref"))
        .is_some_and(|index| index.parse::<usize>().is_ok_and(|index| index > 0))
}

fn contains_ref_variable(value: &Value) -> bool {
    match value {
        Value::String(value) => is_ref_variable(value),
        Value::Array(values) => values.iter().any(contains_ref_variable),
        Value::Object(values) => values.values().any(contains_ref_variable),
        _ => false,
    }
}

fn restore_variables(value: &mut Value, replacements: &[(String, String)]) {
    match value {
        Value::String(raw) => {
            if let Some((_, original)) = replacements.iter().find(|(sentinel, _)| sentinel == raw) {
                raw.clone_from(original);
            }
        }
        Value::Array(values) => {
            for value in values { restore_variables(value, replacements); }
        }
        Value::Object(values) => {
            for value in values.values_mut() { restore_variables(value, replacements); }
        }
        _ => {}
    }
}

fn split_batch_line(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for ch in line.chars() {
        if escaped {
            cur.push(ch);
            escaped = false;
            continue;
        }
        if ch == '\\' && quote.is_some() {
            escaped = true;
            continue;
        }
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
        } else if ch.is_whitespace() {
            if !cur.is_empty() {
                out.push(std::mem::take(&mut cur));
            }
        } else {
            cur.push(ch);
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Parse either an epoch-millisecond integer (e.g. `1700000000000`) or an ISO-8601 UTC timestamp
/// (`YYYY-MM-DD` or `YYYY-MM-DDTHH:MM:SS[Z]`) into milliseconds since Unix epoch.
pub(crate) fn parse_timestamp_ms(raw: &str) -> Result<i64, CliError> {
    let trimmed = raw.trim();
    if let Ok(ms) = trimmed.parse::<i64>() {
        return Ok(ms);
    }
    let clean = trimmed.trim_end_matches('Z').trim_end_matches('z');
    let (date_part, time_part) = clean.split_once('T').unwrap_or((clean, "00:00:00"));
    let d: Vec<&str> = date_part.split('-').collect();
    if d.len() != 3 {
        return Err(CliError::InvalidArgument(format!(
            "timestamp '{raw}': expected epoch ms or ISO-8601 YYYY-MM-DD[THH:MM:SSZ]"
        )));
    }
    let year: i64 = d[0]
        .parse()
        .map_err(|_| CliError::InvalidArgument(format!("year in '{raw}'")))?;
    let month: u32 = d[1]
        .parse()
        .map_err(|_| CliError::InvalidArgument(format!("month in '{raw}'")))?;
    let day: u32 = d[2]
        .parse()
        .map_err(|_| CliError::InvalidArgument(format!("day in '{raw}'")))?;
    let t: Vec<&str> = time_part.split(':').collect();
    let hour: i64 = t.first().and_then(|s| s.parse().ok()).unwrap_or(0);
    let min: i64 = t.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    let sec_str = t.get(2).copied().unwrap_or("0");
    let (sec_s, ms_s) = sec_str.split_once('.').unwrap_or((sec_str, "0"));
    let sec: i64 = sec_s.parse().unwrap_or(0);
    let ms: i64 = ms_s.get(..3).unwrap_or(ms_s).parse().unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err(CliError::InvalidArgument(format!("invalid date in '{raw}'")));
    }
    // Howard Hinnant civil-from-days formula (exact UTC days since 1970-01-01).
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    Ok((days * 86_400 + hour * 3_600 + min * 60 + sec) * 1_000 + ms)
}

