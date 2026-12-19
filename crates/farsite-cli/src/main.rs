use base64::Engine as _;
use clap::Parser;
use farsite_cli::{
    AGENT_SKILL_MD, Cli, Commands, DaemonSubcommand, DaemonTransport, SkillSubcommand,
    SocketTransport, format_response_with_fields,
};
use farsite_daemon::{DaemonConfig, DaemonServer, default_socket_path};
use farsite_proto::IpcResponse;
use std::io::Write;

fn main() {
    let cli = Cli::parse();
    let socket = cli
        .socket
        .as_deref()
        .map(|p| farsite_proto::normalize_os_path(&p.to_string_lossy()))
        .unwrap_or_else(default_socket_path);

    if matches!(
        cli.command,
        Commands::Skill {
            op: SkillSubcommand::Print
        }
    ) {
        print!("{AGENT_SKILL_MD}");
        return;
    }

    if matches!(
        cli.command,
        Commands::Daemon {
            op: None | Some(DaemonSubcommand::Run)
        }
    ) {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build daemon runtime");
        rt.block_on(async move {
            let server = DaemonServer::start(&socket, DaemonConfig::default())
                .await
                .expect("start farsite daemon");
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = server.wait_shutdown() => {}
            }
        });
        return;
    }

    // `daemon status` / `daemon stop` should not auto-start a brand-new daemon just to stop it.
    let auto_start = !matches!(
        cli.command,
        Commands::Daemon {
            op: Some(DaemonSubcommand::Status | DaemonSubcommand::Stop)
        }
    );
    let transport = SocketTransport::new(socket, auto_start);
    let is_assert = matches!(cli.command, Commands::Assert { .. });
    let err_code = if is_assert { 2 } else { 1 };
    let req = match cli.to_ipc_request() {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(err_code);
        }
    };
    let resp = match transport.send(&req) {
        Ok(r) => r,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(err_code);
        }
    };

    // Binary image stream directly to stdout when `shot --stdout` is requested.
    if matches!(cli.command, Commands::Shot { stdout: true, .. })
        && let IpcResponse::Json { ref value } = resp
        && let Some(b64) = value.get("base64").and_then(|v| v.as_str())
        && let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64)
    {
        let _ = std::io::stdout().write_all(&bytes);
        return;
    }

    print!(
        "{}",
        format_response_with_fields(&resp, cli.json, &cli.fields)
    );

    if let IpcResponse::Error { .. } = &resp {
        std::process::exit(err_code);
    }

    if let IpcResponse::Diff { diff, .. } = &resp
        && diff.expectations.iter().any(|e| !e.passed)
    {
        std::process::exit(1);
    }

    if is_assert
        && let IpcResponse::Json { value } = &resp
        && value.get("passed").and_then(|v| v.as_bool()) == Some(false)
    {
        std::process::exit(1);
    }
}
