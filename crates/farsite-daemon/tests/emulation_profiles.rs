//! Browser profile fingerprints, device descriptors, live emulation, dialogs, query, and shot/diff roundtrips.

mod common;

use common::{eval_text, isolated_daemon, session_req};
use farsite_net::corpus_server::CorpusServer;
use farsite_proto::{
    BrowserProfile, DialogAction, EmulateConfig, FindQuery, IpcCommand, IpcResponse,
    RequestOptions, ShotFormat, ShotOptions,
};
use farsite_testkit::{TestSandbox, corpus_root};

#[tokio::test]
async fn browser_profiles_and_device_descriptors_configure_globals() {
    let sb = TestSandbox::new("emul-profiles");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);
    let url = format!("{}/02-login-form.html", server.base_url());

    let cases = [
        (
            "prof-chrome",
            RequestOptions { profile: Some(BrowserProfile::Chrome), ..Default::default() },
            "navigator.userAgent + '|' + (typeof window.chrome)",
            &["Chrome/", "|object"][..],
        ),
        (
            "prof-ff",
            RequestOptions { profile: Some(BrowserProfile::Firefox), ..Default::default() },
            "navigator.userAgent",
            &["Firefox/"][..],
        ),
        (
            "prof-ios",
            RequestOptions { device: Some("iphone-15".into()), ..Default::default() },
            "window.innerWidth + 'x' + window.innerHeight + '@' + window.devicePixelRatio + '|' + window.matchMedia('(max-width: 500px)').matches",
            &["393x852@3|true"][..],
        ),
    ];

    for (sess, opts, expr, needles) in cases {
        let open = state
            .handle_request(session_req(sess, opts, IpcCommand::Open { url: url.clone(), headed: false }))
            .await;
        assert!(matches!(open, IpcResponse::Map(_)));
        let sess_opts = RequestOptions { session: Some(sess.into()), ..Default::default() };
        let got = eval_text(&mut state, &sess_opts, expr).await;
        for needle in needles {
            assert!(got.contains(needle), "{sess}: expected '{needle}' in '{got}'");
        }
    }
}

#[tokio::test]
async fn live_emulate_dialog_find_and_batched_query() {
    let sb = TestSandbox::new("emul-dialog-query");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);
    let url = format!("{}/02-login-form.html", server.base_url());
    let _ = state.handle_request(session_req("s", Default::default(), IpcCommand::Open { url, headed: false })).await;

    let IpcResponse::Json { value: emu } = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::Emulate(EmulateConfig { viewport: Some((800, 600)), dpr: Some(2.0), ..Default::default() }),
        ))
        .await
    else {
        panic!("expected Emulate JSON");
    };
    assert_eq!(emu["emulated"], true);
    let metrics = eval_text(&mut state, &RequestOptions { session: Some("s".into()), ..Default::default() }, "innerWidth + 'x' + innerHeight + '@' + devicePixelRatio").await;
    assert_eq!(metrics, "800x600@2");

    let _ = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::Dialog { action: DialogAction::Accept, prompt: Some("yes-ok".into()) },
        ))
        .await;
    let sess_opts = RequestOptions { session: Some("s".into()), ..Default::default() };
    assert_eq!(eval_text(&mut state, &sess_opts, "String(confirm('sure?')) + ':' + prompt('name?')").await, "true:yes-ok");

    let IpcResponse::Json { value: found } = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::Find(FindQuery { query: "sign in".into(), role: Some("button".into()), region: None, limit: 3, ..FindQuery::default() }),
        ))
        .await
    else {
        panic!("expected Find JSON");
    };
    assert!(!found["hits"].as_array().unwrap().is_empty());

    let IpcResponse::Json { value: queried } = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::Query { include: vec!["map".into(), "perf".into(), "net".into()] },
        ))
        .await
    else {
        panic!("expected Query JSON");
    };
    assert!(queried.get("map").is_some() && queried.get("perf").is_some() && queried.get("net").is_some());
}

#[tokio::test]
async fn optimized_shot_base64_and_diff_shot_roundtrip() {
    let sb = TestSandbox::new("emul-shot-diff");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);
    let url = format!("{}/02-login-form.html", server.base_url());
    let _ = state.handle_request(session_req("s", Default::default(), IpcCommand::Open { url, headed: false })).await;
    let base_png = sb.file("baseline.png");

    let IpcResponse::Json { value: shot_base } = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::Shot(ShotOptions { out: Some(base_png.display().to_string()), format: ShotFormat::Png, ..Default::default() }),
        ))
        .await
    else {
        panic!("expected Shot JSON");
    };
    assert!(shot_base["bytes"].as_u64().unwrap() > 100);

    let IpcResponse::Json { value: shot_b64 } = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::Shot(ShotOptions { base64: true, max_width: Some(400), ..Default::default() }),
        ))
        .await
    else {
        panic!("expected base64 Shot JSON");
    };
    assert_eq!(shot_b64["width"], 400);
    assert!(shot_b64["data_uri"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));

    let IpcResponse::Json { value: diff } = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::DiffShot { baseline: base_png.display().to_string(), threshold: 0.1, out: None, base64: false },
        ))
        .await
    else {
        panic!("expected DiffShot JSON");
    };
    assert_eq!((&diff["match"], &diff["changed_pixels"]), (&serde_json::json!(true), &serde_json::json!(0)));
}
