//! Chrome cross-engine parity tests for tabs, page shots, grants, and frame diagnostics.

use crate::common::{eval_text, req, shared_daemon, SessionGuard};
use farsite_proto::{
    DiagnosticCode, EngineKind, InitScriptOp, IpcCommand, IpcResponse, NetOp, RequestOptions,
    ShotOptions, TabOp,
};
use farsite_testkit::{parse_http_header, start_http_server};

async fn open_chrome_with_inheritance() -> (SessionGuard, RequestOptions, String) {
    let mut daemon = shared_daemon("parity-chrome-closure").await;
    let chrome_opts = RequestOptions {
        engine: EngineKind::Chrome,
        ..RequestOptions::default()
    };

    let base = start_http_server(|path, raw| match path {
        "/api/data" => ("application/json", r#"{"secret_payload":"body-ok-99"}"#.to_string()),
        "/tab2" => {
            let hdr = parse_http_header(raw, "x-tab-hdr");
            (
                "text/html; charset=utf-8",
                format!(
                    r#"<!doctype html><html><body><div id="t2">{hdr}</div>
                    <script>document.getElementById('t2').textContent += '|' + (window.__inheritedInit || 'no');</script>
                    </body></html>"#
                ),
            )
        }
        _ => (
            "text/html; charset=utf-8",
            r#"<!doctype html><html><head><title>Chrome Parity</title></head><body>
            <main><h1>Main</h1></main>
            <script>fetch('/api/data').then(r => r.text()).then(t => { window.__fetched = t; });</script>
            </body></html>"#
                .to_string(),
        ),
    })
    .await;

    let _ = daemon
        .handle_request(req(
            IpcCommand::InitScript {
                op: InitScriptOp::Add {
                    script: "window.__inheritedInit = 'yes';".into(),
                },
            },
            chrome_opts.clone(),
        ))
        .await;
    let _ = daemon
        .handle_request(req(
            IpcCommand::Net {
                op: NetOp::HeadersSet {
                    headers: vec![("X-Tab-Hdr".into(), "inherited-7".into())],
                },
            },
            chrome_opts.clone(),
        ))
        .await;

    let open = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            chrome_opts.clone(),
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));
    (daemon, chrome_opts, base)
}

#[tokio::test]
async fn chrome_attach_detach_and_net_body_work() {
    let (mut daemon, _, _) = open_chrome_with_inheritance().await;
    let att = daemon
        .handle_request(req(
            IpcCommand::Attach { tab: 1 },
            RequestOptions::default(),
        ))
        .await;
    let det = daemon
        .handle_request(req(
            IpcCommand::Detach { tab: 1 },
            RequestOptions::default(),
        ))
        .await;
    assert!(matches!(att, IpcResponse::Text { .. }) && matches!(det, IpcResponse::Text { .. }));

    // 2. Real CDP `net body <id>` fetches `/api/data` response body.
    let IpcResponse::Json { value: net_list } = daemon
        .handle_request(req(
            IpcCommand::Net { op: NetOp::List },
            RequestOptions::default(),
        ))
        .await
    else {
        panic!("expected Net::List");
    };
    let data_id = net_list["requests"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["url"].as_str().is_some_and(|u| u.ends_with("/api/data")))
        .and_then(|r| r["id"].as_u64())
        .expect("find /api/data request id");
    let IpcResponse::Text { content: body } = daemon
        .handle_request(req(
            IpcCommand::Net {
                op: NetOp::Body {
                    request_id: data_id,
                },
            },
            RequestOptions::default(),
        ))
        .await
    else {
        panic!("expected Net::Body Text");
    };
    assert!(body.contains("body-ok-99"), "unexpected body: {body}");
}

#[tokio::test]
async fn chrome_new_tab_inherits_init_scripts_headers_and_preload_bodies() {
    let (mut daemon, chrome_opts, base) = open_chrome_with_inheritance().await;
    let _ = daemon
        .handle_request(req(
            IpcCommand::Tab {
                op: TabOp::New {
                    url: format!("{base}/tab2"),
                },
            },
            RequestOptions::default(),
        ))
        .await;
    assert_eq!(
        eval_text(
            &mut daemon,
            &RequestOptions::default(),
            "document.getElementById('t2').textContent"
        )
        .await,
        "inherited-7|yes"
    );

    let _ = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            chrome_opts.clone(),
        ))
        .await;
    let preload_body = eval_text(
        &mut daemon,
        &RequestOptions::default(),
        &format!("globalThis.__farsiteGetNetBody('{base}/api/data', 'GET')"),
    )
    .await;
    assert!(
        preload_body.contains("body-ok-99"),
        "preload body cache missed: {preload_body}"
    );
}

