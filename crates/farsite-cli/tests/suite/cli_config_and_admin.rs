//! Local administrative CLI contracts that do not need a browser process.
use clap::Parser;
use farsite_web::{Cli, Commands, CliShell, SkillSubcommand, AGENT_SKILL_MD};

#[test]
fn completion_scripts_are_generated_for_each_supported_shell() {
    for shell in [CliShell::Bash, CliShell::Zsh, CliShell::Fish, CliShell::Powershell] {
        let parsed = Cli::try_parse_from(["farsite", "completions", &format!("{shell:?}").to_ascii_lowercase()]).unwrap();
        let Commands::Completions { shell: actual } = parsed.command else { panic!("completion command"); };
        assert_eq!(actual, shell);
        let script = farsite_web::completions::generate_completions(actual);
        assert!(!script.is_empty());
        assert!(script.contains("farsite-web"));
    }
    assert!(Cli::try_parse_from(["farsite", "completions", "unknown"]).is_err());
}

#[test]
fn skill_print_and_install_use_the_embedded_skill() {
    let parsed = Cli::try_parse_from(["farsite", "skill", "print"]).unwrap();
    assert!(matches!(parsed.command, Commands::Skill { op: SkillSubcommand::Print }));
    assert!(AGENT_SKILL_MD.contains("name: farsite-web"));
    let sandbox = farsite_testkit::TestSandbox::new("cli-admin-skill");
    let dir = sandbox.path().to_str().unwrap();
    let parsed = Cli::try_parse_from(["farsite", "skill", "install", "--target", "all", "--dir", dir]).unwrap();
    let Commands::Skill { op: SkillSubcommand::Install { target, dir } } = parsed.command else { panic!("skill install command"); };
    let paths = farsite_web::completions::install_skill(target, dir.as_deref()).unwrap();
    assert!(!paths.is_empty());
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), AGENT_SKILL_MD);
}

#[test]
fn project_config_discovery_override_and_strict_error() {
    let sandbox = farsite_testkit::TestSandbox::new("cli-config-discovery");
    let nested = sandbox.dir("parent/child");
    std::fs::write(sandbox.file("parent/.farsite.toml"), "[farsite]\nengine = \"firefox\"\ntimeout = 125\n").unwrap();
    let mut cli = Cli::try_parse_from(["farsite", "--timeout", "200", "map"]).unwrap();
    farsite_web::config::apply_project_config_from_dir(&mut cli, nested).unwrap();
    assert!(matches!(cli.engine, Some(farsite_web::CliEngineKind::Firefox)));
    assert_eq!(cli.timeout, Some(200));
    std::fs::write(sandbox.file("parent/.farsite.toml"), "unknown_key = true\n").unwrap();
    let error = farsite_web::config::apply_project_config_from_dir(&mut cli, sandbox.dir("parent/child")).unwrap_err();
    assert!(error.contains("unknown config key 'unknown_key'"));
}

#[tokio::test]
async fn max_bytes_and_cursor_paginate_real_daemon_response_and_reject_bad_cursor() {
    use farsite_web::{SocketTransport, run_with_transport};
    use farsite_daemon::{DaemonConfig, DaemonServer};
    let sandbox = farsite_testkit::TestSandbox::new("cli-cursor-daemon");
    let socket = sandbox.socket("d.sock");
    let _daemon = DaemonServer::start(&socket, DaemonConfig::default()).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let transport = SocketTransport::new(socket, false);
        let first_cli = Cli::try_parse_from(["farsite", "--json", "--max-bytes", "30", "daemon", "status"]).unwrap();
        let first = run_with_transport(&first_cli, &transport).unwrap();
        let value: serde_json::Value = serde_json::from_str(&first).unwrap();
        let next = value["next_cursor"].as_u64().expect("continuation cursor");
        let page_cli = Cli::try_parse_from(["farsite", "--json", "--max-bytes", "30", "--cursor", &next.to_string(), "daemon", "status"]).unwrap();
        let page: serde_json::Value = serde_json::from_str(&run_with_transport(&page_cli, &transport).unwrap()).unwrap();
        assert!(page["chunk"].as_str().is_some());
        let bad = Cli::try_parse_from(["farsite", "--json", "--cursor", "999999", "daemon", "status"]).unwrap();
        assert!(run_with_transport(&bad, &transport).unwrap().contains("truncated"));
    }).await.unwrap();
}

