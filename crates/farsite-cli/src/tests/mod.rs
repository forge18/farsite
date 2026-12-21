use crate::*;
use clap::Parser;
use farsite_proto::*;
use farsite_proto::{RegionKind, RegionMap, RegionSummary};

struct MockTransport;

impl DaemonTransport for MockTransport {
    fn send(&self, _request: &IpcRequest) -> Result<IpcResponse, CliError> {
        Ok(IpcResponse::Map(RegionMap {
            url: "https://example.com".into(),
            title: "Example".into(),
            generation: 1,
            tab_id: 0,
            doc_epoch: 0,
            regions: vec![RegionSummary {
                id: RegionId(1),
                kind: RegionKind::Main,
                label: Some("Content".into()),
                interactive_count: 2,
                hint: None,
            }],
            page_health: None,
        }))
    }
}

fn parse_cli(args: &[&str]) -> Cli {
    let mut full = vec!["farsite"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full).unwrap()
}

fn parse_req(args: &[&str]) -> IpcRequest {
    parse_cli(args).to_ipc_request().unwrap()
}

fn response_exit_code(cli: &Cli, response: IpcResponse) -> i32 {
    struct Respond(IpcResponse);
    impl DaemonTransport for Respond {
        fn send(&self, _: &IpcRequest) -> Result<IpcResponse, CliError> {
            Ok(self.0.clone())
        }
    }
    run_with_transport_status(cli, &Respond(response))
        .unwrap()
        .exit_code
}

mod format_and_batch;
mod parse_core;
mod parse_flags_a;
mod parse_flags_b;
mod parse_net_ops;
