//! Phase 12 shard 2: dynamic `net intercept` (abort/fulfill/continue+headers), contrast/forced-colors,
//! CHIPS partitioned cookies, and multi-file upload.

mod common;

use common::{eval_text, isolated_daemon, req};
#[cfg(feature = "live-chrome")]
use farsite_proto::EngineKind;
use farsite_proto::{
    ActionOp, EmulateConfig, InterceptAction, IpcCommand, IpcResponse, NetOp, RequestOptions,
    SnapshotRef, StorageOp, StorageScope,
};
use farsite_testkit::{TestSandbox, parse_http_header, start_html_server, start_http_server};

#[tokio::test]
async fn chrome_dynamic_intercept_abort_fulfill_and_continue_headers() {
    let sandbox = TestSandbox::new("p12-intercept-chrome");
    let mut daemon = isolated_daemon(&sandbox);
    let opts = RequestOptions::default();

    let base = start_http_server(|path, raw| match path {
        "/api/patch" => {
            let hdr = parse_http_header(raw, "x-patched");
            ("application/json", format!(r#"{{"patched":"{hdr}"}}"#))
        }
        _ => (
            "text/html; charset=utf-8",
            r#"<!doctype html><html><body>
            <div id="f">p</div><div id="a">p</div><div id="c">p</div>
            <script>
              fetch('/api/mocked').then(r => r.json()).then(d => { document.getElementById('f').textContent = d.msg; });
              fetch('/api/blocked').then(() => { document.getElementById('a').textContent = 'no'; })
                .catch(() => { document.getElementById('a').textContent = 'aborted'; });
              fetch('/api/patch').then(r => r.json()).then(d => { document.getElementById('c').textContent = d.patched; });
            </script></body></html>"#
                .to_string(),
        ),
    })
    .await;

    for op in [
        NetOp::Intercept {
            url_pattern: "*/api/mocked".into(),
            action: InterceptAction::Fulfill,
            status: 200,
            body: r#"{"msg":"intercepted_ok"}"#.into(),
            set_headers: Vec::new(),
            delay_ms: 0,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
            stage: farsite_proto::InterceptStage::Request, patch_json: None, replace_body: None,
        },
        NetOp::Intercept {
            url_pattern: "*/api/blocked".into(),
            action: InterceptAction::Abort,
            status: 0,
            body: String::new(),
            set_headers: Vec::new(),
            delay_ms: 0,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
            stage: farsite_proto::InterceptStage::Request, patch_json: None, replace_body: None,
        },
        NetOp::Intercept {
            url_pattern: "*/api/patch".into(),
            action: InterceptAction::Continue,
            status: 200,
            body: String::new(),
            set_headers: vec![("X-Patched".into(), "yes-42".into())],
            delay_ms: 0,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
            stage: farsite_proto::InterceptStage::Request, patch_json: None, replace_body: None,
        },
    ] {
        let _ = daemon.handle_request(req(IpcCommand::Net { op }, opts.clone())).await;
    }

    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone()))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    let res = eval_text(
        &mut daemon,
        &opts,
        "JSON.stringify([document.getElementById('f').textContent, document.getElementById('a').textContent, document.getElementById('c').textContent])",
    )
    .await;
    assert_eq!(res, r#"["intercepted_ok","aborted","yes-42"]"#);
}

#[tokio::test]
async fn chrome_contrast_forced_colors_partitioned_cookies_and_multi_upload() {
    let sandbox = TestSandbox::new("p12-emulate-upload-chrome");
    let mut daemon = isolated_daemon(&sandbox);
    let opts = RequestOptions::default();
    let base = start_html_server(r#"<!doctype html><html><body><input id="files" type="file" multiple /></body></html>"#).await;

    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, opts.clone()))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    let emu = daemon
        .handle_request(req(
            IpcCommand::Emulate(EmulateConfig {
                prefers_contrast: Some("more".into()),
                forced_colors: Some("active".into()),
                ..EmulateConfig::default()
            }),
            opts.clone(),
        ))
        .await;
    assert!(matches!(emu, IpcResponse::Json { .. }));
    assert_eq!(
        eval_text(
            &mut daemon,
            &opts,
            "String(window.matchMedia('(prefers-contrast: more)').matches) + ',' + String(window.matchMedia('(forced-colors: active)').matches)",
        )
        .await,
        "true,true"
    );

    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::Storage {
                scope: StorageScope::Cookies,
                op: StorageOp::SetPartitioned {
                    key: "chips_id".into(),
                    value: "v1".into(),
                    partition_key: "https://top.example".into(),
                },
            },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Json from SetPartitioned");
    };
    assert_eq!(value["partitioned"], true);

    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::Storage { scope: StorageScope::Cookies, op: StorageOp::List },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Json from Cookies::List");
    };
    assert!(value["cookies"].as_array().unwrap().iter().any(|c| c["partitionKey"]["topLevelSite"] == "https://top.example"), "partitioned cookie: {value}");

    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::FindSelector { selector: "#files".into(), xpath: false, limit: 5, pierce_shadow: true, },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Json from FindSelector");
    };
    let tref: SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    let f1 = sandbox.file("a.txt").display().to_string();
    let f2 = sandbox.file("b.txt").display().to_string();
    std::fs::write(&f1, "first").unwrap();
    std::fs::write(&f2, "second").unwrap();

    let act = daemon
        .handle_request(req(
            IpcCommand::Act { target: tref, action: ActionOp::UploadFiles { paths: vec![f1, f2] }, adaptive_key: None, },
            opts.clone(),
        ))
        .await;
    assert!(matches!(act, IpcResponse::Diff { .. }));
    assert_eq!(
        eval_text(&mut daemon, &opts, "Array.from(document.getElementById('files').files, f => f.name).join(',')").await,
        "a.txt,b.txt"
    );
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn live_chrome_dynamic_intercept_and_contrast_emulation() {
    assert!(farsite_cdp::find_chrome_binary().is_some(), "live-chrome requires Chrome installed");
    let sandbox = TestSandbox::new("p12-live-intercept");
    let mut daemon = isolated_daemon(&sandbox);
    let chrome_opts = RequestOptions { engine: EngineKind::Chrome, ..RequestOptions::default() };

    let base = start_http_server(|path, raw| match path {
        "/api/continue" => {
            let patched = parse_http_header(raw, "x-patched");
            ("application/json", format!(r#"{{"patched":"{patched}"}}"#))
        }
        _ => ("text/html; charset=utf-8", "<!doctype html><html><body><p>Ready</p></body></html>".to_string()),
    })
    .await;

    for op in [
        NetOp::Intercept {
            url_pattern: "*/api/fulfill".into(),
            action: InterceptAction::Fulfill,
            status: 200,
            body: r#"{"ok":"fulfilled"}"#.into(),
            set_headers: Vec::new(),
            delay_ms: 0,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
            stage: farsite_proto::InterceptStage::Request, patch_json: None, replace_body: None,
        },
        NetOp::Intercept {
            url_pattern: "*/api/abort".into(),
            action: InterceptAction::Abort,
            status: 0,
            body: String::new(),
            set_headers: Vec::new(),
            delay_ms: 0,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
            stage: farsite_proto::InterceptStage::Request, patch_json: None, replace_body: None,
        },
        NetOp::Intercept {
            url_pattern: "*/api/continue".into(),
            action: InterceptAction::Continue,
            status: 200,
            body: String::new(),
            set_headers: vec![("X-Patched".into(), "cdp-patch-7".into())],
            delay_ms: 0,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
            stage: farsite_proto::InterceptStage::Request, patch_json: None, replace_body: None,
        },
    ] {
        let _ = daemon.handle_request(req(IpcCommand::Net { op }, chrome_opts.clone())).await;
    }

    let open = daemon
        .handle_request(req(IpcCommand::Open { url: format!("{base}/"), headed: false }, chrome_opts))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)), "open failed: {open:?}");

    let res = eval_text(
        &mut daemon,
        &RequestOptions::default(),
        "(async () => {\
            const a = await fetch('/api/fulfill').then(r => r.json()).then(d => d.ok);\
            const b = await fetch('/api/abort').then(() => 'no').catch(() => 'aborted');\
            const c = await fetch('/api/continue').then(r => r.json()).then(d => d.patched);\
            return JSON.stringify([a, b, c]);\
        })()",
    )
    .await;
    assert_eq!(res, r#"["fulfilled","aborted","cdp-patch-7"]"#);

    let _ = daemon
        .handle_request(req(
            IpcCommand::Emulate(EmulateConfig {
                prefers_contrast: Some("more".into()),
                forced_colors: Some("active".into()),
                ..EmulateConfig::default()
            }),
            RequestOptions::default(),
        ))
        .await;
    assert_eq!(
        eval_text(
            &mut daemon,
            &RequestOptions::default(),
            "String(matchMedia('(prefers-contrast: more)').matches) + ',' + String(matchMedia('(forced-colors: active)').matches)",
        )
        .await,
        "true,true"
    );
    daemon.shutdown().await;
}
