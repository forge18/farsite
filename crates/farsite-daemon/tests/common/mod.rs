//! Shared daemon integration test helpers (`isolated_daemon`, `req`, `req_with`).
#![allow(dead_code)]

use farsite_daemon::{DaemonConfig, DaemonState};
use farsite_proto::{FindQuery, IpcCommand, IpcRequest, IpcResponse, RequestOptions, SnapshotRef};
use farsite_testkit::TestSandbox;

pub fn isolated_daemon(sandbox: &TestSandbox) -> DaemonState {
    DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    })
}

pub fn req(command: IpcCommand, options: RequestOptions) -> IpcRequest {
    IpcRequest { command, options }
}

pub fn session_req(session: &str, options: RequestOptions, command: IpcCommand) -> IpcRequest {
    IpcRequest {
        options: RequestOptions {
            session: Some(session.to_string()),
            ..options
        },
        command,
    }
}

pub async fn find_first_ref(
    daemon: &mut DaemonState,
    opts: &RequestOptions,
    query: &str,
) -> SnapshotRef {
    let resp = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Find(FindQuery {
                query: query.into(),
                role: None,
                region: None,
                limit: 1, ..FindQuery::default() }),
            options: opts.clone(),
        })
        .await;
    match resp {
        IpcResponse::Json { value } => {
            let s = value["hits"][0]["ref"].as_str().expect("hit ref string");
            s.parse().expect("valid SnapshotRef")
        }
        other => panic!("expected Json from Find('{query}'), got {other:?}"),
    }
}

pub async fn eval_text(daemon: &mut DaemonState, opts: &RequestOptions, expr: &str) -> String {
    match daemon
        .handle_request(req(
            IpcCommand::Eval {
                expression: expr.into(),
            },
            opts.clone(),
        ))
        .await
    {
        IpcResponse::Text { content } => content,
        other => panic!("expected Eval Text for `{expr}`, got {other:?}"),
    }
}
