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
async fn records_trace_exports_recipe_replays_fast_and_falls_back_on_drift() {
    let sandbox = TestSandbox::new("recipe");
    let corpus = CorpusServer::start(&corpus_root()).await.unwrap();

    let sock_path = sandbox.socket("recipe.sock");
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

    let recipe_path = sandbox.file("recipe.json");
    let recipe_str = recipe_path.display().to_string();
    let tabs_url = format!("{}/15-spa-tabs-routing.html", corpus.base_url());
    let drift_url = format!("{}/01-static-article.html", corpus.base_url());
    let sock = sock_path.clone();

    tokio::task::spawn_blocking(move || {
        // 1. Open SPA tabs page and click Billing + API Keys tabs (recorded into session trace)
        let open_json: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "rec", "--json", "open", &tabs_url],
        ))
        .unwrap();
        let tablist_r = open_json["regions"][0]["id"].as_str().unwrap().to_string();
        let zoom1: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "rec", "--json", "zoom", &tablist_r],
        ))
        .unwrap();
        let billing_ref = zoom1["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == "Billing")
            .unwrap()["ref"]
            .as_str()
            .unwrap()
            .to_string();

        let _ = run_cli(&sock, &["--session", "rec", "act", &billing_ref, "click"]);

        let zoom2: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "rec", "--json", "zoom", &tablist_r],
        ))
        .unwrap();
        let keys_ref = zoom2["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == "API Keys")
            .unwrap()["ref"]
            .as_str()
            .unwrap()
            .to_string();
        let _ = run_cli(&sock, &["--session", "rec", "act", &keys_ref, "click"]);

        // 2. Export PII-free recipe
        let exported: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "rec", "--json", "export", "--recipe", &recipe_str],
        ))
        .unwrap();
        assert_eq!(exported["value"]["steps"], 2);

        // 3. Open fresh session and replay deterministically without live fallback
        let _ = run_cli(&sock, &["--session", "rep", "open", &tabs_url]);
        let replay: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "rep", "--json", "replay", &recipe_str],
        ))
        .unwrap();
        assert_eq!(replay["value"]["replayed"], true);
        assert_eq!(replay["value"]["steps_completed"], 2);
        assert!(replay["value"]["fallback_reason"].is_null());

        // 4. Replay on a drifted/different page fails closed cleanly with fallback_reason
        let _ = run_cli(&sock, &["--session", "drift", "open", &drift_url]);
        let drifted: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "drift", "--json", "replay", &recipe_str],
        ))
        .unwrap();
        assert_eq!(drifted["value"]["replayed"], false);
        assert!(drifted["value"]["fallback_reason"].as_str().is_some());
    })
    .await
    .unwrap();
}
