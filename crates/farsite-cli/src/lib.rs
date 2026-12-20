//! Agent-first CLI grammar, batch parser, response formatter, and daemon client for farsite.

pub mod batch;
pub mod commands;
pub mod convert;
pub mod format;
pub mod transport;

pub use batch::parse_batch_input;
pub use commands::*;
pub use format::{format_response, format_response_with_fields, project_json_fields};
pub use transport::SocketTransport;

use farsite_proto::{IpcRequest, IpcResponse};
use base64::Engine as _;
use thiserror::Error;

pub const AGENT_SKILL_MD: &str = include_str!("../../../skills/farsite/SKILL.md");

#[derive(Debug, Error)]
pub enum CliError {
    #[error("invalid field assignment '{0}': expected key=value")]
    InvalidFieldAssignment(String),
    #[error("invalid argument '{0}'")]
    InvalidArgument(String),
    #[error("daemon transport error: {0}")]
    Transport(String),
}

pub trait DaemonTransport {
    fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError>;
}

impl Cli {
    /// Use the JSON envelope whenever an inline capture is requested, even if it fails.
    pub fn format_response(&self, response: &IpcResponse) -> String {
        format_response_with_fields(response, self.json || self.shot || self.filmstrip, &self.fields)
    }
}

pub fn run_with_transport<T: DaemonTransport>(
    cli: &Cli,
    transport: &T,
) -> Result<String, CliError> {
    Ok(run_with_transport_status(cli, transport)?.output)
}

#[derive(Debug)]
pub struct CliOutcome {
    pub output: String,
    pub failed: bool,
    pub exit_code: i32,
    pub binary: Option<Vec<u8>>,
}

pub fn run_with_transport_status<T: DaemonTransport>(
    cli: &Cli,
    transport: &T,
) -> Result<CliOutcome, CliError> {
    let req = cli.to_ipc_request()?;
    let resp = transport.send(&req)?;
    let failed = response_failed(&resp, &cli.command);
    let exit_code = if matches!(resp, IpcResponse::Error { .. }) && matches!(cli.command, Commands::Assert(_)) {
        2
    } else {
        i32::from(failed)
    };
    let binary = if matches!(&cli.command, Commands::Shot(args) if args.stdout)
        && let IpcResponse::Json { value } = &resp
        && let Some(encoded) = value.get("base64").and_then(|v| v.as_str())
    {
        Some(base64::engine::general_purpose::STANDARD.decode(encoded)
            .map_err(|err| CliError::Transport(format!("decode screenshot: {err}")))?)
    } else {
        None
    };
    Ok(CliOutcome { output: cli.format_response(&resp), failed, exit_code, binary })
}

#[cfg(test)]
mod tests;

fn response_failed(response: &IpcResponse, command: &Commands) -> bool {
    match response {
        IpcResponse::Diff { diff, diagnostic } => diagnostic.is_some() || diff.expectations.iter().any(|e| !e.passed),
        IpcResponse::Json { value } => {
            let mut result = value;
            loop {
                if result["expectations"].as_array().is_some_and(|items| {
                    items
                        .iter()
                        .any(|item| item["passed"].as_bool() == Some(false))
                }) || (matches!(command, Commands::Batch { .. }) && result["ok"] == false)
                    || (matches!(command, Commands::Replay { .. }) && result["replayed"] == false)
                    || (matches!(command, Commands::Assert(_)) && result["passed"] == false)
                    || result.get("diagnostic").is_some_and(|d| !d.is_null())
                {
                    return true;
                }
                match result.get("result") {
                    Some(inner) => result = inner,
                    None => return false,
                }
            }
        }
        IpcResponse::Error { .. } => true,
        _ => false,
    }
}


#[cfg(test)]
mod outcome_tests {
    use super::*;
    use clap::Parser;
    use serde_json::json;

    #[test]
    fn failed_expectation_in_capture_and_listen_keeps_failure_exit() {
        let cli = Cli::parse_from([
            "farsite",
            "--shot",
            "--expect",
            "text~missing",
            "act",
            "@g1:e2",
            "click",
        ]);
        for value in [
            json!({"result": {"expectations": [{"passed": false}]}, "capture": {}}),
            json!({"expectations": [{"passed": false}], "listen": {}}),
        ] {
            assert!(response_failed(&IpcResponse::Json { value }, &cli.command));
        }
        assert!(!response_failed(
            &IpcResponse::Json {
                value: json!({"result": {"expectations": [{"passed": true}]}}),
            },
            &cli.command
        ));
    }

    #[test]
    fn batch_and_replay_failure_reports_exit_unsuccessfully() {
        let batch = Cli::parse_from(["farsite", "batch", "--file", "steps.json"]);
        let replay = Cli::parse_from(["farsite", "replay", "recipe.json"]);
        assert!(response_failed(
            &IpcResponse::Json {
                value: json!({"ok": false})
            },
            &batch.command
        ));
        assert!(response_failed(
            &IpcResponse::Json {
                value: json!({"replayed": false})
            },
            &replay.command
        ));
    }
}
