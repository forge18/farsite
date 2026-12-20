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
        let mut value: Value = serde_json::from_str(line).map_err(invalid)?;
        let save_as = value
            .as_object_mut()
            .and_then(|object| object.remove("save_as"))
            .and_then(|name| name.as_str().map(ToString::to_string));
        if value.get("command").is_some() {
            let mut step: BatchStep = serde_json::from_value(value).map_err(invalid)?;
            if save_as.is_some() {
                step.options.save_as = save_as;
            }
            return Ok(IpcCommand::BatchStep(step));
        }
        if contains_ref_variable(&value) {
            return Ok(IpcCommand::BatchStep(BatchStep {
                command: value,
                options: BatchStepOptions {
                    save_as,
                    ..BatchStepOptions::default()
                },
            }));
        }
        let command: IpcCommand = serde_json::from_value(value).map_err(invalid)?;
        return wrap_batch_command(
            command,
            BatchStepOptions {
                save_as,
                ..BatchStepOptions::default()
            },
        );
    }

    // Clap expects a SnapshotRef at parse time. Replace batch variable tokens
    // temporarily, then restore them in the serialized declarative command.
    let mut argv = vec!["farsite".to_string()];
    let mut replacements = Vec::new();
    let mut save_as = None;
    let mut tokens = split_batch_line(line)?.into_iter();
    while let Some(token) = tokens.next() {
        if token == "--save-as" {
            let name = tokens
                .next()
                .ok_or_else(|| CliError::InvalidArgument("--save-as requires a name".into()))?;
            if save_as.replace(name).is_some() {
                return Err(CliError::InvalidArgument(
                    "--save-as may be specified once".into(),
                ));
            }
            continue;
        }
        if let Some(name) = token.strip_prefix("--save-as=") {
            if save_as.replace(name.to_string()).is_some() {
                return Err(CliError::InvalidArgument(
                    "--save-as may be specified once".into(),
                ));
            }
            continue;
        }
        let mut token = token;
        let (prefix, value) = token
            .split_once('=')
            .map_or(("", token.as_str()), |(key, value)| (key, value));
        if contains_batch_variable(value) {
            let replaced = encode_variables(value, &mut replacements);
            token = if prefix.is_empty() {
                replaced
            } else {
                format!("{prefix}={replaced}")
            };
        }
        argv.push(token);
    }
    let sub =
        Cli::try_parse_from(argv).map_err(|error| CliError::InvalidArgument(error.to_string()))?;
    let request = sub.to_ipc_request()?;
    let options = BatchStepOptions {
        session: request.options.session,
        state_path: request.options.state_path,
        proxy: request.options.proxy,
        mask_untrusted: request.options.mask_untrusted,
        http_policy: request.options.http_policy,
        engine: if sub.engine.is_some()
            || matches!(
                request.command,
                IpcCommand::Cdp { .. } | IpcCommand::Bidi { .. }
            ) {
            Some(request.options.engine)
        } else {
            None
        },
        dry_run: request.options.dry_run,
        confirm_writes: request.options.confirm_writes,
        expect: request.options.expect,
        frame: request.options.frame,
        timeout_ms: request.options.timeout_ms,
        save_as,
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

fn contains_batch_variable(value: &str) -> bool {
    !batch_variable_spans(value).is_empty()
}

fn batch_variable_spans(value: &str) -> Vec<(usize, usize)> {
    let bytes = value.as_bytes();
    let mut spans = Vec::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'$' {
            index += 1;
            continue;
        }
        let start = index;
        index += 1;
        while index < bytes.len() && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
        {
            index += 1;
        }
        if index == start + 1 {
            continue;
        }
        let name = &value[start + 1..index];
        if name
            .strip_prefix("step")
            .is_some_and(|tail| !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
            && value[index..].starts_with(".ref")
        {
            index += 4;
        }
        spans.push((start, index));
    }
    spans
}

fn encode_variables(value: &str, replacements: &mut Vec<(String, String)>) -> String {
    let mut encoded = String::new();
    let mut cursor = 0;
    for (start, end) in batch_variable_spans(value) {
        encoded.push_str(&value[cursor..start]);
        let sentinel = format!("@g{}:e{}", u64::MAX, replacements.len());
        replacements.push((sentinel.clone(), value[start..end].to_string()));
        encoded.push_str(&sentinel);
        cursor = end;
    }
    encoded.push_str(&value[cursor..]);
    encoded
}

fn contains_ref_variable(value: &Value) -> bool {
    match value {
        Value::String(value) => contains_batch_variable(value),
        Value::Array(values) => values.iter().any(contains_ref_variable),
        Value::Object(values) => values.values().any(contains_ref_variable),
        _ => false,
    }
}

fn restore_variables(value: &mut Value, replacements: &[(String, String)]) {
    match value {
        Value::String(raw) => {
            for (sentinel, original) in replacements {
                *raw = raw.replace(sentinel, original);
            }
        }
        Value::Array(values) => {
            for value in values {
                restore_variables(value, replacements);
            }
        }
        Value::Object(values) => {
            for value in values.values_mut() {
                restore_variables(value, replacements);
            }
        }
        _ => {}
    }
}

pub(crate) fn split_batch_line(line: &str) -> Result<Vec<String>, CliError> {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_save_as_is_stored_on_the_step() {
        let commands = parse_batch_input("find Save --save-as login_btn").unwrap();
        let IpcCommand::BatchStep(step) = &commands[0] else {
            panic!("expected batch step")
        };
        assert_eq!(step.options.save_as.as_deref(), Some("login_btn"));
    }

    #[test]
    fn declarative_save_as_is_stored_on_the_step() {
        let commands = parse_batch_input(r#"{"command":{"type":"open","url":"https://app.test","headed":false},"save_as":"home"}"#).unwrap();
        let IpcCommand::BatchStep(step) = &commands[0] else {
            panic!("expected batch step")
        };
        assert_eq!(step.options.save_as.as_deref(), Some("home"));
    }

    #[test]
    fn last_url_and_last_text_are_valid_cli_placeholders() {
        let commands = parse_batch_input("open $last_url\nfind $last_text").unwrap();
        let IpcCommand::BatchStep(step) = &commands[0] else {
            panic!("open step")
        };
        assert_eq!(step.command["url"], "$last_url");
        let IpcCommand::BatchStep(step) = &commands[1] else {
            panic!("find step")
        };
        assert_eq!(step.command["query"], "$last_text");
    }

    #[test]
    fn named_and_step_variables_are_valid_cli_placeholders() {
        let commands = parse_batch_input("act $login_btn click\nact $step1.ref click").unwrap();
        let IpcCommand::BatchStep(step) = &commands[0] else {
            panic!("named step")
        };
        assert_eq!(step.command["target"], "$login_btn");
        let IpcCommand::BatchStep(step) = &commands[1] else {
            panic!("indexed step")
        };
        assert_eq!(step.command["target"], "$step1.ref");
    }
}
