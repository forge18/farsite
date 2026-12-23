//! Agent-first CLI grammar, transport, batch execution, and output formatting for `farsite-game`.

pub mod commands;
pub mod convert;
pub mod format;
pub mod project_detection;
pub mod registry;
mod sdk_install;
pub mod setup;
pub mod transport;

pub use commands::{GameCli, GameCommand};
pub use convert::cli_to_request;
pub use format::{exit_code_for_response, extract_first_ref, format_response, response_failed};
pub use registry::{adapter_registry_with_host, default_adapter_registry};
pub use transport::{GameDaemonTransport, GameSocketTransport};

use clap::Parser;
use farsite_game_proto::{GameIpcCommand, GameIpcResponse};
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
        GameCommand::Sdk {
            op:
                commands::SdkSubcommand::Install {
                    path,
                    language,
                    library_url,
                },
        } => sdk_install::run(
            path.as_deref(),
            language.as_deref(),
            library_url.as_deref(),
            cli.json,
        ),
        GameCommand::Doctor { project } => {
            let (output, exit_code) = setup::run_doctor(project.as_deref(), cli.json);
            Ok(CliOutcome { output, exit_code })
        }
        GameCommand::Setup {
            project,
            open,
            non_interactive,
        } => {
            let (output, exit_code) =
                setup::run_setup(project.as_deref(), *open, *non_interactive, cli.json);
            Ok(CliOutcome { output, exit_code })
        }
        GameCommand::Batch { file } => run_batch(cli, file.as_deref(), transport),
        _ => {
            let req = cli_to_request(cli)?;
            let mut resp = transport.send(&req)?;
            if matches!(req.command, GameIpcCommand::InputGamepadReadTarget)
                && let GameIpcResponse::Json { value } = &resp
            {
                let pid = value
                    .get("pid")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|pid| u32::try_from(pid).ok())
                    .filter(|&pid| pid != 0)
                    .ok_or_else(|| CliError::Transport("invalid gamepad target PID".into()))?;
                // Use the current interactive CLI process for OS focus, not the daemon's cached app state.
                resp = match farsite_game_platform::gamepad_read::read_gamepads(pid) {
                    Ok(reading) => GameIpcResponse::Json {
                        value: json!(reading),
                    },
                    Err(diagnostic) => GameIpcResponse::Error { diagnostic },
                };
            }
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
        Some(path) => {
            std::fs::read_to_string(farsite_core::normalize_os_path(&path.to_string_lossy()))?
        }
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
        let req = if trimmed.starts_with('{') {
            let mut val: serde_json::Value = serde_json::from_str(trimmed)
                .map_err(|e| CliError::Usage(format!("batch JSONL step '{trimmed}': {e}")))?;
            substitute_json_last_ref(&mut val, last_ref.as_deref())?;
            let mut req: farsite_game_proto::GameIpcRequest = if let Ok(full) =
                serde_json::from_value(val.clone())
            {
                full
            } else {
                let command: farsite_game_proto::GameIpcCommand = serde_json::from_value(val)
                    .map_err(|e| CliError::Usage(format!("batch JSONL step '{trimmed}': {e}")))?;
                farsite_game_proto::GameIpcRequest {
                    options: farsite_game_proto::GameRequestOptions::default(),
                    command,
                }
            };
            if req.options.session.is_none() {
                req.options.session = cli.session.clone();
            }
            if req.options.engine.is_none() {
                req.options.engine = cli.engine.map(Into::into);
            }
            if req.options.framework.is_none() {
                req.options.framework = cli.framework.map(Into::into);
            }
            if req.options.ui.is_none() {
                req.options.ui = cli.ui.map(Into::into);
            }
            if req.options.language.is_none() {
                req.options.language = cli.language.map(Into::into);
            }
            if req.options.timeout_ms.is_none() {
                req.options.timeout_ms = cli.timeout_ms;
            }
            req
        } else {
            let tokens = split_batch_line(trimmed, last_ref.as_deref())?;
            let mut argv = vec!["farsite-game".to_string()];
            if let Some(ref s) = cli.session {
                argv.push("--session".into());
                argv.push(s.clone());
            }
            if let Some(eng) = cli.engine {
                let eng_kind: farsite_game_proto::GameEngineKind = eng.into();
                argv.push("--engine".into());
                argv.push(eng_kind.as_str().into());
            }
            if let Some(fw) = cli.framework {
                let fw_kind: farsite_game_proto::GameFrameworkKind = fw.into();
                argv.push("--framework".into());
                argv.push(fw_kind.as_str().into());
            }
            if let Some(ui) = cli.ui {
                let ui_kind: farsite_game_proto::GameUiKind = ui.into();
                argv.push("--ui".into());
                argv.push(ui_kind.as_str().into());
            }
            if let Some(lang) = cli.language {
                let lang_kind: farsite_game_proto::GameLanguageKind = lang.into();
                argv.push("--language".into());
                argv.push(lang_kind.as_str().into());
            }
            if let Some(t) = cli.timeout_ms {
                argv.push("--timeout-ms".into());
                argv.push(t.to_string());
            }
            argv.extend(tokens);
            let step_cli = GameCli::try_parse_from(&argv)
                .map_err(|e| CliError::Usage(format!("batch step '{trimmed}': {e}")))?;
            cli_to_request(&step_cli)?
        };
        let is_find = matches!(req.command, farsite_game_proto::GameIpcCommand::Find(_));
        let resp = transport.send(&req)?;
        if let Some(found_ref) = extract_first_ref(&resp) {
            last_ref = Some(found_ref);
        } else if is_find {
            last_ref = None;
        }
        let failed = response_failed(&resp);
        let step_exit = exit_code_for_response(&resp);
        steps_out.push(serde_json::to_value(&resp).unwrap_or_default());
        if failed {
            let summary = GameIpcResponse::Json {
                value: json!({ "ok": false, "completed": steps_out.len(), "steps": steps_out }),
            };
            return Ok(CliOutcome {
                output: format_response(&summary, cli.json, &cli.fields),
                exit_code: if step_exit != 0 { step_exit } else { 1 },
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

fn substitute_json_last_ref(
    val: &mut serde_json::Value,
    last_ref: Option<&str>,
) -> Result<(), CliError> {
    match val {
        serde_json::Value::String(s) if s == "$last_ref" => {
            let r = last_ref.ok_or_else(|| {
                CliError::Usage(
                    "batch step referenced $last_ref before any ref was produced".into(),
                )
            })?;
            *s = r.to_string();
            Ok(())
        }
        serde_json::Value::Array(arr) => {
            for item in arr {
                substitute_json_last_ref(item, last_ref)?;
            }
            Ok(())
        }
        serde_json::Value::Object(map) => {
            for v in map.values_mut() {
                substitute_json_last_ref(v, last_ref)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_core_cli_subcommands_and_converts_to_ipc_requests() {
        let cli = GameCli::try_parse_from([
            "farsite-game",
            "--session",
            "s1",
            "--json",
            "--fields",
            "hits,count",
            "find",
            "Play",
            "--ui",
            "--strict",
        ])
        .unwrap();
        let req = cli_to_request(&cli).unwrap();
        assert_eq!(req.options.session.as_deref(), Some("s1"));
        assert_eq!(cli.fields, vec!["hits", "count"]);
        assert!(
            matches!(req.command, farsite_game_proto::GameIpcCommand::Find(q) if q.ui_only && q.strict)
        );
    }

    #[test]
    fn accepts_valid_framework_ui_language_triplet_and_sdk_install_subcommand() {
        let ok = GameCli::try_parse_from([
            "farsite-game", "--framework", "raylib", "--ui", "imgui", "--language", "csharp", "launch", "./game",
        ])
        .unwrap();
        let req = cli_to_request(&ok).unwrap();
        assert_eq!(req.options.framework, Some(farsite_game_proto::GameFrameworkKind::Raylib));
        assert_eq!(req.options.ui, Some(farsite_game_proto::GameUiKind::ImGui));
        assert_eq!(req.options.language, Some(farsite_game_proto::GameLanguageKind::Csharp));

        let sdk = GameCli::try_parse_from(["farsite-game", "sdk", "install", "./my-game", "--language", "rust"]).unwrap();
        assert!(sdk.language.is_none());

        for (fw, ui, lang) in [
            ("raylib", "raygui", "c"), ("monogame", "myra", "csharp"),
            ("libgdx", "scene2d", "java"), ("love2d", "custom", "lua"),
            ("bevy", "bevy-ui", "rust"), ("bevy", "egui", "rust"),
            ("phaser", "dom", "ts"), ("sfml", "imgui", "cpp"),
            ("fna", "myra", "csharp"), ("pygame", "pygame_gui", "python"),
            ("pygame", "pygame-gui", "python"), ("cocos-2dx", "cocos-ui", "cpp"),
            ("ren-py", "renpy-screens", "python"),
        ] {
            let cli = GameCli::try_parse_from([
                "farsite-game", "--framework", fw, "--ui", ui, "--language", lang, "targets",
            ])
            .unwrap();
            assert!(cli_to_request(&cli).is_ok());
        }
        for eng in ["gamemaker", "rpgmaker", "rpg-maker", "gdevelop"] {
            let cli = GameCli::try_parse_from(["farsite-game", "--engine", eng, "targets"]).unwrap();
            assert!(cli_to_request(&cli).is_ok());
        }
    }

    #[test]
    fn rejects_incomplete_or_conflicting_framework_ui_language_flags() {
        let invalid: &[&[&str]] = &[
            &["farsite-game", "--framework", "raylib", "--ui", "imgui", "launch", "./game"],
            &["farsite-game", "--framework", "raylib", "--language", "rust", "launch", "./game"],
            &["farsite-game", "--ui", "imgui", "--language", "rust", "targets"],
            &["farsite-game", "--framework", "sdl3", "--ui", "none", "--language", "c", "launch", "./game"],
            &["farsite-game", "--engine", "godot", "--framework", "sdl3", "--ui", "custom", "--language", "c", "launch", "./game"],
            &["farsite-game", "--engine", "sdk", "--language", "rust", "targets"],
        ];
        for args in invalid {
            let ok = GameCli::try_parse_from(*args).ok().and_then(|c| cli_to_request(&c).ok());
            assert!(ok.is_none(), "expected error for {args:?}");
        }
    }

    #[test]
    fn missing_ui_reports_default_ui_module_for_each_framework() {
        for (fw, lang, expected_ui) in [
            ("sdl3", "c", "imgui"),
            ("raylib", "rust", "raygui"),
            ("monogame", "csharp", "myra"),
            ("libgdx", "java", "scene2d"),
            ("love", "lua", "custom"),
            ("bevy", "rust", "bevy-ui"),
            ("phaser", "ts", "dom"),
            ("sfml", "cpp", "imgui"),
            ("fna", "csharp", "myra"),
            ("pygame", "python", "pygame_gui"),
            ("cocos2dx", "cpp", "cocos-ui"),
            ("renpy", "python", "renpy-screens"),
        ] {
            let cli = GameCli::try_parse_from(["farsite-game", "--framework", fw, "--language", lang, "targets"]).unwrap();
            let err = cli_to_request(&cli).unwrap_err().to_string();
            assert!(
                err.contains(&format!("default UI module: `{expected_ui}`")),
                "expected default UI '{expected_ui}' for {fw}, got: {err}"
            );
        }
    }

    #[test]
    fn batch_line_splitter_substitutes_last_ref_and_handles_quotes() {
        let tokens =
            split_batch_line("ui set $last_ref \"Hello World\"", Some("@s1:t2:e9")).unwrap();
        assert_eq!(tokens, vec!["ui", "set", "@s1:t2:e9", "Hello World"]);
        assert!(split_batch_line("ui click $last_ref", None).is_err());
    }

    #[test]
    fn parses_audio_status_and_capture() -> Result<(), Box<dyn std::error::Error>> {
        use farsite_game_proto::{AudioOp, GameIpcCommand};
        let status = GameCli::try_parse_from(["farsite-game", "audio"])?;
        assert!(matches!(
            cli_to_request(&status)?.command,
            GameIpcCommand::Audio(AudioOp::Status)
        ));

        let cap = GameCli::try_parse_from([
            "farsite-game",
            "audio",
            "capture",
            "--duration-ms",
            "250",
            "--out",
            "clip.wav",
        ])?;
        assert!(matches!(
            cli_to_request(&cap)?.command,
            GameIpcCommand::Audio(AudioOp::Capture {
                duration_ms: 250,
                out: Some(_),
                base64: false
            })
        ));
        Ok(())
    }

    #[test]
    fn parses_audio_assertion_and_wait() -> Result<(), Box<dyn std::error::Error>> {
        use farsite_game_proto::{AudioAssertKind, GameAssertOp, GameIpcCommand, WaitCondition};
        let a_src = GameCli::try_parse_from(["farsite-game", "assert", "audio", "source", "BGM"])?;
        assert!(matches!(
            cli_to_request(&a_src)?.command,
            GameIpcCommand::Assert {
                op: GameAssertOp::Audio {
                    check: AudioAssertKind::Source { .. }
                },
                ..
            }
        ));

        let wait =
            GameCli::try_parse_from(["farsite-game", "wait", "--audio", "--timeout", "1000"])?;
        assert!(matches!(
            cli_to_request(&wait)?.command,
            GameIpcCommand::Wait(spec) if spec.conditions == vec![WaitCondition::AudioPlaying]
        ));
        Ok(())
    }
}
