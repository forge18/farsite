//! Integration tests for modern web gap closures:
//! - Chrome `<a href>` default link navigation + `preventDefault()` + history `back`/`forward`
//! - `scene` introspection (SVG / custom `window.__farsiteScene()`)
//! - `clock step`, `scroll --ref`, `storage indexeddb|cache`, and `targets`/`attach-target` routing


use crate::common::{eval_text, shared_daemon, req};
use farsite_proto::{
    ActionOp, ClockOp, FindQuery, IpcCommand, IpcResponse, RequestOptions, SnapshotRef, StorageOp,
    StorageScope,
};
use farsite_testkit::{start_http_server};

async fn spawn_web_gap_server() -> String {
    start_http_server(|path, _| match path {
        "/details" => (
            "text/html; charset=utf-8",
            "<!doctype html><html><head><title>Details Page</title></head>\
             <body><h1>Item Details</h1><a id='home' href='/'>Back Home</a></body></html>"
                .to_string(),
        ),
        _ => (
            "text/html; charset=utf-8",
            r#"<!doctype html><html><head><title>Web Gaps Home</title></head><body>
            <main>
              <h1>Home</h1>
              <a id="go-details" href="/details">Open Details</a>
              <a id="blocked-link" href="/details">Blocked Link</a>
              <div id="scroller" style="overflow:auto;height:80px"><p>Line 1</p><p>Line 2</p></div>
              <svg id="chart" width="200" height="100">
                <rect id="bar-a" x="10" y="10" width="40" height="60" aria-label="Revenue Q1"></rect>
              </svg>
            </main>
            <script>
              document.getElementById('blocked-link').addEventListener('click', function(e) {
                e.preventDefault();
                globalThis.__blocked = 1;
              });
              globalThis.__farsiteScene = function() {
                return {
                  nodes: [
                    { id: 'hero', name: 'Hero', kind: 'Sprite', x: 50, y: 60, width: 32, height: 32, visible: true }
                  ]
                };
              };
            </script>
            </body></html>"#
                .to_string(),
        ),
    })
    .await
}

async fn find_ref(
    daemon: &mut crate::common::SessionGuard,
    opts: &RequestOptions,
    query: &str,
) -> SnapshotRef {
    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::Find(FindQuery {
                query: query.into(),
                limit: 5,
                ..FindQuery::default()
            }),
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Find Json for {query:?}");
    };
    value["hits"][0]["ref"]
        .as_str()
        .unwrap_or_else(|| panic!("no ref hit for {query:?}: {value}"))
        .parse()
        .unwrap()
}

async fn open_link_page() -> (crate::common::SessionGuard, RequestOptions) {
    let mut daemon = shared_daemon("web-gaps-links").await;
    let opts = RequestOptions::default();
    let base = spawn_web_gap_server().await;

    let IpcResponse::Map(home_map) = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Map on open");
    };
    assert_eq!(home_map.title, "Web Gaps Home");

    (daemon, opts)
}

#[tokio::test]
async fn chrome_link_navigation_respects_prevent_default() {
    let (mut daemon, opts) = open_link_page().await;
    // Clicking a preventDefault() link stays on the current page.
    let blocked_ref = find_ref(&mut daemon, &opts, "Blocked Link").await;
    let _ = daemon
        .handle_request(req(
            IpcCommand::Act {
                target: blocked_ref,
                action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None },
                adaptive_key: None,
            },
            opts.clone(),
        ))
        .await;
    assert_eq!(eval_text(&mut daemon, &opts, "globalThis.__blocked").await, "1");
}

#[tokio::test]
async fn chrome_link_navigation_updates_history() {
    let (mut daemon, opts) = open_link_page().await;
    // Clicking a regular <a href="/details"> navigates and updates history.
    let details_ref = find_ref(&mut daemon, &opts, "Open Details").await;
    let IpcResponse::Diff { .. } = daemon
        .handle_request(req(
            IpcCommand::Act {
                target: details_ref,
                action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None },
                adaptive_key: None,
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Diff on link click");
    };
    let IpcResponse::Map(details_map) = daemon
        .handle_request(req(IpcCommand::Map, opts.clone()))
        .await
    else {
        panic!("expected Map after link nav");
    };
    assert_eq!(details_map.title, "Details Page");
    assert!(details_map.url.ends_with("/details"));

    // Back returns to Home, forward returns to Details.
    let IpcResponse::Map(back_map) = daemon
        .handle_request(req(IpcCommand::Back, opts.clone()))
        .await
    else {
        panic!("expected Map on back");
    };
    assert_eq!(back_map.title, "Web Gaps Home");
    let IpcResponse::Map(fwd_map) = daemon
        .handle_request(req(IpcCommand::Forward, opts.clone()))
        .await
    else {
        panic!("expected Map on forward");
    };
    assert_eq!(fwd_map.title, "Details Page");
}

#[tokio::test]
async fn scene_clock_step_storage_and_targets_commands_dispatch() {
    let mut daemon = shared_daemon("web-gaps-cmds").await;
    let opts = RequestOptions::default();
    let base = spawn_web_gap_server().await;

    let IpcResponse::Map(_) = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Map");
    };

    // Scene inspects custom hook on Chrome.
    let IpcResponse::Json { value: scene } = daemon
        .handle_request(req(
            IpcCommand::Scene {
                target: None,
                limit: 50,
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Scene Json");
    };
    assert_eq!(scene["adapter"], "custom");
    assert_eq!(scene["nodes"][0]["id"], "hero");

    // Clock step + IndexedDB/CacheStorage dispatch cleanly.
    for cmd in [
        IpcCommand::Clock {
            op: ClockOp::Step { frames: 3, fps: 60 },
        },
        IpcCommand::Storage {
            scope: StorageScope::IndexedDb,
            op: StorageOp::List,
        },
        IpcCommand::Storage {
            scope: StorageScope::CacheStorage,
            op: StorageOp::List,
        },
    ] {
        assert!(matches!(
            daemon.handle_request(req(cmd, opts.clone())).await,
            IpcResponse::Json { .. }
        ));
    }

    // The default browser exposes real CDP targets while running.
    let IpcResponse::Json { value } = daemon.handle_request(req(IpcCommand::Targets, opts.clone())).await
        else { panic!("expected Chrome targets"); };
    assert!(value["targets"].as_array().is_some_and(|targets| !targets.is_empty()));

}