#[tokio::test]
async fn json_envelope_preserves_error_diagnostics_and_nonzero_exit() {
    use farsite_web::{SocketTransport, run_with_transport_status};
    use farsite_daemon::{DaemonConfig, DaemonServer};
    let sandbox = farsite_testkit::TestSandbox::new("cli-json-envelope");
    let socket = sandbox.socket("d.sock");
    let _daemon = DaemonServer::start(&socket, DaemonConfig::default()).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let transport = SocketTransport::new(socket, false);
        for (args, expected) in [(&["--json", "daemon", "status"][..], 0), (&["--json", "eval", "document.title"][..], 1)] {
            let cli = Cli::try_parse_from(["farsite"].into_iter().chain(args.iter().copied())).unwrap();
            let result = run_with_transport_status(&cli, &transport).unwrap();
            assert_eq!(result.exit_code, expected);
            let envelope: serde_json::Value = serde_json::from_str(&result.output).unwrap();
            assert!(envelope.get("status").is_some());
        }
    }).await.unwrap();
}

#[tokio::test]
async fn doctor_and_daemon_logs_execute_over_daemon_socket() {
    use farsite_web::{SocketTransport, run_with_transport};
    use farsite_daemon::{DaemonConfig, DaemonServer};
    let sandbox = farsite_testkit::TestSandbox::new("cli-admin-socket");
    let socket = sandbox.socket("d.sock");
    let _daemon = DaemonServer::start(&socket, DaemonConfig { runtime_dir: Some(sandbox.runtime_dir()), ..DaemonConfig::default() }).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let transport = SocketTransport::new(socket, false);
        let doctor = Cli::try_parse_from(["farsite", "--json", "doctor"]).unwrap();
        let value: serde_json::Value = serde_json::from_str(&run_with_transport(&doctor, &transport).unwrap()).unwrap();
        assert!(value["value"].get("browsers").is_some());
        let logs = Cli::try_parse_from(["farsite", "--json", "daemon", "logs", "--lines", "2"]).unwrap();
        let value: serde_json::Value = serde_json::from_str(&run_with_transport(&logs, &transport).unwrap()).unwrap();
        assert!(value["value"].get("lines").is_some());
    }).await.unwrap();
}

#[test]
fn stdio_session_recovers_from_bad_lines_and_enforces_policy_monotonicity() {
    use farsite_web::{DaemonTransport, CliError};
    use farsite_proto::{IpcRequest, IpcResponse};
    use std::cell::RefCell;
    struct Capture(RefCell<Vec<IpcRequest>>);
    impl DaemonTransport for Capture {
        fn send(&self, request: &IpcRequest) -> Result<IpcResponse, CliError> {
            self.0.borrow_mut().push(request.clone());
            Ok(IpcResponse::Text { content: "ok".into() })
        }
    }
    let cli = Cli::try_parse_from(["farsite", "--read-only-http", "--allow-origin", "https://allowed.test", "stdio"]).unwrap();
    let capture = Capture(RefCell::new(Vec::new()));
    let mut out = Vec::new();
    farsite_web::stdio::run_stdio_loop(&cli, &capture, "daemon status\n{bad json\n--allow-origin https://evil.test daemon status\n".as_bytes(), &mut out).unwrap();
    assert_eq!(String::from_utf8(out).unwrap().lines().count(), 3);
    let requests = capture.0.borrow();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|req| req.options.http_policy.read_only_http));
    assert_eq!(requests[0].options.http_policy.allow_origins, ["https://allowed.test"]);
    assert!(requests.iter().all(|req| !req.options.http_policy.allow_origins.iter().any(|o| o.contains("evil.test"))));
}
