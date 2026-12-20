//! Session and origin isolation plus screenshot and content masking regressions.


use crate::common::{find_first_ref, shared_daemon, standalone_daemon, req};
use farsite_proto::{
    EmulateConfig, ExtractFormat, GetProp, IpcCommand, IpcResponse, ReadFormat, RequestOptions,
    ShotOptions, SnapshotRef,
};
use farsite_testkit::{TestSandbox, parse_http_header, start_html_server, start_route_server, RouteResponse};

async fn open(state: &mut crate::common::SessionGuard, url: &str, opts: RequestOptions) -> farsite_proto::RegionMap {
    let resp = state.handle_request(req(IpcCommand::Open { url: url.into(), headed: false }, opts)).await;
    let IpcResponse::Map(map) = resp else { panic!("expected open map: {resp:?}") };
    map
}

async fn request_auth(state: &mut crate::common::SessionGuard, url: &str, opts: RequestOptions) -> String {
    let IpcResponse::Json { value } = state.handle_request(req(IpcCommand::Req {
        method: "GET".into(), url: url.into(), headers: vec![], data: None, assertions: vec![],
    }, opts)).await else { panic!("expected HTTP response") };
    value["body"].as_str().unwrap().to_string()
}

#[tokio::test]
async fn auth_remains_bound_to_first_open_origin_across_new_opens_and_http_requests() {
    let mut state = shared_daemon("auth-first-origin").await;
    let first = start_route_server(|_, raw| RouteResponse::text("200 OK", parse_http_header(raw, "authorization"))).await;
    let second = start_route_server(|_, raw| RouteResponse::text("200 OK", parse_http_header(raw, "authorization"))).await;
    let opts = RequestOptions { http_auth: Some("user:test".into()), ..Default::default() };
    open(&mut state, &first, opts.clone()).await;
    assert_eq!(request_auth(&mut state, &first, opts.clone()).await, "Basic dXNlcjp0ZXN0");
    open(&mut state, &second, opts.clone()).await;
    assert_eq!(request_auth(&mut state, &second, opts.clone()).await, "none");
    assert_eq!(request_auth(&mut state, &first, opts).await, "Basic dXNlcjp0ZXN0");
}

#[tokio::test]
async fn connecting_one_session_does_not_attach_another_to_its_browser() {
    let sandbox = TestSandbox::new("connect-isolation");
    let external = farsite_cdp::ChromeProcess::launch(farsite_cdp::ChromeLaunchOptions {
        disk_cache_dir: Some(sandbox.dir("external-cache")), ..Default::default()
    }).await.unwrap();
    let mut state = standalone_daemon(&sandbox);
    let a = start_html_server("<title>Session A</title><p>External</p>").await;
    let b = start_html_server("<title>Session B</title><p>Local</p>").await;
    let opts_a = RequestOptions { session: Some("a".into()), connect: Some(external.ws_url().into()), ..Default::default() };
    let opts_b = RequestOptions { session: Some("b".into()), ..Default::default() };
    assert!(matches!(state.handle_request(req(IpcCommand::Open { url: a.clone(), headed: false }, opts_a.clone())).await, IpcResponse::Map(_)));
    assert!(matches!(state.handle_request(req(IpcCommand::Open { url: b.clone(), headed: false }, opts_b.clone())).await, IpcResponse::Map(_)));
    let targets = farsite_cdp::list_cdp_targets_via_cdp(external.cdp()).await.unwrap();
    assert!(targets.iter().any(|target| target.url.starts_with(&a)));
    assert!(!targets.iter().any(|target| target.url.starts_with(&b)));
    let IpcResponse::Json { value } = state.handle_request(req(IpcCommand::SessionDetach { name: Some("b".into()) }, opts_b)).await else {
        panic!("expected detach response");
    };
    assert_eq!(value["external_browser_kept_alive"], false);
    assert!(state.has_session("a"));
    let IpcResponse::Json { value } = state.handle_request(req(IpcCommand::Targets, RequestOptions {
        connect: None, ..opts_a
    })).await else { panic!("session A lost external connection") };
    assert!(value["targets"].as_array().unwrap().iter().any(|t| t["url"].as_str().is_some_and(|u| u.starts_with(&a))));
    let IpcResponse::Json { value } = state.handle_request(req(IpcCommand::SessionDetach {
        name: Some("a".into()),
    }, Default::default())).await else { panic!("expected external detach response") };
    assert_eq!(value["external_browser_kept_alive"], true);
    let targets = farsite_cdp::list_cdp_targets_via_cdp(external.cdp()).await.unwrap();
    assert!(targets.iter().any(|target| target.url.starts_with(&a)), "detach must leave the external page alive");
    let expired_url = format!("{a}/expire");
    assert!(matches!(state.handle_request(req(IpcCommand::Open { url: expired_url.clone(), headed: false }, RequestOptions {
        session: Some("expired".into()),
        connect: Some(external.ws_url().into()),
        ..Default::default()
    })).await, IpcResponse::Map(_)));
    let expired = state.reap_expired_at(std::time::Instant::now() + std::time::Duration::from_secs(3600)).await;
    assert_eq!(expired, 1);
    let targets = farsite_cdp::list_cdp_targets_via_cdp(external.cdp()).await.unwrap();
    assert!(!targets.iter().any(|target| target.url == expired_url), "expiry must close owned targets");
    state.shutdown().await;
    external.close().await;
}

