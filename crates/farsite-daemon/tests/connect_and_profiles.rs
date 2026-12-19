//! Phase 12.1 & 12.4 integration tests: `--connect`, `session detach`, `--profile-dir` lock & persistence, and `install --list`.

mod common;

use common::{isolated_daemon, req};
#[cfg(feature = "live-chrome")]
use farsite_proto::EngineKind;
use farsite_proto::{IpcCommand, IpcResponse, RequestOptions};
use farsite_testkit::{TestSandbox, start_html_server};

#[tokio::test]
async fn install_list_reports_native_chrome_firefox_and_webkit() {
    let sandbox = TestSandbox::new("p12-install-list");
    let mut daemon = isolated_daemon(&sandbox);

    let resp = daemon
        .handle_request(req(IpcCommand::InstallList, RequestOptions::default()))
        .await;
    let IpcResponse::Json { value } = resp else {
        panic!("expected Json response, got {resp:?}");
    };
    let browsers = value["browsers"].as_array().expect("browsers array");
    assert_eq!(browsers.len(), 4);
    assert_eq!(browsers[0]["engine"], "native");
    assert_eq!(browsers[0]["installed"], true);
    assert_eq!(browsers[0]["source"], "built_in");
    assert_eq!(browsers[1]["engine"], "chrome");
    assert_eq!(browsers[2]["engine"], "firefox");
    assert_eq!(browsers[3]["engine"], "webkit");
}

#[test]
fn profile_lock_blocks_concurrent_use_and_releases_on_drop() {
    let sandbox = TestSandbox::new("p12-profile-lock");
    let profile_dir = sandbox.path().join("persistent-profile");

    let lock1 = farsite_cdp::acquire_profile_lock(&profile_dir).expect("first lock succeeds");
    assert!(lock1.exists());

    let err = farsite_cdp::acquire_profile_lock(&profile_dir)
        .expect_err("second concurrent lock must fail");
    assert!(
        err.to_string().contains("locked") || err.to_string().contains("lock"),
        "unexpected lock error: {err}"
    );

    let _ = std::fs::remove_file(&lock1);
    let lock2 = farsite_cdp::acquire_profile_lock(&profile_dir)
        .expect("re-acquiring after lock release succeeds");
    let _ = std::fs::remove_file(&lock2);
}

#[tokio::test]
async fn session_detach_removes_session_cleanly() {
    let sandbox = TestSandbox::new("p12-detach-native");
    let mut daemon = isolated_daemon(&sandbox);
    let base = start_html_server("<html><head><title>Detach</title></head><body>Hi</body></html>").await;

    let opts = RequestOptions {
        session: Some("work".into()),
        ..RequestOptions::default()
    };
    let open = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            opts.clone(),
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));
    assert!(daemon.has_session("work"));

    let det = daemon
        .handle_request(req(
            IpcCommand::SessionDetach {
                name: Some("work".into()),
            },
            opts,
        ))
        .await;
    let IpcResponse::Json { value } = det else {
        panic!("expected Json response, got {det:?}");
    };
    assert_eq!(value["detached"], true);
    assert!(!daemon.has_session("work"));
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn live_chrome_connect_and_detach_keeps_external_browser_alive() {
    assert!(
        farsite_cdp::find_chrome_binary().is_some(),
        "live-chrome feature requires Chrome installed on host"
    );

    let sandbox = TestSandbox::new("p12-live-connect");
    let base = start_html_server(
        "<html><head><title>Attached External Chrome</title></head><body><h1>Hello External</h1></body></html>",
    )
    .await;

    let ext_chrome = farsite_cdp::ChromeProcess::launch(farsite_cdp::ChromeLaunchOptions {
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..farsite_cdp::ChromeLaunchOptions::default()
    })
    .await
    .expect("launch external Chrome");
    let ws_url = ext_chrome.ws_url().to_string();

    let mut daemon = isolated_daemon(&sandbox);
    let opts = RequestOptions {
        session: Some("ext".into()),
        connect: Some(ws_url),
        ..RequestOptions::default()
    };

    let open = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            opts,
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)), "open failed: {open:?}");

    let title = daemon
        .handle_request(req(
            IpcCommand::Eval {
                expression: "document.title".into(),
            },
            RequestOptions {
                session: Some("ext".into()),
                ..RequestOptions::default()
            },
        ))
        .await;
    match title {
        IpcResponse::Text { content } => assert_eq!(content, "Attached External Chrome"),
        other => panic!("unexpected eval response: {other:?}"),
    }

    let det = daemon
        .handle_request(req(
            IpcCommand::SessionDetach {
                name: Some("ext".into()),
            },
            RequestOptions::default(),
        ))
        .await;
    let IpcResponse::Json { value } = det else {
        panic!("expected Json, got {det:?}");
    };
    assert_eq!(value["detached"], true);
    assert_eq!(value["external_browser_kept_alive"], true);

    let ver = ext_chrome
        .cdp()
        .send(None, "Browser.getVersion", serde_json::json!({}))
        .await
        .expect("external Chrome must remain alive after session detach");
    assert!(ver["product"].as_str().is_some());

    ext_chrome.close().await;
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn live_chrome_persistent_profile_dir_retains_local_storage() {
    assert!(
        farsite_cdp::find_chrome_binary().is_some(),
        "live-chrome feature requires Chrome installed on host"
    );

    let sandbox = TestSandbox::new("p12-live-profile");
    let profile_dir = sandbox.path().join("user-profile");
    let base = start_html_server(
        "<html><head><title>Profile Test</title></head><body><p>Ready</p></body></html>",
    )
    .await;

    {
        let mut daemon1 = isolated_daemon(&sandbox);
        let opts1 = RequestOptions {
            engine: EngineKind::Chrome,
            profile_dir: Some(profile_dir.display().to_string()),
            ..RequestOptions::default()
        };
        let open1 = daemon1
            .handle_request(req(
                IpcCommand::Open {
                    url: format!("{base}/app"),
                    headed: false,
                },
                opts1,
            ))
            .await;
        assert!(matches!(open1, IpcResponse::Map(_)), "run1 open: {open1:?}");

        let _ = daemon1
            .handle_request(req(
                IpcCommand::Eval {
                    expression: "localStorage.setItem('persist_token', 'saved_across_restart'); 'ok'"
                        .into(),
                },
                RequestOptions::default(),
            ))
            .await;
        daemon1.shutdown().await;
    }

    {
        let mut daemon2 = isolated_daemon(&sandbox);
        let opts2 = RequestOptions {
            engine: EngineKind::Chrome,
            profile_dir: Some(profile_dir.display().to_string()),
            ..RequestOptions::default()
        };
        let open2 = daemon2
            .handle_request(req(
                IpcCommand::Open {
                    url: format!("{base}/app"),
                    headed: false,
                },
                opts2,
            ))
            .await;
        assert!(matches!(open2, IpcResponse::Map(_)), "run2 open: {open2:?}");

        let got = daemon2
            .handle_request(req(
                IpcCommand::Eval {
                    expression: "localStorage.getItem('persist_token')".into(),
                },
                RequestOptions::default(),
            ))
            .await;
        match got {
            IpcResponse::Text { content } => assert_eq!(content, "saved_across_restart"),
            other => panic!("expected persisted localStorage token, got {other:?}"),
        }
        daemon2.shutdown().await;
    }
}
