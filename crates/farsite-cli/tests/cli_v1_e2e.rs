use clap::Parser;
use farsite_cli::{Cli, SocketTransport, run_with_transport};
use farsite_daemon::{DaemonConfig, DaemonServer};
use farsite_net::corpus_server::CorpusServer;
use farsite_testkit::{TestSandbox, corpus_root};

fn run_cli(socket: &std::path::Path, args: &[&str]) -> String {
    let mut full = vec!["farsite"];
    full.extend_from_slice(args);
    let cli = Cli::try_parse_from(full).expect("parse cli args");
    let transport = SocketTransport::new(socket, false);
    run_with_transport(&cli, &transport).expect("run cli command")
}

#[tokio::test]
async fn cli_v1_end_to_end_over_local_daemon_socket() {
    let sandbox = TestSandbox::new("cli-v1");
    let corpus = CorpusServer::start(&corpus_root()).await.unwrap();

    let sock_path = sandbox.socket("e2e.sock");
    let _daemon = DaemonServer::start(
        &sock_path,
        DaemonConfig {
            runtime_dir: Some(sandbox.runtime_dir()),
            chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
            ..DaemonConfig::default()
        },
    )
    .await
    .unwrap();

    let sock = sock_path.clone();
    let table_url = format!("{}/06-data-table.html", corpus.base_url());
    let shot_path = sandbox.file("e2e-shot.png");
    let shot_str = shot_path.display().to_string();

    // Run blocking CLI calls off the Tokio reactor thread (just like the real CLI binary).
    tokio::task::spawn_blocking(move || {
        // 1. Open page -> returns compact RegionMap
        let open_out = run_cli(&sock, &["--session", "e2e", "open", &table_url]);
        assert!(open_out.contains("Invoice Table"));
        assert!(open_out.contains("table"));

        // 2. Tabs
        let tabs_json: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--session", "e2e", "--json", "tabs"]))
                .unwrap();
        assert_eq!(tabs_json["value"]["tabs"].as_array().unwrap().len(), 1);

        // 3. Map & Zoom
        let map_json: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--session", "e2e", "--json", "map"]))
                .unwrap();
        let table_region = map_json["regions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["kind"] == "table")
            .expect("table region")["id"]
            .as_str()
            .unwrap()
            .to_string();

        let zoom_json: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "e2e", "--json", "zoom", &table_region],
        ))
        .unwrap();
        let first_ref = zoom_json["nodes"][0]["ref"].as_str().unwrap().to_string();
        assert_eq!(first_ref.parse::<farsite_proto::SnapshotRef>().unwrap().generation, map_json["generation"].as_u64().unwrap());

        // 4. Extract structured table JSON
        let extract_json: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &[
                "--session",
                "e2e",
                "--json",
                "extract",
                &table_region,
                "--format",
                "table",
            ],
        ))
        .unwrap();
        assert_eq!(extract_json["value"]["rows"][0][1], "Acme Corp");

        // 5. DevTools `dom` + `perf` + `diag`
        let dom_json: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &[
                "--session",
                "e2e",
                "--json",
                "dom",
                &first_ref,
                "--styles",
                "--html",
                "--listeners",
            ],
        ))
        .unwrap();
        assert_eq!(dom_json["value"]["tag"], "button");

        let perf_json: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--session", "e2e", "--json", "perf"]))
                .unwrap();
        assert!(perf_json["value"]["dom_nodes"].as_u64().unwrap() > 10);

        let diag_json: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--session", "e2e", "--json", "diag"]))
                .unwrap();
        assert!(diag_json["value"]["failed_requests"].as_array().unwrap().is_empty());

        // 6. Attach / Detach chromeless viewport without losing state
        let att = run_cli(&sock, &["--session", "e2e", "attach", "1"]);
        assert!(att.contains("attached"));
        let det = run_cli(&sock, &["--session", "e2e", "detach", "1"]);
        assert!(det.contains("detached"));

        // 7. Annotated screenshot
        let shot_json: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "e2e", "--json", "shot", "--annotate", "--out", &shot_str],
        ))
        .unwrap();
        assert!(shot_json["value"]["annotated_targets"].as_u64().unwrap() >= 4);
        let bytes = std::fs::read(&shot_path).unwrap();
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    })
    .await
    .unwrap();
}