async fn open_chrome_native_gaps() -> (SessionGuard, String) {
    let mut daemon = shared_daemon("parity-native-gaps").await;
    let base = start_http_server(|path, _| match path {
        "/tab2" => (
            "text/html; charset=utf-8",
            "<!doctype html><html><body><p id='v'>ok</p><script>document.getElementById('v').textContent = globalThis.__fromInit || 'miss';</script></body></html>".to_string(),
        ),
        _ => (
            "text/html; charset=utf-8",
            "<!doctype html><html><body style='margin:0'><div style='height:1800px'>Tall</div></body></html>".to_string(),
        ),
    })
    .await;

    let _ = daemon
        .handle_request(req(
            IpcCommand::InitScript {
                op: InitScriptOp::Add {
                    script: "globalThis.__fromInit = 'hit';".into(),
                },
            },
            RequestOptions::default(),
        ))
        .await;
    let grant_opts = RequestOptions {
        grant_permissions: vec!["notifications".into()],
        ..RequestOptions::default()
    };
    let open = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            grant_opts,
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));
    (daemon, base)
}

#[tokio::test]
async fn chrome_permission_grant_and_full_page_shot_work() {
    let (mut daemon, _) = open_chrome_native_gaps().await;
    let _ = eval_text(
        &mut daemon,
        &RequestOptions::default(),
        "navigator.permissions.query({name:'notifications'}).then(r => { globalThis.__p = r.state; })",
    )
    .await;
    assert_eq!(
        eval_text(&mut daemon, &RequestOptions::default(), "globalThis.__p").await,
        "granted"
    );

    // 2. Chrome `Shot { full_page: true }` renders taller than the 720px viewport.
    let IpcResponse::Json { value: vp_shot } = daemon
        .handle_request(req(
            IpcCommand::Shot(ShotOptions::default()),
            RequestOptions::default(),
        ))
        .await
    else {
        panic!("expected viewport shot");
    };
    let IpcResponse::Json { value: fp_shot } = daemon
        .handle_request(req(
            IpcCommand::Shot(ShotOptions {
                full_page: true,
                ..ShotOptions::default()
            }),
            RequestOptions::default(),
        ))
        .await
    else {
        panic!("expected full_page shot");
    };
    assert!(
        fp_shot["height"].as_u64().unwrap_or(0) > vp_shot["height"].as_u64().unwrap_or(0),
        "full_page height ({fp_shot}) should exceed viewport height ({vp_shot})"
    );
}

#[tokio::test]
async fn chrome_detached_frame_commands_return_diagnostic() {
    let (mut daemon, _) = open_chrome_native_gaps().await;
    let frame_opts = RequestOptions {
        frame: Some(1),
        ..RequestOptions::default()
    };
    let bad_eval = daemon
        .handle_request(req(
            IpcCommand::Eval {
                expression: "1+1".into(),
            },
            frame_opts.clone(),
        ))
        .await;
    assert!(
        matches!(bad_eval, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::Detached)
    );
    let bad_find = daemon
        .handle_request(req(
            IpcCommand::FindSelector {
                selector: "div".into(),
                xpath: false,
                limit: 5,
                pierce_shadow: true,
            },
            frame_opts,
        ))
        .await;
    assert!(
        matches!(bad_find, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::Detached)
    );
}

#[tokio::test]
async fn chrome_new_tab_executes_session_init_script() {
    let (mut daemon, base) = open_chrome_native_gaps().await;
    let _ = daemon
        .handle_request(req(
            IpcCommand::Tab {
                op: TabOp::New {
                    url: format!("{base}/tab2"),
                },
            },
            RequestOptions::default(),
        ))
        .await;
    assert_eq!(
        eval_text(
            &mut daemon,
            &RequestOptions::default(),
            "globalThis.__fromInit"
        )
        .await,
        "hit"
    );
}

