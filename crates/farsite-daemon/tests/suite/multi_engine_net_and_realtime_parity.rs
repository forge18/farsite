use crate::common::{eval_text, req, shared_daemon};
use farsite_proto::{
    AssertOp, EngineKind, InterceptAction, InterceptStage, IpcCommand, IpcResponse, NetOp,
    RequestOptions, SwOp, WsOp,
};
use farsite_testkit::{RouteResponse, parse_http_header, start_http_server, start_route_server};

fn installed_engines() -> Vec<EngineKind> {
    let mut engines = vec![EngineKind::Chrome];
    assert!(
        farsite_cdp::find_chrome_binary().is_some(),
        "Chrome is required"
    );
    if farsite_bidi::find_firefox_binary().is_some() {
        engines.push(EngineKind::Firefox);
    }
    if farsite_webkit::find_webkit_binary(false).is_some() {
        engines.push(EngineKind::Webkit);
    }
    engines
}

fn intercept(
    url: &str,
    action: InterceptAction,
    stage: InterceptStage,
    body: &str,
    patch: Option<&str>,
    status: Option<u16>,
    headers: Vec<(String, String)>,
) -> NetOp {
    NetOp::Intercept {
        url_pattern: url.into(),
        action,
        stage,
        status: 200,
        body: body.into(),
        patch_json: patch.map(str::to_owned),
        replace_body: None,
        set_headers: headers,
        delay_ms: 0,
        status_override: status,
        times: None,
        method: None,
        body_contains: None,
        body_file: None,
        rewrite_url: None,
        rewrite_method: None,
        rewrite_post_data: None,
        fallback: false,
        strict_abort_unmatched: false,
    }
}

