//! Native WebKit redirects can bypass request interception. Origin-restricted
//! requests must never reach a rejected destination, even through redirects.

use farsite_proto::HttpPolicy;
use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};
use farsite_webkit::{
    WebDriverClient, WebKitLaunchOptions, WebKitProcess, WebKitTab, find_webkit_binary,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[tokio::test]
async fn inspector_origin_policy_checks_every_redirect_hop() {
    if find_webkit_binary(false).is_none() {
        eprintln!("No Playwright WebKit installed; redirect test requires farsite install webkit");
        return;
    }
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    let blocked = start_route_server(move |_, _| {
        counter.fetch_add(1, Ordering::SeqCst);
        RouteResponse::text("200 OK", "blocked destination")
    })
    .await;
    let dest = blocked.clone();
    let source = start_route_server(move |path, _| match path {
        "/redirect" => RouteResponse::text("302 Found", "").with_header("Location", "/next"),
        "/next" => RouteResponse::text("302 Found", "").with_header("Location", format!("{dest}/")),
        "/allowed" => RouteResponse::text("302 Found", "").with_header("Location", "/final"),
        "/final" => RouteResponse::text("200 OK", "allowed destination"),
        _ => RouteResponse::html("200 OK", "<title>Source</title>")
            .with_header("Set-Cookie", "guarded=1; Path=/; HttpOnly; SameSite=Strict"),
    })
    .await;
    let sandbox = TestSandbox::new("webkit-redirect");
    let process = WebKitProcess::launch_with_download_dir(
        WebKitLaunchOptions::default(),
        sandbox.dir("downloads"),
    )
    .await
    .unwrap();
    let client = WebDriverClient::new(process.base_url()).unwrap();
    let mut tab = WebKitTab::open_with_options(
        client.clone(),
        1,
        &source,
        (640, 480),
        false,
        false,
        None,
        HttpPolicy {
            block_origins: vec![blocked],
            ..Default::default()
        },
        vec![],
        None,
        &[],
        &[],
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("fetch('/redirect').then(r=>r.text(),()=> 'blocked')")
            .await
            .unwrap(),
        "blocked"
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    assert_eq!(
        tab.eval("fetch('/allowed').then(r=>r.text())")
            .await
            .unwrap(),
        "allowed destination"
    );
    assert!(
        tab.get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "guarded" && c["httpOnly"] == true)
    );
    tab.close().await;
    client.close_context().await.unwrap();
}
