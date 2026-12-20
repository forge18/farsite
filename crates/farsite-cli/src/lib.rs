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
    let req = cli.to_ipc_request()?;
    let resp = transport.send(&req)?;
    Ok(cli.format_response(&resp))
}

#[cfg(test)]
mod tests;
