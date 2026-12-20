//! Agent-first CLI grammar, transport, batch execution, and output formatting for `farsite-game`.

pub mod commands;
pub mod convert;
pub mod format;
pub mod transport;

pub use commands::{GameCli, GameCommand};
pub use convert::cli_to_request;
pub use format::{exit_code_for_response, extract_first_ref, format_response, response_failed};
pub use transport::{GameDaemonTransport, GameSocketTransport};

use clap::Parser;
use farsite_game_proto::GameIpcResponse;
use serde_json::json;
use thiserror::Error;

pub const SKILL_MD: &str = include_str!("../../../skills/farsite-game/SKILL.md");

#[derive(Debug, Error)]
pub enum CliError {
    #[error("usage error: {0}")]
    Usage(String),
    #[error("transport error: {0}")]
    Transport(String),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
}

pub struct CliOutcome {
    pub output: String,
    pub exit_code: i32,
}

/// Execute a parsed CLI command against `transport`, returning formatted output and exit code.
pub fn run_with_transport<T: GameDaemonTransport>(
    cli: &GameCli,
    transport: &T,
) -> Result<CliOutcome, CliError> {
    match &cli.command {
        GameCommand::Skill {
            op: commands::SkillSubcommand::Print,
        } => Ok(CliOutcome {
            output: SKILL_MD.to_string(),
            exit_code: 0,
        }),
        GameCommand::Batch { file } => run_batch(cli, file.as_deref(), transport),
        _ => {
            let req = cli_to_request(cli)?;
            let resp = transport.send(&req)?;
            Ok(CliOutcome {
                output: format_response(&resp, cli.json, &cli.fields),
                exit_code: exit_code_for_response(&resp),
            })
        }
    }
}

fn run_batch<T: GameDaemonTransport>(
    cli: &GameCli,
    file: Option<&std::path::Path>,
    transport: &T,
) -> Result<CliOutcome, CliError> {
    let raw = match file {
        Some(path) => std::fs::read_to_string(farsite_core::normalize_os_path(
            &path.to_string_lossy(),
        ))?,
        None => {
            use std::io::Read as _;
            let mut buf = String::new();
            std::io::stdin().read_to_string(&mut buf)?;
            buf
        }
    };
    let mut last_ref: Option<String> = None;
    let mut steps_out = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let tokens = split_batch_line(trimmed, last_ref.as_deref())?;
        let mut argv = vec!["farsite-game".to_string()];
        if let Some(ref s) = cli.session {
            argv.push("--session".into());
            argv.push(s.clone());
        }
        argv.extend(tokens);
        let step_cli = GameCli::try_parse_from(&argv)
            .map_err(|e| CliError::Usage(format!("batch step '{trimmed}': {e}")))?;
        let req = cli_to_request(&step_cli)?;
        let resp = transport.send(&req)?;
        if let Some(found_ref) = extract_first_ref(&resp) {
            last_ref = Some(found_ref);
        }
        let failed = response_failed(&resp);
        steps_out.push(serde_json::to_value(&resp).unwrap_or_default());
        if failed {
            let summary = GameIpcResponse::Json {
                value: json!({ "ok": false, "completed": steps_out.len(), "steps": steps_out }),
            };
            return Ok(CliOutcome {
                output: format_response(&summary, cli.json, &cli.fields),
                exit_code: 1,
            });
        }
    }
    let summary = GameIpcResponse::Json {
        value: json!({ "ok": true, "completed": steps_out.len(), "steps": steps_out }),
    };
    Ok(CliOutcome {
        output: format_response(&summary, cli.json, &cli.fields),
        exit_code: 0,
    })
}

fn split_batch_line(line: &str, last_ref: Option<&str>) -> Result<Vec<String>, CliError> {
    let mut tokens = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for ch in line.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            c if c.is_ascii_whitespace() && !in_quotes => {
                if !cur.is_empty() {
                    tokens.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    for tok in &mut tokens {
        if tok.contains("$last_ref") {
            let Some(r) = last_ref else {
                return Err(CliError::Usage(
                    "$last_ref used before any prior step produced a ref".into(),
                ));
            };
            *tok = tok.replace("$last_ref", r);
        }
    }
    Ok(tokens)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_core_cli_subcommands_and_converts_to_ipc_requests() {
        let cli = GameCli::try_parse_from([
            "farsite-game", "--session", "s1", "--json", "--fields", "hits,count",
            "find", "Play", "--ui", "--strict",
        ])
        .unwrap();
        let req = cli_to_request(&cli).unwrap();
        assert_eq!(req.options.session.as_deref(), Some("s1"));
        assert_eq!(cli.fields, vec!["hits", "count"]);
        assert!(matches!(req.command, farsite_game_proto::GameIpcCommand::Find(q) if q.ui_only && q.strict));
    }

    #[test]
    fn batch_line_splitter_substitutes_last_ref_and_handles_quotes() {
        let tokens = split_batch_line("ui set $last_ref \"Hello World\"", Some("@s1:t2:e9")).unwrap();
        assert_eq!(tokens, vec!["ui", "set", "@s1:t2:e9", "Hello World"]);
        assert!(split_batch_line("ui click $last_ref", None).is_err());
    }
}
