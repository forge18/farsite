use clap::Parser;
use farsite_game_adapter::{ExternalPluginAdapter, SdkAdapter};
use farsite_game_cli::commands::{GameCli, GameCommand};
use farsite_game_cli::{GameSocketTransport, run_with_transport};
use farsite_game_daemon::{
    AdapterRegistry, CoreProviders, GameDaemonServer, GameDaemonState, default_game_socket_path,
};
use farsite_game_godot::GodotAdapter;
use farsite_game_proto::GameEngineKind;
use farsite_game_unity::UnityAdapter;
use farsite_game_unreal::UnrealAdapter;
use std::sync::Arc;

fn main() {
    let cli = GameCli::parse();
    if matches!(cli.command, GameCommand::Daemon { op: None }) {
        let sock = cli.socket.clone().unwrap_or_else(default_game_socket_path);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("build tokio runtime");
        let code = rt.block_on(async move {
            let registry = AdapterRegistry::new()
                .register(GameEngineKind::Godot, || Box::new(GodotAdapter::new()))
                .register(GameEngineKind::Unreal, || Box::new(UnrealAdapter::new()))
                .register(GameEngineKind::Unity, || Box::new(UnityAdapter::new()))
                .register(GameEngineKind::Sdk, || Box::new(SdkAdapter::new_sdk()))
                .register(GameEngineKind::External, || {
                    Box::new(ExternalPluginAdapter::new_external())
                });
            let state = Arc::new(GameDaemonState::with_registry(
                CoreProviders::native_default(),
                registry,
            ));
            match GameDaemonServer::start(sock, state).await {
                Ok(server) => {
                    server.wait_shutdown().await;
                    server.shutdown().await;
                    0
                }
                Err(e) => {
                    eprintln!("farsite-game daemon failed: {e}");
                    2
                }
            }
        });
        std::process::exit(code);
    }

    let sock = cli.socket.clone().unwrap_or_else(default_game_socket_path);
    let auto_start = !matches!(
        cli.command,
        GameCommand::Daemon {
            op: Some(
                farsite_game_cli::commands::DaemonSubcommand::Stop
                    | farsite_game_cli::commands::DaemonSubcommand::Status
            )
        }
    );
    let transport = GameSocketTransport::new(sock, auto_start);
    match run_with_transport(&cli, &transport) {
        Ok(outcome) => {
            print!("{}", outcome.output);
            std::process::exit(outcome.exit_code);
        }
        Err(e) => {
            eprintln!("error: {e}");
            std::process::exit(2);
        }
    }
}