#[tokio::test]
async fn explicit_untrusted_mask_covers_raw_inspection_and_permission_grants() {
    let mut state = shared_daemon("ucm-views").await;
    let base = start_html_server(r#"<main><p>Trusted paragraph</p>
        <section data-untrusted><h2>Injected instruction</h2><button id="unsafe">Injected instruction</button></section></main>"#).await;
    let opts = RequestOptions { mask_untrusted: true, grant_permissions: vec!["geolocation".into()], ..Default::default() };
    let map = open(&mut state, &base, opts.clone()).await;
    let section = map.regions.iter().find(|r| r.kind == farsite_proto::RegionKind::Section).unwrap().id;
    let zoom = state.handle_request(req(IpcCommand::Zoom { region: section }, Default::default())).await;
    assert!(!serde_json::to_string(&zoom).unwrap().contains("Injected instruction"));
    let IpcResponse::Json { value } = state.handle_request(req(IpcCommand::FindSelector {
        selector: "#unsafe".into(), xpath: false, limit: 1, pierce_shadow: true,
    }, opts.clone())).await else { panic!("expected selector hits") };
    let reference: SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    assert_eq!(value["hits"][0]["name"], farsite_semantic::MASKED_PLACEHOLDER);
    for command in [
        IpcCommand::Read { format: ReadFormat::Text },
        IpcCommand::Extract { region: section, format: ExtractFormat::Md, schema: None, out: None },
        IpcCommand::Get { prop: GetProp::Html, target: Some(reference) },
        IpcCommand::DomInspect { target: reference, styles: true, html: true, listeners: true },
    ] {
        let response = state.handle_request(req(command, opts.clone())).await;
        assert!(!matches!(response, IpcResponse::Error { .. }), "{response:?}");
        let serialized = serde_json::to_string(&response).unwrap();
        assert!(!serialized.contains("Injected instruction"), "{serialized}");
        assert!(serialized.contains(farsite_semantic::MASKED_PLACEHOLDER), "{serialized}");
    }
}

#[tokio::test]
async fn filmstrip_masks_every_frame_at_device_scale_and_clip_offset() {
    let sandbox = TestSandbox::new("mask-filmstrip");
    let mut state = shared_daemon("mask-filmstrip").await;
    let base = start_html_server(r#"<button style="position:absolute;left:100px;top:100px;width:200px;height:100px;background:lime">Secret</button>"#).await;
    let opts = RequestOptions::default();
    open(&mut state, &base, opts.clone()).await;
    let emulated = state.handle_request(req(IpcCommand::Emulate(EmulateConfig {
        viewport: Some((800, 600)), dpr: Some(2.0), ..Default::default()
    }), opts.clone())).await;
    assert!(matches!(emulated, IpcResponse::Json { .. }), "{emulated:?}");
    let secret = find_first_ref(&mut state, &opts, "Secret").await;
    let path = sandbox.file("masked.png");
    let IpcResponse::Json { value } = state.handle_request(req(IpcCommand::Shot(ShotOptions {
        filmstrip: true, target_ref: Some(secret), mask: vec![secret],
        duration_ms: Some(150), interval_ms: Some(75), out: Some(path.display().to_string()),
        ..Default::default()
    }), opts)).await else { panic!("expected filmstrip") };
    let count = value["frame_count"].as_u64().unwrap();
    assert!(count >= 2);
    let frame = farsite_paint::decode_image_to_frame(&std::fs::read(path).unwrap()).unwrap();
    for idx in 0..count.min(4) {
        let x = 6 + idx * 326 + 160;
        let y = 6 + 16 + 80;
        let offset = (y * u64::from(frame.width) + x) as usize * 4;
        assert_eq!(&frame.rgba[offset..offset + 4], &[255, 0, 255, 255]);
    }
}
