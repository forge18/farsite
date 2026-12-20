//! Persistent newline-delimited CLI/JSON streaming over stdin/stdout (`farsite stdio`).

use crate::batch::split_batch_line;
use crate::commands::{Cli, Commands};
use crate::{CliError, DaemonTransport};
use clap::Parser;
use farsite_proto::{IpcCommand, IpcRequest, IpcResponse, RequestOptions};
use serde_json::{Value, json};
use std::io::{BufRead, Write};

/// Stream commands line-by-line from `reader` over a persistent [`DaemonTransport`] and emit
/// one compact JSON object per line to `writer`.
pub fn run_stdio_loop<R: BufRead, W: Write, T: DaemonTransport>(
    base_cli: &Cli,
    transport: &T,
    reader: R,
    mut writer: W,
) -> Result<(), CliError> {
    let base_options = default_stdio_options(base_cli);
    for line in reader.lines() {
        let line = line.map_err(|e| CliError::Transport(format!("read stdin: {e}")))?;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let raw_json = trimmed.starts_with('{');
        let rendered = match parse_stdio_request(trimmed, base_cli, &base_options) {
            Ok((req, effective_cli)) => match transport.send(&req) {
                Ok(resp) => format_stdio_line(&resp, effective_cli.as_ref().unwrap_or(base_cli), raw_json),
                Err(err) => format_stdio_error(&err.to_string(), base_cli.json || raw_json),
            },
            Err(err) => format_stdio_error(&err.to_string(), base_cli.json || raw_json),
        };
        writeln!(writer, "{rendered}")
            .and_then(|()| writer.flush())
            .map_err(|e| CliError::Transport(format!("write stdout: {e}")))?;
    }
    Ok(())
}

fn default_stdio_options(base: &Cli) -> RequestOptions {
    RequestOptions {
        session: base.session.clone(),
        engine: base.engine.map(Into::into).unwrap_or_default(),
        timeout_ms: base.timeout,
        mask_untrusted: base.mask_untrusted.unwrap_or(false),
        ignore_https_errors: base.ignore_https_errors.unwrap_or(false),
        proxy: base.proxy.clone(),
        proxy_bypass: base.proxy_bypass.clone(),
        frame: base.frame,
        dry_run: base.dry_run,
        confirm_writes: base.confirm_writes,
        clear_overlays: base.clear_overlays,
        owner: base.owner.clone(),
        ..RequestOptions::default()
    }
}

fn parse_stdio_request(
    line: &str,
    base_cli: &Cli,
    base_options: &RequestOptions,
) -> Result<(IpcRequest, Option<Cli>), CliError> {
    if line.starts_with('{') {
        let value: Value = serde_json::from_str(line)
            .map_err(|e| CliError::InvalidArgument(format!("invalid JSON request: {e}")))?;
        let mut req = if value.get("command").is_some() {
            serde_json::from_value::<IpcRequest>(value)
                .map_err(|e| CliError::InvalidArgument(format!("invalid IpcRequest: {e}")))?
        } else {
            let command: IpcCommand = serde_json::from_value(value)
                .map_err(|e| CliError::InvalidArgument(format!("invalid IpcCommand: {e}")))?;
            IpcRequest {
                command,
                options: base_options.clone(),
            }
        };
        if req.options.session.is_none() {
            req.options.session.clone_from(&base_options.session);
        }
        if req.options.timeout_ms.is_none() {
            req.options.timeout_ms = base_options.timeout_ms;
        }
        return Ok((req, None));
    }

    let tokens = split_batch_line(line)?;
    let mut argv = Vec::with_capacity(tokens.len() + 1);
    argv.push("farsite".to_string());
    argv.extend(tokens);
    let mut parsed = Cli::try_parse_from(&argv)
        .map_err(|e| CliError::InvalidArgument(e.to_string().trim().to_string()))?;
    if matches!(
        parsed.command,
        Commands::Stdio | Commands::Completions { .. } | Commands::Skill { .. }
    ) {
        return Err(CliError::InvalidArgument(
            "local-only command is not supported inside `farsite stdio`".into(),
        ));
    }
    if parsed.session.is_none() {
        parsed.session.clone_from(&base_cli.session);
    }
    if parsed.timeout.is_none() {
        parsed.timeout = base_cli.timeout;
    }
    if !parsed.json {
        parsed.json = base_cli.json;
    }
    if parsed.engine.is_none() {
        parsed.engine = base_cli.engine;
    }
    let req = parsed.to_ipc_request()?;
    Ok((req, Some(parsed)))
}

fn format_stdio_line(resp: &IpcResponse, cli: &Cli, raw_json: bool) -> String {
    if raw_json || cli.json {
        return serde_json::to_string(resp).unwrap_or_else(|_| {
            r#"{"status":"error","diagnostic":{"code":"DETACHED","message":"serialize failed"}}"#
                .to_string()
        });
    }
    let failed = resp.is_failure();
    json!({
        "ok": !failed,
        "exit_code": i32::from(failed),
        "output": cli.format_response(resp),
    })
    .to_string()
}

fn format_stdio_error(message: &str, raw_json: bool) -> String {
    if raw_json {
        json!({
            "status": "error",
            "diagnostic": {
                "code": "INVALID_QUERY",
                "message": message,
            }
        })
        .to_string()
    } else {
        json!({
            "ok": false,
            "exit_code": 1,
            "error": message,
        })
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct RecordingTransport(RefCell<Vec<IpcRequest>>);

    impl DaemonTransport for RecordingTransport {
        fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
            self.0.borrow_mut().push(request.clone());
            Ok(IpcResponse::Text {
                content: "ok".into(),
            })
        }
    }

    #[test]
    fn stdio_streams_cli_and_json_lines_with_inherited_session() {
        let cli = Cli::parse_from(["farsite", "--session", "s1", "--json", "stdio"]);
        let transport = RecordingTransport(RefCell::new(Vec::new()));
        let input = "goto http://127.0.0.1/a\n{\"type\":\"eval\",\"expression\":\"1+1\"}\n";
        let mut out = Vec::new();
        run_stdio_loop(&cli, &transport, input.as_bytes(), &mut out).unwrap();
        let reqs = transport.0.borrow();
        assert_eq!(reqs.len(), 2);
        assert_eq!(reqs[0].options.session.as_deref(), Some("s1"));
        assert_eq!(reqs[1].options.session.as_deref(), Some("s1"));
        assert!(matches!(&reqs[0].command, IpcCommand::Goto { url } if url == "http://127.0.0.1/a"));
        assert!(matches!(&reqs[1].command, IpcCommand::Eval { expression } if expression == "1+1"));
        let lines: Vec<_> = String::from_utf8(out).unwrap().lines().map(str::to_owned).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(serde_json::from_str::<Value>(&lines[0]).unwrap()["content"], "ok");
    }

    #[test]
    fn stdio_emits_structured_error_and_continues_on_malformed_line() {
        let cli = Cli::parse_from(["farsite", "stdio"]);
        let transport = RecordingTransport(RefCell::new(Vec::new()));
        let input = "{bad json\neval document.title\n";
        let mut out = Vec::new();
        run_stdio_loop(&cli, &transport, input.as_bytes(), &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(serde_json::from_str::<Value>(lines[0]).unwrap()["status"], "error");
        assert_eq!(serde_json::from_str::<Value>(lines[1]).unwrap()["ok"], true);
    }
}
