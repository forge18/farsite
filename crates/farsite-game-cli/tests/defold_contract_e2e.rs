//! Check the Defold handshake contract at the CLI boundary using a loopback plugin fixture.
use clap::Parser;
use farsite_core::image_ops::RenderedFrame;
use farsite_game_adapter::ExternalPluginAdapter;
use farsite_game_cli::{GameCli, GameSocketTransport, run_with_transport};
use farsite_game_daemon::{AdapterRegistry, CoreProviders, GameDaemonServer, GameDaemonState};
use farsite_game_platform::{CompositorCaptureProvider, OsInputProvider};
use farsite_game_proto::{GameDiagnostic, GameEngineKind, InputEvent};
use farsite_game_testkit::{GameSandbox, solid_frame};
use serde_json::{Value, json};
use std::{
    io::Error,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};
use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};

#[derive(Default)]
struct InputLog(Mutex<Vec<InputEvent>>);

impl OsInputProvider for InputLog {
    fn send_input(&self, pid: Option<u32>, event: &InputEvent) -> Result<(), GameDiagnostic> {
        assert_eq!(pid, Some(1234));
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(event.clone());
        Ok(())
    }
}

#[derive(Default)]
struct CaptureLog(AtomicUsize);

impl CompositorCaptureProvider for CaptureLog {
    fn capture_window_rgba(&self, pid: u32) -> Result<RenderedFrame, GameDiagnostic> {
        assert_eq!(pid, 1234);
        self.0.fetch_add(1, Ordering::Relaxed);
        Ok(solid_frame(10, 10, [30, 80, 120, 255]))
    }
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

type Run<'a> = dyn Fn(&[&str]) -> std::io::Result<farsite_game_cli::CliOutcome> + 'a;

async fn with_defold(
    native: bool,
    check: impl FnOnce(&Run<'_>, &InputLog, &CaptureLog) -> std::io::Result<()> + Send + 'static,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let sandbox = GameSandbox::new("defold-contract");
    let socket_path = sandbox.socket("d.sock");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = format!("plugin://{}", listener.local_addr()?);
    let plugin = tokio::spawn(async move {
        let (stream, _) = listener.accept().await?;
        let (reader, mut writer) = stream.into_split();
        let mut lines = BufReader::new(reader).lines();
        let mut methods = Vec::new();
        let mut muted = false;
        while let Some(line) = lines.next_line().await? {
            let req: Value = serde_json::from_str(&line).map_err(Error::other)?;
            let method = req["method"]
                .as_str()
                .ok_or_else(|| Error::other("missing RPC method"))?;
            methods.push(method.to_owned());
            let route = if native {
                "engine_native"
            } else {
                "core_default"
            };
            let result = match method {
                "handshake" => {
                    json!({"title":"Defold","pid":1234,"gamepad_supported":false,"audio_snapshot_rpc":native,
                        "capabilities":{"lifecycle":"engine_native","scene":"engine_native","ui":"core_default","input":route,
                        "renderer":route,"clock":"core_default","telemetry":"engine_native"}})
                }
                "snapshot" => {
                    json!({"scene":"fixture","entities":[],"perf":{"engine_frame":42,"draw_calls":9},
                        "logs":[{"level":"info","source":"defold.SCRIPT","message":"fixture ready"}]})
                }
                "send_input" if native => {
                    assert_eq!(req["params"]["event"]["kind"], "key_press");
                    assert_eq!(req["params"]["event"]["key"], "A");
                    writer.write_all(format!("{}\n",json!({"id":req["id"],"error":{"code":-32000,"message":"fixture input cancelled"}})).as_bytes()).await?;
                    continue;
                }
                "audio_set_muted" if native => {
                    muted = req["params"]["muted"]
                        .as_bool()
                        .ok_or_else(|| Error::other("missing mute state"))?;
                    json!({})
                }
                "audio_snapshot" if native => {
                    json!({"source":"defold_mixer","muted":muted,"peak_db":-9.0})
                }
                "capture_frame" if native => {
                    writer.write_all(format!("{}\n",json!({"id":req["id"],"error":{"code":-32000,"message":"fixture capture failed"}})).as_bytes()).await?;
                    continue;
                }
                _ => panic!("unexpected plugin RPC: {req}"),
            };
            writer
                .write_all(format!("{}\n", json!({"id":req["id"],"result":result})).as_bytes())
                .await?;
        }
        Ok::<_, std::io::Error>(methods)
    });
    let input = Arc::new(InputLog::default());
    let captures = Arc::new(CaptureLog::default());
    let providers = CoreProviders {
        os_input: Some(input.clone()),
        compositor: Some(captures.clone()),
        ..CoreProviders::default()
    };
    let registry = AdapterRegistry::new().register(GameEngineKind::External, || {
        Box::new(ExternalPluginAdapter::new_external())
    });
    let state = Arc::new(GameDaemonState::with_registry(providers, registry));
    let _server = GameDaemonServer::start(&socket_path, state).await?;
    tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        let transport = GameSocketTransport::new(&socket_path, false);
        let run = |args: &[&str]| {
            let cli = GameCli::try_parse_from(
                ["farsite-game", "--json"]
                    .into_iter()
                    .chain(args.iter().copied()),
            )
            .map_err(Error::other)?;
            run_with_transport(&cli, &transport).map_err(Error::other)
        };
        assert_eq!(
            run(&["--engine", "external", "attach", &endpoint])?.exit_code,
            0
        );
        check(&run, &input, &captures)?;
        assert_eq!(run(&["detach"])?.exit_code, 0);
        Ok(())
    })
    .await??;
    Ok(tokio::time::timeout(std::time::Duration::from_secs(3), plugin).await???)
}

