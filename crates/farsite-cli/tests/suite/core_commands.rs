//! Keep the CLI table inspection, diagnostics, attachment, and image output contracts covered.
use clap::Parser;
use crate::run_cli;
use farsite_web::{Cli, Commands, SkillSubcommand, SocketTransport, run_with_transport_status};
use farsite_daemon::{DaemonConfig, DaemonServer};
use farsite_net::corpus_server::CorpusServer;
use farsite_testkit::{TestSandbox, corpus_root};
use serde_json::Value;
use std::path::{Path, PathBuf};

struct TableFixture {
    _daemon: DaemonServer,
    _corpus: CorpusServer,
    socket: PathBuf,
    url: String,
    sandbox: TestSandbox,
}

impl TableFixture {
    async fn start() -> Self {
        let sandbox = TestSandbox::new("cli-table");
        let corpus = CorpusServer::start(&corpus_root()).await.unwrap();
        let socket = sandbox.socket("e2e.sock");
        let daemon = DaemonServer::start(
            &socket,
            DaemonConfig {
                runtime_dir: Some(sandbox.runtime_dir()),
                chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
                ..DaemonConfig::default()
            },
        )
        .await
        .unwrap();
        let url = format!("{}/06-data-table.html", corpus.base_url());
        Self { sandbox, _corpus: corpus, _daemon: daemon, socket, url }
    }

    fn open(&self) -> String {
        run_cli(&self.socket, &["--session", "e2e", "open", &self.url])
    }

    fn run_json(&self, args: &[&str]) -> Value {
        table_json(&self.socket, args)
    }

    fn table_region(&self) -> (Value, String) {
        let map = self.run_json(&["map"]);
        let region = map["regions"].as_array().unwrap().iter()
            .find(|r| r["kind"] == "table").expect("table region")["id"]
            .as_str().unwrap().to_string();
        (map, region)
    }
}

fn table_json(socket: &Path, args: &[&str]) -> Value {
    let mut full = vec!["--session", "e2e", "--json"];
    full.extend_from_slice(args);
    serde_json::from_str(&run_cli(socket, &full)).unwrap()
}

#[tokio::test]
async fn open_tabs_map_zoom_and_extract_table() {
    let fixture = TableFixture::start().await;
    tokio::task::spawn_blocking(move || {
        let open_out = fixture.open();
        assert!(open_out.contains("Invoice Table"));
        assert!(open_out.contains("table"));
        let tabs = fixture.run_json(&["tabs"]);
        assert_eq!(tabs["value"]["tabs"].as_array().unwrap().len(), 1);
        let (map, region) = fixture.table_region();
        let zoom = fixture.run_json(&["zoom", &region]);
        let first_ref: farsite_proto::SnapshotRef = zoom["nodes"][0]["ref"]
            .as_str().unwrap().parse().unwrap();
        assert_eq!(first_ref.generation, map["generation"].as_u64().unwrap());
        let extracted = fixture.run_json(&["extract", &region, "--format", "table"]);
        assert_eq!(extracted["value"]["rows"][0][1], "Acme Corp");
    }).await.unwrap();
}

#[tokio::test]
async fn table_dom_performance_and_diagnostics() {
    let fixture = TableFixture::start().await;
    tokio::task::spawn_blocking(move || {
        fixture.open();
        let (_, region) = fixture.table_region();
        let zoom = fixture.run_json(&["zoom", &region]);
        let first_ref = zoom["nodes"][0]["ref"].as_str().unwrap();
        let dom = fixture.run_json(&["dom", first_ref, "--styles", "--html", "--listeners"]);
        assert_eq!(dom["value"]["tag"], "button");
        let perf = fixture.run_json(&["perf"]);
        assert!(perf["value"]["dom_nodes"].as_u64().unwrap() > 10);
        let diag = fixture.run_json(&["diag"]);
        assert!(diag["value"]["failed_requests"].as_array().unwrap().is_empty());
    }).await.unwrap();
}

#[tokio::test]
async fn attach_detach_and_annotated_screenshot() {
    let fixture = TableFixture::start().await;
    tokio::task::spawn_blocking(move || {
        fixture.open();
        let att = run_cli(&fixture.socket, &["--session", "e2e", "attach", "1"]);
        assert!(att.contains("attached"));
        let det = run_cli(&fixture.socket, &["--session", "e2e", "detach", "1"]);
        assert!(det.contains("detached"));
        let shot_path = fixture.sandbox.file("e2e-shot.png");
        let shot_str = shot_path.display().to_string();
        let shot = fixture.run_json(&["shot", "--annotate", "--out", &shot_str]);
        assert!(shot["value"]["annotated_targets"].as_u64().unwrap() >= 4);
        assert!(std::fs::read(&shot_path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
    }).await.unwrap();
}

#[tokio::test]
async fn cli_exit_codes_and_json_envelope_are_stable() {
    let fixture = TableFixture::start().await;
    tokio::task::spawn_blocking(move || {
        let run = |args: &[&str]| {
            let mut full = vec!["farsite", "--session", "e2e", "--json"];
            full.extend_from_slice(args);
            let cli = Cli::try_parse_from(full).unwrap();
            run_with_transport_status(&cli, &SocketTransport::new(fixture.socket.clone(), false)).unwrap()
        };
        let opened = run(&["open", &fixture.url]);
        assert_eq!(opened.exit_code, 0);
        assert_eq!(serde_json::from_str::<Value>(&opened.output).unwrap()["status"], "map");
        for (needle, code) in [("Acme Corp", 0), ("missing text", 1)] {
            let result = run(&["assert", "text", needle]);
            assert_eq!(result.exit_code, code, "assert text {needle}: {}", result.output);
            assert_eq!(serde_json::from_str::<Value>(&result.output).unwrap()["status"], "json");
        }
        assert_eq!(Cli::try_parse_from(["farsite", "unknown-command"]).unwrap_err().exit_code(), 2);
    }).await.unwrap();
}

#[test]
fn completions_skill_install_and_output_cursor_are_usable() {
    let parsed = Cli::try_parse_from(["farsite", "completions", "bash"]).unwrap();
    let Commands::Completions { shell } = parsed.command else {
        panic!("completion command");
    };
    let script = farsite_web::completions::generate_completions(shell);
    assert!(script.contains("audit-ui") && script.contains("--max-bytes"));
    let sandbox = TestSandbox::new("cli-ergonomics");
    let dir = sandbox.path().to_str().unwrap();
    let parsed = Cli::try_parse_from([
        "farsite", "skill", "install", "--target", "all", "--dir", dir,
    ])
    .unwrap();
    let Commands::Skill {
        op: SkillSubcommand::Install { target, dir },
    } = parsed.command
    else {
        panic!("skill install command");
    };
    let paths = farsite_web::completions::install_skill(target, dir.as_deref()).unwrap();
    assert_eq!(std::fs::read_to_string(&paths[0]).unwrap(), farsite_web::AGENT_SKILL_MD);
    let response = farsite_proto::IpcResponse::Text { content: "abcdef".into() };
    let first = Cli::try_parse_from(["farsite", "--max-bytes", "3", "eval", "true"])
        .unwrap()
        .format_response(&response);
    let next = Cli::try_parse_from([
        "farsite", "--max-bytes", "3", "--cursor", "3", "eval", "true",
    ])
    .unwrap()
    .format_response(&response);
    assert!(first.contains("abc") && first.contains("--cursor 3"));
    assert!(next.contains("def") && next.contains("bytes 3..6/7"));
}
