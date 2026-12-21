//! CLI contracts exercised through isolated daemon sockets.

use clap::Parser;
use farsite_cli::{Cli, SocketTransport, run_with_transport};

#[path = "suite/cli_config_and_admin.rs"]
mod cli_config_and_admin;
#[path = "suite/core_commands.rs"]
mod core_commands;
#[path = "suite/cross_engine.rs"]
mod cross_engine;
#[path = "suite/runtime_dom.rs"]
mod runtime_dom;
#[path = "suite/trace_and_recipe_replay.rs"]
mod trace_and_recipe_replay;

fn run_cli(socket: &std::path::Path, args: &[&str]) -> String {
    let mut full = vec!["farsite"];
    full.extend_from_slice(args);
    let cli = Cli::try_parse_from(full).expect("parse cli args");
    let transport = SocketTransport::new(socket, false);
    run_with_transport(&cli, &transport).expect("run cli command")
}