#[tokio::test]
async fn stock_defold_routes_keyboard_and_capture_to_os() -> TestResult {
    let methods = with_defold(false, |run, input, captures| {
        assert_eq!(run(&["input", "key", "A"])?.exit_code, 0);
        assert_eq!(run(&["shot"])?.exit_code, 0);
        let logged = input
            .0
            .lock()
            .map_err(|_| Error::other("input log poisoned"))?;
        assert!(matches!(&logged[..], [InputEvent::KeyPress { key, .. }] if key == "A"));
        assert_eq!(captures.0.load(Ordering::Relaxed), 1);
        Ok(())
    })
    .await?;
    assert!(
        !methods
            .iter()
            .any(|method| matches!(method.as_str(), "send_input" | "capture_frame"))
    );
    Ok(())
}

#[tokio::test]
async fn native_failures_do_not_fall_back_to_os() -> TestResult {
    with_defold(true, |run, input, captures| {
        for (args, message) in [
            (&["input", "key", "A"][..], "fixture input cancelled"),
            (&["shot"][..], "fixture capture failed"),
        ] {
            let outcome = run(args)?;
            assert_ne!(outcome.exit_code, 0);
            assert!(outcome.output.contains(message), "{}", outcome.output);
        }
        assert!(
            input
                .0
                .lock()
                .map_err(|_| Error::other("input log poisoned"))?
                .is_empty()
        );
        assert_eq!(captures.0.load(Ordering::Relaxed), 0);
        Ok(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn gamepad_rejection_precedes_native_and_os_input() -> TestResult {
    for native in [false, true] {
        let methods = with_defold(native, |run, input, _| {
            for args in [
                &["input", "gamepad-axis", "lx", "0.5"][..],
                &["input", "gamepad-button", "a"][..],
            ] {
                let rejection = run(args)?;
                assert_ne!(rejection.exit_code, 0);
                assert!(
                    rejection.output.contains("gamepad input is unsupported"),
                    "{}",
                    rejection.output
                );
            }
            assert!(
                input
                    .0
                    .lock()
                    .map_err(|_| Error::other("input log poisoned"))?
                    .is_empty()
            );
            Ok(())
        })
        .await?;
        assert!(!methods.iter().any(|method| method == "send_input"));
    }
    Ok(())
}

#[tokio::test]
async fn clock_and_diagnostics_report_frames_without_simulation_control() -> TestResult {
    with_defold(false, |run, _, _| {
        let clock: Value =
            serde_json::from_str(&run(&["clock", "status"])?.output).map_err(Error::other)?;
        assert_eq!(clock["value"]["engine_frame"], 42);
        assert_eq!(clock["value"]["control_supported"], false);
        assert_ne!(run(&["clock", "pause"])?.exit_code, 0);
        let diag: Value = serde_json::from_str(&run(&["diag"])?.output).map_err(Error::other)?;
        assert_eq!(diag["value"]["perf"]["draw_calls"], 9);
        Ok(())
    })
    .await?;
    Ok(())
}

#[tokio::test]
async fn audio_status_reads_its_native_peer_after_mute_and_unmute() -> TestResult {
    with_defold(true, |run, _, _| {
        for (op, muted) in [("mute", true), ("unmute", false)] {
            assert_eq!(run(&["audio", op])?.exit_code, 0);
            let status: Value =
                serde_json::from_str(&run(&["audio", "status"])?.output).map_err(Error::other)?;
            assert_eq!(status["value"]["source"], "defold_mixer");
            assert_eq!(status["value"]["muted"], muted);
        }
        Ok(())
    })
    .await?;
    Ok(())
}
