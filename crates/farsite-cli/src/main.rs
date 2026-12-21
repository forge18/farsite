use clap::Parser;
use farsite_web::{
    AGENT_SKILL_MD, Cli, Commands, DaemonSubcommand, SkillSubcommand, run_with_transport_status,
    SocketTransport,
};
use farsite_daemon::{DaemonConfig, DaemonServer, default_socket_path};
use std::io::Write;

fn main() {
    let mut cli = Cli::parse();
    if let Err(err) = farsite_web::config::apply_project_config(&mut cli) {
        eprintln!("error: {err}");
        std::process::exit(2);
    }
    let socket = cli
        .socket
        .as_deref()
        .map(|p| farsite_proto::normalize_os_path(&p.to_string_lossy()))
        .unwrap_or_else(default_socket_path);

    if let Commands::Completions { shell } = cli.command {
        print!("{}", farsite_web::completions::generate_completions(shell));
        return;
    }

    if let Commands::Skill { ref op } = cli.command {
        match op {
            SkillSubcommand::Print => {
                print!("{AGENT_SKILL_MD}");
                return;
            }
            SkillSubcommand::Install { target, dir } => {
                match farsite_web::completions::install_skill(*target, dir.as_deref()) {
                    Ok(paths) => {
                        if cli.json {
                            let list: Vec<String> = paths.iter().map(|p| p.display().to_string()).collect();
                            println!("{}", serde_json::json!({"installed": list}));
                        } else {
                            for path in paths {
                                println!("installed {}", path.display());
                            }
                        }
                        return;
                    }
                    Err(err) => {
                        eprintln!("error: {err}");
                        std::process::exit(1);
                    }
                }
            }
        }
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
            #[cfg(unix)]
            let mut sigterm =
                tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                    .expect("install SIGTERM handler");
            #[cfg(unix)]
            tokio::select! {
                _ = tokio::signal::ctrl_c() => { server.shutdown().await; }
                _ = sigterm.recv() => { server.shutdown().await; }
                _ = server.wait_shutdown() => {}
            }
            #[cfg(not(unix))]
            tokio::select! {
                _ = tokio::signal::ctrl_c() => { server.shutdown().await; }
                _ = server.wait_shutdown() => {}
            }
        });
        return;
    }

    if matches!(cli.command, Commands::Stdio) {
        let transport = SocketTransport::new(socket, true).persistent();
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        if let Err(err) = farsite_web::stdio::run_stdio_loop(
            &cli,
            &transport,
            stdin.lock(),
            stdout.lock(),
        ) {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
        return;
    }

    // `daemon status|stop|drain` should not auto-start a brand-new daemon just to inspect/stop it.
    let auto_start = !matches!(
        cli.command,
        Commands::Daemon {
            op: Some(DaemonSubcommand::Status | DaemonSubcommand::Stop | DaemonSubcommand::Drain { .. })
        }
    );
    let transport = SocketTransport::new(socket, auto_start);
    let is_assert = matches!(cli.command, Commands::Assert(_));
    let err_code = if is_assert { 2 } else { 1 };
    let outcome = match run_with_transport_status(&cli, &transport) {
        Ok(outcome) => outcome,
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(err_code);
        }
    };

    let mut stdout = std::io::stdout().lock();
    let bytes = outcome.binary.as_deref().unwrap_or(outcome.output.as_bytes());
    if let Err(err) = stdout.write_all(bytes).and_then(|()| stdout.flush()) {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
    if outcome.failed {
        std::process::exit(outcome.exit_code);
    }
}
