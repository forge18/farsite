//! Persistent newline-delimited CLI/JSON streaming over stdin/stdout (`farsite stdio`).

use crate::batch::split_batch_line;
use crate::commands::{Cli, Commands};
use crate::{CliError, DaemonTransport};
use clap::Parser;
use farsite_core::MAX_IPC_LINE_BYTES;
use farsite_proto::{HttpPolicy, IpcCommand, IpcRequest, IpcResponse, RequestOptions};
use serde_json::{Value, json};
use std::io::{BufRead, Read, Write};

/// Stream commands line-by-line from `reader` over a persistent [`DaemonTransport`] and emit
/// one compact JSON object per line to `writer`.
pub fn run_stdio_loop<R: BufRead, W: Write, T: DaemonTransport>(
    base_cli: &Cli,
    transport: &T,
    mut reader: R,
    mut writer: W,
) -> Result<(), CliError> {
    let base_options = default_stdio_options(base_cli);
    let mut raw = Vec::new();
    loop {
        raw.clear();
        let n = (&mut reader)
            .take(MAX_IPC_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut raw)
            .map_err(|e| CliError::Transport(format!("read stdin: {e}")))?;
        if n == 0 {
            break;
        }
        if raw.len() > MAX_IPC_LINE_BYTES {
            // Drain the remainder of the oversized line cleanly before continuing.
            if !raw.ends_with(b"\n") {
                let mut discard = Vec::new();
                while discard.last() != Some(&b'\n') {
                    discard.clear();
                    if (&mut reader)
                        .take(8192)
                        .read_until(b'\n', &mut discard)
                        .map_err(|e| CliError::Transport(format!("read stdin: {e}")))?
                        == 0
                    {
                        break;
                    }
                }
            }
            let rendered = format_stdio_error(
                &format!("stdio line exceeded {MAX_IPC_LINE_BYTES} byte limit"),
                base_cli.json,
            );
            writeln!(writer, "{rendered}")
                .and_then(|()| writer.flush())
                .map_err(|e| CliError::Transport(format!("write stdout: {e}")))?;
            continue;
        }
        let line = match std::str::from_utf8(&raw) {
            Ok(s) => s,
            Err(_) => {
                let rendered = format_stdio_error("non-UTF-8 stdio input line", base_cli.json);
                writeln!(writer, "{rendered}")
                    .and_then(|()| writer.flush())
                    .map_err(|e| CliError::Transport(format!("write stdout: {e}")))?;
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let raw_json = trimmed.starts_with('{');
        let rendered = match parse_stdio_request(trimmed, base_cli, &base_options) {
            Ok((req, effective_cli)) => match transport.send(&req) {
                Ok(resp) => {
                    format_stdio_line(&resp, effective_cli.as_ref().unwrap_or(base_cli), raw_json)
                }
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
        http_auth: base.http_auth.clone(),
        frame: base.frame,
        dry_run: base.dry_run,
        confirm_writes: base.confirm_writes,
        clear_overlays: base.clear_overlays,
        owner: base.owner.clone(),
        http_policy: HttpPolicy {
            allow_origins: base.allow_origins.clone(),
            block_origins: base.block_origins.clone(),
            read_only_http: base.read_only_http,
            gate_mutations: base.confirm_writes,
        },
        ..RequestOptions::default()
    }
}

fn enforce_base_restrictions(
    opts: &mut RequestOptions,
    base: &RequestOptions,
) -> Result<(), CliError> {
    if opts.session.is_none() {
        opts.session.clone_from(&base.session);
    }
    if opts.timeout_ms.is_none() {
        opts.timeout_ms = base.timeout_ms;
    }
    if opts.owner.is_none() {
        opts.owner.clone_from(&base.owner);
    }
    if opts.frame.is_none() {
        opts.frame = base.frame;
    }
    if let Some(ref pinned_proxy) = base.proxy {
        if opts.proxy.as_ref().is_some_and(|p| p != pinned_proxy) {
            return Err(CliError::InvalidArgument(
                "stdio line cannot override outer --proxy".into(),
            ));
        }
        opts.proxy = Some(pinned_proxy.clone());
    }
    if opts.proxy_bypass.is_empty() {
        opts.proxy_bypass.clone_from(&base.proxy_bypass);
    }
    if opts.http_auth.is_none() {
        opts.http_auth.clone_from(&base.http_auth);
    }
    if !base.client_certificates.is_empty() && opts.client_certificates != base.client_certificates
    {
        if !opts.client_certificates.is_empty() {
            return Err(CliError::InvalidArgument(
                "stdio line cannot override outer --client-cert".into(),
            ));
        }
        opts.client_certificates
            .clone_from(&base.client_certificates);
    }
    // Security guardrails and HTTP policies compose monotonically — stdin can tighten, never weaken.
    opts.dry_run |= base.dry_run;
    opts.confirm_writes |= base.confirm_writes;
    opts.mask_untrusted |= base.mask_untrusted;
    opts.clear_overlays |= base.clear_overlays;
    opts.ignore_https_errors |= base.ignore_https_errors;
    opts.http_policy.restrict_with(&base.http_policy);
    opts.http_policy.gate_mutations |= opts.confirm_writes;
    Ok(())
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
        enforce_base_restrictions(&mut req.options, base_options)?;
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
    if parsed.engine.is_none() {
        parsed.engine = base_cli.engine;
    }
    if !parsed.json {
        parsed.json = base_cli.json;
    }
    let mut req = parsed.to_ipc_request()?;
    enforce_base_restrictions(&mut req.options, base_options)?;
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
    }

    #[test]
    fn stdio_cannot_weaken_outer_guardrails_or_http_policy() {
        let cli = Cli::parse_from([
            "farsite",
            "--dry-run",
            "--confirm-writes",
            "--allow-origin",
            "https://allowed.test",
            "--read-only-http",
            "stdio",
        ]);
        let transport = RecordingTransport(RefCell::new(Vec::new()));
        let input = concat!(
            "{\"command\":{\"type\":\"goto\",\"url\":\"https://evil.test\"},\"options\":{\"dry_run\":false,\"confirm_writes\":false,\"http_policy\":{}}}\n",
            "goto https://evil.test\n",
        );
        let mut out = Vec::new();
        run_stdio_loop(&cli, &transport, input.as_bytes(), &mut out).unwrap();
        let reqs = transport.0.borrow();
        assert_eq!(reqs.len(), 2);
        for req in reqs.iter() {
            assert!(req.options.dry_run && req.options.confirm_writes);
            assert!(req.options.http_policy.read_only_http);
            assert_eq!(req.options.http_policy.allow_origins, vec!["https://allowed.test"]);
        }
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
