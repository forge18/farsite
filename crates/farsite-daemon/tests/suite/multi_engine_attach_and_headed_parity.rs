use crate::common::{req, standalone_daemon};
use farsite_proto::{EngineKind, IpcCommand, IpcResponse, RequestOptions};
use farsite_testkit::{start_route_server, RouteResponse, TestSandbox};

#[tokio::test]
async fn external_chrome_connect_targets_attach_detach_and_reconnect() {
    let sandbox = TestSandbox::new("chrome-connect-attach");
    let mut external = farsite_cdp::ChromeProcess::launch(farsite_cdp::ChromeLaunchOptions {
        disk_cache_dir: Some(sandbox.dir("external-cache")), ..Default::default()
    }).await.unwrap();
    let page = start_route_server(|_, _| RouteResponse::html("200 OK", "<title>External Chrome</title>")).await;
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions { connect: Some(external.ws_url().into()), ..Default::default() };
    let opened = daemon.handle_request(req(IpcCommand::Open { url: page.clone(), headed: false }, opts.clone())).await;
    assert!(matches!(opened, IpcResponse::Map(_)), "firefox connect open failed: {opened:?}");
    assert!(matches!(daemon.handle_request(req(IpcCommand::Targets, opts.clone())).await, IpcResponse::Json { .. }));
    let attached = daemon.handle_request(req(IpcCommand::AttachTarget { target: None, url_match: Some(page.clone()) }, opts.clone())).await;
    assert!(!attached.is_failure(), "{attached:?}");
    assert!(!daemon.handle_request(req(IpcCommand::Detach { tab: 1 }, opts.clone())).await.is_failure());
    let again = RequestOptions { session: Some("reconnected".into()), ..opts };
    assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: page, headed: false }, again)).await, IpcResponse::Map(_)));
    assert!(!external.has_exited());
    daemon.shutdown().await;
    external.close().await;
}

#[tokio::test]
async fn external_firefox_connect_detach_keeps_browser_alive_and_reconnects() {
    if farsite_bidi::find_firefox_binary().is_none() { return; }
    let sandbox = TestSandbox::new("firefox-connect-attach");
    let mut external = farsite_bidi::FirefoxProcess::launch(Default::default()).await.unwrap();
    let _ = external.bidi().send("session.end", serde_json::json!({})).await;
    let page = start_route_server(|_, _| RouteResponse::html("200 OK", "<title>External Firefox</title>")).await;
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions { engine: EngineKind::Firefox, connect: Some(external.ws_url().to_string()), session: Some("first".into()), ..Default::default() };
    let opened = daemon.handle_request(req(IpcCommand::Open { url: page.clone(), headed: false }, opts.clone())).await;
    assert!(matches!(opened, IpcResponse::Map(_)), "firefox connect open failed: {opened:?}");
    let title = daemon.handle_request(req(IpcCommand::Eval { expression: "document.title".into() }, opts.clone())).await;
    assert!(matches!(title, IpcResponse::Text { ref content } if content.contains("External Firefox")), "{title:?}");
    assert!(!daemon.handle_request(req(IpcCommand::SessionDetach { name: Some("first".into()) }, opts.clone())).await.is_failure());
    assert!(!external.has_exited());
    let again = RequestOptions { session: Some("second".into()), ..opts };
    assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: page, headed: false }, again.clone())).await, IpcResponse::Map(_)));
    let title = daemon.handle_request(req(IpcCommand::Eval { expression: "document.title".into() }, again)).await;
    assert!(matches!(title, IpcResponse::Text { ref content } if content.contains("External Firefox")), "{title:?}");
    daemon.shutdown().await;
    external.close().await;
}

async fn headed_smoke(engine: EngineKind, page: &str) {
    let sandbox = TestSandbox::new("headed-parity");
    let mut daemon = standalone_daemon(&sandbox);
    let opts = RequestOptions { engine, ..Default::default() };
    assert!(matches!(daemon.handle_request(req(IpcCommand::Open { url: page.into(), headed: true }, opts.clone())).await, IpcResponse::Map(_)));
    let title = daemon.handle_request(req(IpcCommand::Eval { expression: "document.title".into() }, opts)).await;
    assert!(matches!(title, IpcResponse::Text { ref content } if content.contains("Headed parity")), "{title:?}");
    daemon.shutdown().await;
}

#[tokio::test]
async fn headed_mode_smoke_opens_and_evaluates_on_chrome_and_firefox() {
    let page = start_route_server(|_, _| RouteResponse::html("200 OK", "<title>Headed parity</title>")).await;
    headed_smoke(EngineKind::Chrome, &page).await;
    if farsite_bidi::find_firefox_binary().is_some() { headed_smoke(EngineKind::Firefox, &page).await; }
}