async fn run_request_and_response_interception_and_route_hits() {
    let base = start_http_server(|path, raw| match path {
        "/continue" => (
            "application/json",
            format!(r#"{{"header":"{}"}}"#, parse_http_header(raw, "x-parity")),
        ),
        "/patch" => ("application/json", r#"{"changed":"original"}"#.into()),
        "/" => ("text/html; charset=utf-8", "<!doctype html><title>Net Parity</title><body>ready</body>".into()),
        _ => ("application/json", r#"{"ok":"original"}"#.into()),
    })
    .await;
    for engine in installed_engines() {
        let mut d = shared_daemon("multi-net-parity").await;
        let o = RequestOptions {
            engine,
            ..Default::default()
        };
        let mut rules = vec![
            intercept(
                "*/fulfill",
                InterceptAction::Fulfill,
                InterceptStage::Request,
                r#"{"ok":"fulfilled"}"#,
                None,
                None,
                vec![],
            ),
            intercept(
                "*/abort",
                InterceptAction::Abort,
                InterceptStage::Request,
                "",
                None,
                None,
                vec![],
            ),
            intercept(
                "*/continue",
                InterceptAction::Continue,
                InterceptStage::Request,
                "",
                None,
                None,
                vec![("X-Parity".into(), "yes".into())],
            ),
            intercept(
                "*/resp-hdr",
                InterceptAction::Continue,
                InterceptStage::Response,
                "",
                None,
                Some(201),
                vec![("X-Resp".into(), "yes".into())],
            ),
        ];
        if engine != EngineKind::Firefox {
            rules.push(intercept(
                "*/patch",
                InterceptAction::Fulfill,
                InterceptStage::Response,
                "",
                Some(r#"{"changed":"patched"}"#),
                Some(201),
                vec![],
            ));
        }
        for op in rules {
            assert!(
                !d.handle_request(req(IpcCommand::Net { op }, o.clone()))
                    .await
                    .is_failure(),
                "{engine:?}"
            );
        }
        assert!(matches!(
            d.handle_request(req(
                IpcCommand::Open {
                    url: format!("{base}/"),
                    headed: false
                },
                o.clone()
            ))
            .await,
            IpcResponse::Map(_)
        ));
        let got = eval_text(&mut d, &o, "(async()=>JSON.stringify(await Promise.all(['/fulfill','/abort','/continue','/resp-hdr','/patch'].map(async p=>{try{let r=await fetch(p);return [r.status,r.headers.get('x-resp'),await r.json()]}catch(e){return ['aborted']}}))))()").await;
        assert!(
            got.contains(r#"{"ok":"fulfilled"}"#)
                && got.contains("aborted")
                && got.contains(r#"{"header":"yes"}"#)
                && got.contains(r#"[201,"yes",{"ok":"original"}]"#),
            "{engine:?}: {got}"
        );
        if engine != EngineKind::Firefox {
            assert!(got.contains(r#"[201,null,{"changed":"patched"}]"#), "{engine:?}: {got}");
        }
        let hits = d
            .handle_request(req(
                IpcCommand::Net {
                    op: NetOp::RouteHits {
                        url_pattern: Some("*/fulfill".into()),
                    },
                },
                o.clone(),
            ))
            .await;
        assert!(
            matches!(hits, IpcResponse::Json { ref value } if value["hits"]["*/fulfill"].as_u64().is_some_and(|n| n >= 1)),
            "{engine:?}: {hits:?}"
        );
        let asserted = d
            .handle_request(req(
                IpcCommand::Assert {
                    op: AssertOp::RouteHits {
                        url_pattern: "*/fulfill".into(),
                        expected: 1,
                    },
                    timeout_ms: None,
                },
                o,
            ))
            .await;
        assert!(!asserted.is_failure(), "{engine:?}: {asserted:?}");
    }
}

#[tokio::test]
async fn request_and_response_interception_and_route_hits_work_across_engines() {
    run_request_and_response_interception_and_route_hits().await;
}

async fn run_websocket_mock_wait_and_service_worker_ops() {
    let base = start_route_server(|path, _| {
        if path == "/sw.js" {
            RouteResponse {
                status: "200 OK",
                content_type: "application/javascript",
                headers: vec![],
                body: "self.addEventListener('install',()=>{})".into(),
            }
        } else {
            RouteResponse::html("200 OK", "<title>ws parity</title>")
        }
    })
    .await;
    for engine in installed_engines() {
        let mut d = shared_daemon("multi-ws-parity").await;
        let o = RequestOptions {
            engine,
            ..Default::default()
        };
        assert!(matches!(
            d.handle_request(req(
                IpcCommand::Open {
                    url: base.clone(),
                    headed: false
                },
                o.clone()
            ))
            .await,
            IpcResponse::Map(_)
        ));
        for op in [WsOp::Mock {
            url_pattern: "wss://parity.test/*".into(),
            message: r#"{"hello":"ws"}"#.into(),
        }] {
            assert!(
                !d.handle_request(req(IpcCommand::Ws { op }, o.clone()))
                    .await
                    .is_failure()
            );
        }
        let _ = eval_text(
            &mut d,
            &o,
            "window.__ws=new WebSocket('wss://parity.test/socket'); 'opened'",
        )
        .await;
        for op in [
            WsOp::List,
            WsOp::Messages {
                id: None,
                include_heartbeats: false,
                limit: 10,
            },
            WsOp::Send {
                id: None,
                message: "client".into(),
            },
            WsOp::Wait {
                pattern: "hello".into(),
                timeout_ms: 1000,
            },
        ] {
            let r = d
                .handle_request(req(IpcCommand::Ws { op }, o.clone()))
                .await;
            assert!(!r.is_failure(), "{engine:?}: {r:?}");
        }
        for op in [SwOp::List, SwOp::Block { enabled: true }, SwOp::Clear] {
            let r = d
                .handle_request(req(IpcCommand::Sw { op }, o.clone()))
                .await;
            assert!(!r.is_failure(), "{engine:?}: {r:?}");
        }
    }
}

#[tokio::test]
async fn websocket_mock_wait_and_service_worker_ops_work_across_engines() {
    run_websocket_mock_wait_and_service_worker_ops().await;
}
