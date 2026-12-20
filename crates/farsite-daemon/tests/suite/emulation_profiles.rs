//! Browser profile fingerprints, device descriptors, live emulation, dialogs, query, and shot/diff roundtrips.


use crate::common::shared_corpus_url;
use crate::common::{eval_text, shared_daemon, session_req};
use farsite_proto::{
    BrowserProfile, DiagnosticCode, DialogAction, EmulateConfig, FindQuery, IpcCommand, IpcResponse,
    RequestOptions, ShotFormat, ShotOptions,
};
use farsite_testkit::{TestSandbox};

#[tokio::test]
async fn browser_profiles_and_device_descriptors_configure_globals() {
    let base = shared_corpus_url();
    let mut state = shared_daemon("emul-profiles").await;
    let url = format!("{}/02-login-form.html", base);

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
    let base = shared_corpus_url();
    let mut state = shared_daemon("emul-dialog-query").await;
    let url = format!("{}/02-login-form.html", base);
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
async fn named_device_emulation_applies_and_overrides_fields() {
    let mut state = shared_daemon("emul-device-preset").await;
    let url = format!("{}/02-login-form.html", shared_corpus_url());
    let _ = state.handle_request(session_req("s", Default::default(), IpcCommand::Open { url, headed: false })).await;
    let options = RequestOptions { session: Some("s".into()), ..Default::default() };
    for (dpr, expected) in [(None, "393x852@3|true"), (Some(2.0), "393x852@2|true")] {
        let config = EmulateConfig { device: Some("iPhone 15".into()), dpr, ..Default::default() };
        let response = state.handle_request(session_req("s", Default::default(), IpcCommand::Emulate(config))).await;
        assert!(matches!(response, IpcResponse::Json { .. }));
        let got = eval_text(&mut state, &options,
            "innerWidth+'x'+innerHeight+'@'+devicePixelRatio+'|'+(navigator.maxTouchPoints>0)").await;
        assert_eq!(got, expected);
        assert!(eval_text(&mut state, &options, "navigator.userAgent").await.contains("iPhone"));
    }
}

#[tokio::test]
async fn unknown_device_preset_lists_supported_names() {
    let mut state = shared_daemon("emul-unknown-device").await;
    let response = state.handle_request(session_req("s", Default::default(), IpcCommand::Emulate(
        EmulateConfig { device: Some("not-a-device".into()), ..Default::default() },
    ))).await;
    let IpcResponse::Error { diagnostic } = response else { panic!("expected invalid preset"); };
    assert_eq!(diagnostic.code, DiagnosticCode::InvalidQuery);
    assert!(diagnostic.message.contains("iphone-15"));
}

#[tokio::test]
async fn optimized_shot_base64_and_diff_shot_roundtrip() {
    let sb = TestSandbox::new("emul-shot-diff");
    let base = shared_corpus_url();
    let mut state = shared_daemon("emul-shot-diff").await;
    let url = format!("{}/02-login-form.html", base);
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
    assert!(shot_b64["data_uri"].as_str().unwrap().starts_with("data:image/png;base64,"));

    let IpcResponse::Json { value: diff } = state
        .handle_request(session_req(
            "s",
            Default::default(),
            IpcCommand::DiffShot { baseline: base_png.display().to_string(), threshold: 0.1, out: None, base64: false, mask: vec![] },
        ))
        .await
    else {
        panic!("expected DiffShot JSON");
    };
    assert_eq!((&diff["match"], &diff["changed_pixels"]), (&serde_json::json!(true), &serde_json::json!(0)));
}

#[tokio::test]
async fn chrome_diff_shot_mask_ignores_mutated_counter() {
    let sb = TestSandbox::new("diff-shot-mask");
    let base = farsite_testkit::start_html_server(r#"<main><div id="counter" style="position:absolute;left:40px;top:40px;width:220px;height:100px;background:#eee;font:48px Arial">0000</div></main>"#).await;
    let mut daemon = shared_daemon("diff-shot-mask").await;
    let opts = farsite_proto::RequestOptions::default();
    let _ = daemon.handle_request(session_req("mask", opts.clone(), IpcCommand::Open { url: base, headed: false })).await;
    let baseline = sb.file("baseline.png");
    let _ = daemon.handle_request(session_req("mask", opts.clone(), IpcCommand::Shot(ShotOptions { out: Some(baseline.display().to_string()), ..Default::default() }))).await;
    let _ = daemon.handle_request(session_req("mask", opts.clone(), IpcCommand::Eval { expression: "document.querySelector('#counter').textContent='9999'".into() })).await;
    let IpcResponse::Json { value: plain } = daemon.handle_request(session_req("mask", opts.clone(), IpcCommand::DiffShot { baseline: baseline.display().to_string(), threshold: 0.0, out: None, base64: false, mask: vec![] })).await else { panic!("plain diff"); };
    let IpcResponse::Json { value: found } = daemon.handle_request(session_req("mask", opts.clone(), IpcCommand::FindSelector { selector: "#counter".into(), xpath: false, limit: 1, pierce_shadow: true })).await else { panic!("counter ref"); };
    let target = found["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    let IpcResponse::Json { value: masked } = daemon.handle_request(session_req("mask", opts, IpcCommand::DiffShot { baseline: baseline.display().to_string(), threshold: 0.0, out: None, base64: false, mask: vec![target] })).await else { panic!("masked diff"); };
    assert_eq!((plain["match"].as_bool(), masked["match"].as_bool(), masked["masked_count"].as_u64()), (Some(false), Some(true), Some(1)));
}
