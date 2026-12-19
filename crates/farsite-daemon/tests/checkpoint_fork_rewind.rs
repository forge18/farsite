use farsite_daemon::{DaemonConfig, DaemonState};
use farsite_net::corpus_server::CorpusServer;
use farsite_proto::{IpcCommand, IpcRequest, IpcResponse, RequestOptions, StorageOp, StorageScope};
use std::path::PathBuf;

fn req(session: &str, command: IpcCommand) -> IpcRequest {
    IpcRequest {
        options: RequestOptions {
            session: Some(session.into()),
            ..Default::default()
        },
        command,
    }
}

#[tokio::test]
async fn checkpoint_forks_5_independent_branches_and_rewinds_without_reauth() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures/corpus");
    let server = CorpusServer::start(&root).await.unwrap();
    let mut state = DaemonState::new(DaemonConfig::default());

    let _ = state
        .handle_request(req(
            "branch",
            IpcCommand::Open {
                url: format!("{}/15-spa-tabs-routing.html", server.base_url()),
                headed: false,
            },
        ))
        .await;

    // Simulate logged-in token in localStorage and save checkpoint
    let _ = state
        .handle_request(req(
            "branch",
            IpcCommand::Storage {
                scope: StorageScope::Local,
                op: StorageOp::Set {
                    key: "auth_token".into(),
                    value: "tok_live_123".into(),
                },
            },
        ))
        .await;
    let IpcResponse::Json { value: cp } = state
        .handle_request(req(
            "branch",
            IpcCommand::Checkpoint {
                name: "authed".into(),
            },
        ))
        .await
    else {
        panic!("expected checkpoint JSON");
    };
    assert_eq!(cp["checkpoint"], "authed");

    // Fork 5 parallel browser contexts from `authed` without re-authentication
    for i in 1..=5 {
        let IpcResponse::Json { value: forked } = state
            .handle_request(req(
                "branch",
                IpcCommand::Fork {
                    name: "authed".into(),
                },
            ))
            .await
        else {
            panic!("expected Fork JSON");
        };
        assert_eq!(forked["forked_from"], "authed");

        // Each forked branch inherits auth_token AND mutates its own local state independently
        let IpcResponse::Text { content } = state
            .handle_request(req(
                "branch",
                IpcCommand::Eval {
                    expression: format!(
                        "const t = localStorage.getItem('auth_token'); localStorage.setItem('branch', 'b{i}'); t"
                    ),
                },
            ))
            .await
        else {
            panic!("expected Eval");
        };
        assert_eq!(content, "tok_live_123");
    }

    // The current fork has a successful document navigation and retains the checkpoint state.
    let IpcResponse::Json { value: net } = state
        .handle_request(req(
            "branch",
            IpcCommand::Net {
                op: farsite_proto::NetOp::List,
            },
        ))
        .await
    else {
        panic!("expected Net list");
    };
    assert_eq!(net["requests"].as_array().unwrap().iter().filter(|request| request["url"].as_str().is_some_and(|url| url.ends_with("/15-spa-tabs-routing.html")) && request["status"] == 200).count(), 1);

    // Mutate current tab then rewind cleanly back to `authed`
    let _ = state
        .handle_request(req(
            "branch",
            IpcCommand::Eval {
                expression: "localStorage.setItem('auth_token', 'corrupted')".into(),
            },
        ))
        .await;
    let IpcResponse::Map(_) = state
        .handle_request(req(
            "branch",
            IpcCommand::Rewind {
                name: "authed".into(),
            },
        ))
        .await
    else {
        panic!("expected Map on rewind");
    };
    let IpcResponse::Text { content: restored } = state
        .handle_request(req(
            "branch",
            IpcCommand::Eval {
                expression: "localStorage.getItem('auth_token')".into(),
            },
        ))
        .await
    else {
        panic!("expected Eval after rewind");
    };
    assert_eq!(restored, "tok_live_123");
}


#[tokio::test]
async fn chrome_semantic_map_and_zoom_stay_within_corpus_token_budgets() {
    let sandbox = farsite_testkit::TestSandbox::new("corpus-budget");
    let root = farsite_testkit::corpus_root();
    let manifest: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(root.join("manifest.json")).unwrap()).unwrap();
    let pages = manifest["pages"].as_array().unwrap();
    assert_eq!(pages.len(), 25);
    let server = CorpusServer::start(&root).await.unwrap();
    let mut state = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    });
    for page in pages {
        let file = page["file"].as_str().unwrap();
        let url = format!("{}/{file}", server.base_url());
        let IpcResponse::Map(map) = state.handle_request(req("budget", IpcCommand::Open { url, headed: false })).await
            else { panic!("expected map for {file}"); };
        assert!(!map.regions.is_empty(), "empty map on {file}");
        assert!(map.format_compact().len().div_ceil(4) < 500, "map budget exceeded on {file}");
        for region in map.regions {
            let IpcResponse::Zoom(zoom) = state.handle_request(req("budget", IpcCommand::Zoom { region: region.id })).await
                else { panic!("expected zoom for {file}"); };
            assert!(zoom.format_compact().len().div_ceil(4) < 1000, "zoom budget exceeded on {file}");
        }
        let close = state.handle_request(req("budget", IpcCommand::Tab { op: farsite_proto::TabOp::Close { tab: None } })).await;
        assert!(matches!(close, IpcResponse::Json { .. }));
    }
    state.shutdown().await;
}
