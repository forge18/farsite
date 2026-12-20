use crate::run_cli;
use farsite_daemon::{DaemonConfig, DaemonServer};
use farsite_net::corpus_server::CorpusServer;
use farsite_testkit::{TestSandbox, corpus_root};
use serde_json::Value;
use std::path::Path;

struct RecipeFixture {
    _daemon: DaemonServer,
    _corpus: CorpusServer,
    _sandbox: TestSandbox,
    socket: std::path::PathBuf,
    tabs_url: String,
    drift_url: String,
    recipe: String,
}

impl RecipeFixture {
    async fn start() -> Self {
        let sandbox = TestSandbox::new("recipe");
        let corpus = CorpusServer::start(&corpus_root()).await.unwrap();
        let socket = sandbox.socket("recipe.sock");
        let daemon = DaemonServer::start(&socket, DaemonConfig {
            runtime_dir: Some(sandbox.runtime_dir()),
            chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
            ..DaemonConfig::default()
        }).await.unwrap();
        let recipe = sandbox.file("recipe.json").display().to_string();
        let tabs_url = format!("{}/15-spa-tabs-routing.html", corpus.base_url());
        let drift_url = format!("{}/01-static-article.html", corpus.base_url());
        Self { _sandbox: sandbox, _daemon: daemon, _corpus: corpus, socket, tabs_url, drift_url, recipe }
    }
}

fn json_command(socket: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&run_cli(socket, args)).unwrap()
}

fn record_recipe(socket: &Path, tabs_url: &str, recipe: &str) {
    let open = json_command(socket, &["--session", "rec", "--json", "open", tabs_url]);
    let region = open["regions"][0]["id"].as_str().unwrap();
    for name in ["Billing", "API Keys"] {
        let zoom = json_command(socket, &["--session", "rec", "--json", "zoom", region]);
        let target = zoom["nodes"].as_array().unwrap().iter()
            .find(|n| n["name"] == name).unwrap()["ref"].as_str().unwrap();
        run_cli(socket, &["--session", "rec", "act", target, "click"]);
    }
    let exported = json_command(socket, &["--session", "rec", "--json", "export", "--recipe", recipe]);
    assert_eq!(exported["value"]["steps"], 2);
}

#[tokio::test]
async fn records_trace_exports_recipe_and_replays_fast() {
    let fixture = RecipeFixture::start().await;
    let socket = fixture.socket.clone();
    let tabs = fixture.tabs_url.clone();
    let recipe = fixture.recipe.clone();
    tokio::task::spawn_blocking(move || {
        record_recipe(&socket, &tabs, &recipe);
        run_cli(&socket, &["--session", "rep", "open", &tabs]);
        let replay = json_command(&socket, &["--session", "rep", "--json", "replay", &recipe]);
        assert_eq!(replay["value"]["replayed"], true);
        assert_eq!(replay["value"]["steps_completed"], 2);
        assert!(replay["value"]["fallback_reason"].is_null());
    }).await.unwrap();
}

#[tokio::test]
async fn recipe_replay_falls_back_on_drift() {
    let fixture = RecipeFixture::start().await;
    let socket = fixture.socket.clone();
    let tabs = fixture.tabs_url.clone();
    let drift = fixture.drift_url.clone();
    let recipe = fixture.recipe.clone();
    tokio::task::spawn_blocking(move || {
        record_recipe(&socket, &tabs, &recipe);
        run_cli(&socket, &["--session", "drift", "open", &drift]);
        let result = json_command(&socket, &["--session", "drift", "--json", "replay", &recipe]);
        assert_eq!(result["value"]["replayed"], false);
        assert!(result["value"]["fallback_reason"].as_str().is_some());
    }).await.unwrap();
}
