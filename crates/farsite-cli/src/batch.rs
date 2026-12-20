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
        let command: IpcCommand = serde_json::from_value(value).map_err(invalid)?;
        return wrap_batch_command(command, BatchStepOptions::default());
    }

    // Clap expects a SnapshotRef at parse time. Temporarily replace only complete
    // reference arguments, and restore them in the serialized declarative command.
    let mut argv = vec!["farsite".to_string()];
    let mut replacements = Vec::new();
    for mut token in split_batch_line(line)? {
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
        session: request.options.session,
        state_path: request.options.state_path,
        proxy: request.options.proxy,
        mask_untrusted: request.options.mask_untrusted,
        http_policy: request.options.http_policy,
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
        save_as: None,
    };
    let mut command = serde_json::to_value(request.command).map_err(invalid)?;
    restore_variables(&mut command, &replacements);
    Ok(IpcCommand::BatchStep(BatchStep { command, options }))
}

fn wrap_batch_command(command: IpcCommand, options: BatchStepOptions) -> Result<IpcCommand, CliError> {
    let command = serde_json::to_value(command)
        .map_err(|error| CliError::InvalidArgument(error.to_string()))?;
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

fn split_batch_line(line: &str) -> Result<Vec<String>, CliError> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote = None;
    let mut started = false;
    let mut chars = line.chars().peekable();
    while let Some(ch) = chars.next() {
        if let Some(q) = quote {
            if ch == q {
                quote = None;
            // A backslash before an interior quote escapes that quote. A trailing
            // backslash before a closing quote is kept (e.g. a Windows directory).
            } else if ch == '\\' && chars.peek() == Some(&q)
                && chars.clone().nth(1).is_some_and(|next| !next.is_whitespace())
            {
                cur.push(chars.next().unwrap());
            } else {
                cur.push(ch);
            }
        } else if ch == '"' || ch == '\'' {
            quote = Some(ch);
            started = true;
        } else if ch.is_whitespace() {
            if started {
                out.push(std::mem::take(&mut cur));
                started = false;
            }
        } else {
            cur.push(ch);
            started = true;
        }
    }
    if quote.is_some() {
        return Err(CliError::InvalidArgument("unterminated quote".into()));
    }
    if started {
        out.push(cur);
    }
    Ok(out)
}

/// Parse either an epoch-millisecond integer (e.g. `1700000000000`) or an ISO-8601 UTC timestamp
/// (`YYYY-MM-DD` or `YYYY-MM-DDTHH:MM:SS[Z]`) into milliseconds since Unix epoch.
pub(crate) fn parse_timestamp_ms(raw: &str) -> Result<i64, CliError> {
    let trimmed = raw.trim();
    if let Ok(ms) = trimmed.parse::<i64>() {
        return Ok(ms);
    }
    let invalid = || CliError::InvalidArgument(format!("invalid timestamp '{raw}'"));
    let clean = trimmed.strip_suffix(['Z', 'z']).unwrap_or(trimmed);
    let (date_part, time_part) = clean.split_once('T').unwrap_or((clean, "00:00:00"));
    let d: Vec<&str> = date_part.split('-').collect();
    let t: Vec<&str> = time_part.split(':').collect();
    if d.len() != 3 || t.len() != 3 { return Err(invalid()); }
    let year: i64 = d[0].parse().map_err(|_| invalid())?;
    let month: u32 = d[1].parse().map_err(|_| invalid())?;
    let day: u32 = d[2].parse().map_err(|_| invalid())?;
    let hour: i64 = t[0].parse().map_err(|_| invalid())?;
    let min: i64 = t[1].parse().map_err(|_| invalid())?;
    let (sec_s, frac) = t[2].split_once('.').map_or((t[2], None), |(s, f)| (s, Some(f)));
    let sec: i64 = sec_s.parse().map_err(|_| invalid())?;
    let mut ms = 0;
    if let Some(frac) = frac {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) { return Err(invalid()); }
        for (digit, scale) in frac.bytes().zip([100, 10, 1]) {
            ms += i64::from(digit - b'0') * scale;
        }
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let month_days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => if leap { 29 } else { 28 },
        _ => return Err(invalid()),
    };
    if !(0..=9999).contains(&year) || !(1..=month_days).contains(&day)
        || !(0..=23).contains(&hour) || !(0..=59).contains(&min) || !(0..=59).contains(&sec)
    {
        return Err(invalid());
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
