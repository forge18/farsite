//! Consolidated daemon lifecycle, settling heuristics, concurrent session TTL reaping,
//! QuickJS interrupt deadlines, NetClient ring-buffer cap, and background reaper tests.

use farsite_daemon::{DaemonConfig, DaemonServer, DaemonState};
use farsite_dom::SimDocument;
use farsite_js::{JsEngine, QuickJsEngine};
use farsite_net::corpus_server::CorpusServer;
use farsite_net::{MockRule, NetClient};
use farsite_proto::{
    ActionOp, DiagnosticCode, IpcCommand, IpcRequest, IpcResponse, RequestOptions, StorageOp,
    StorageScope,
};
use farsite_testkit::{TestSandbox, corpus_root};
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

fn req(session: &str, command: IpcCommand) -> IpcRequest {
    IpcRequest {
        options: RequestOptions {
            session: Some(session.into()),
            ..Default::default()
        },
        command,
    }
}

#[test]
fn quickjs_interrupts_infinite_loop_within_deadline() {
    let doc = Rc::new(RefCell::new(SimDocument::from_html(
        "<!doctype html><html><body></body></html>",
        "https://example.test/",
        800,
        600,
    )));
    let net = NetClient::new().unwrap();
    let mut js = QuickJsEngine::new(doc, net).unwrap();
    js.set_eval_timeout(Duration::from_millis(120));

    let err = js.eval("while (true) {}").unwrap_err();
    assert!(!err.to_string().is_empty(), "infinite loop must fail with interrupt error");
    assert_eq!(js.eval("2 + 2").unwrap(), "4");
}

#[tokio::test]
async fn net_client_caps_history_ring_buffer_at_500() {
    let client = NetClient::new().unwrap();
    client.add_mock(MockRule::new("/item/*", 200, "text/plain", b"ok".to_vec()));
    for i in 0..540 {
        let _ = client.get(&format!("https://example.test/item/{i}")).await.unwrap();
    }
    let hist = client.history();
    assert_eq!(hist.len(), 500);
    assert!(hist.first().unwrap().url.ends_with("/40"));
    assert!(hist.last().unwrap().url.ends_with("/539"));
}

#[tokio::test]
async fn max_tabs_per_session_and_session_close_enforced() {
    let sb = TestSandbox::new("max-tabs");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = DaemonState::new(DaemonConfig {
        max_tabs_per_session: 2,
        runtime_dir: Some(sb.runtime_dir()),
        ..DaemonConfig::default()
    });
    let url = format!("{}/01-static-article.html", server.base_url());

    for _ in 0..2 {
        assert!(matches!(
            state.handle_request(req("cap", IpcCommand::Open { url: url.clone(), headed: false })).await,
            IpcResponse::Map(_)
        ));
    }
    let IpcResponse::Error { diagnostic } = state
        .handle_request(req("cap", IpcCommand::Open { url, headed: false }))
        .await
    else { panic!("expected max_tabs_per_session guardrail"); };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
    assert!(diagnostic.message.contains("max_tabs_per_session"));

    let IpcResponse::Json { value: closed } = state
        .handle_request(req("cap", IpcCommand::SessionClose { name: None }))
        .await
    else { panic!("expected Json"); };
    assert_eq!((&closed["closed"], &closed["active_sessions"]), (&serde_json::json!(true), &serde_json::json!(0)));
}

#[tokio::test]
async fn concurrent_isolated_sessions_respect_ram_cap_and_ttl_expiry() {
    let sb = TestSandbox::new("ttl-reap");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = DaemonState::new(DaemonConfig {
        session_ttl: Duration::from_secs(60),
        max_sessions: 16,
        max_session_mem_bytes: 16 * 1024 * 1024,
        runtime_dir: Some(sb.runtime_dir()),
        ..DaemonConfig::default()
    });

    for i in 0..10 {
        let sid = format!("agent-{i}");
        assert!(matches!(
            state.handle_request(req(&sid, IpcCommand::Open { url: format!("{}/01-static-article.html", server.base_url()), headed: false })).await,
            IpcResponse::Map(_)
        ));
        assert!(matches!(
            state.handle_request(req(&sid, IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Set { key: "who".into(), value: sid.clone() } })).await,
            IpcResponse::Text { .. }
        ));
    }
    assert_eq!(state.session_count(), 10);

    let IpcResponse::Json { value } = state
        .handle_request(req("agent-0", IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Get { key: "who".into() } }))
        .await
    else { panic!("expected storage Json"); };
    assert_eq!(value["value"], "agent-0");

    let IpcResponse::Json { value: perf_val } = state.handle_request(req("agent-0", IpcCommand::Perf)).await else {
        panic!("expected JSON perf");
    };
    assert!(perf_val["estimated_mem_bytes"].as_u64().unwrap() < 16 * 1024 * 1024);

    let reaped = state.reap_expired_at(std::time::Instant::now() + Duration::from_secs(120));
    assert_eq!((reaped, state.session_count()), (10, 0));
}

#[tokio::test]
async fn settling_waits_for_async_fetch_and_reports_timeout_when_stuck() {
    let sb = TestSandbox::new("settling");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = DaemonState::new(DaemonConfig {
        settle_timeout: Duration::from_millis(500),
        runtime_dir: Some(sb.runtime_dir()),
        ..DaemonConfig::default()
    });

    let IpcResponse::Map(map) = state
        .handle_request(req("diag", IpcCommand::Open { url: format!("{}/24-console-network-errors.html", server.base_url()), headed: false }))
        .await
    else { panic!("expected Map"); };
    let IpcResponse::Zoom(zoom) = state.handle_request(req("diag", IpcCommand::Zoom { region: map.regions[0].id })).await else {
        panic!("expected Zoom");
    };
    let fail_btn = zoom.nodes.iter().find(|n| n.name.as_deref() == Some("Trigger Failed Fetch")).unwrap().r#ref;
    let _ = state.handle_request(req("diag", IpcCommand::Act { target: fail_btn, action: ActionOp::Click, adaptive_key: None })).await;

    let IpcResponse::Json { value: diag } = state.handle_request(req("diag", IpcCommand::Diag)).await else {
        panic!("expected Diag JSON");
    };
    assert!(diag["console"].as_array().unwrap().iter().any(|c| c["message"] == "Deprecated widget loaded"));
    assert_eq!(diag["failed_requests"].as_array().unwrap().len(), 1);
    assert_eq!(diag["failed_requests"][0]["status"], 500);

    let mut short_state = DaemonState::new(DaemonConfig {
        settle_timeout: Duration::from_millis(40),
        runtime_dir: Some(sb.runtime_dir()),
        ..DaemonConfig::default()
    });
    let IpcResponse::Map(m2) = short_state
        .handle_request(req("slow", IpcCommand::Open { url: format!("{}/01-static-article.html", server.base_url()), headed: false }))
        .await
    else { panic!("expected Map"); };
    let _ = short_state.handle_request(req("slow", IpcCommand::Eval { expression: "setTimeout(() => {}, 5000)".into() })).await;
    let nav_region = m2.regions.iter().find(|r| r.interactive_count > 0).unwrap().id;
    let IpcResponse::Zoom(z2) = short_state.handle_request(req("slow", IpcCommand::Zoom { region: nav_region })).await else {
        panic!("expected Zoom");
    };
    let IpcResponse::Diff { diagnostic, .. } = short_state
        .handle_request(req("slow", IpcCommand::Act { target: z2.nodes[0].r#ref, action: ActionOp::Click, adaptive_key: None }))
        .await
    else { panic!("expected Diff with settle diagnostic"); };
    assert_eq!(diagnostic.unwrap().code, DiagnosticCode::SettleTimeout);
}

#[tokio::test]
async fn background_reaper_auto_exits_idle_daemon_and_daemon_status_stop_work() {
    let sandbox = TestSandbox::new("reaper");
    let sock1 = sandbox.socket("idle-reap.sock");
    let server = DaemonServer::start(
        &sock1,
        DaemonConfig {
            session_ttl: Duration::from_millis(120),
            reaper_interval: Duration::from_millis(60),
            daemon_idle_timeout: Some(Duration::from_millis(200)),
            runtime_dir: Some(sandbox.runtime_dir()),
            chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
            ..DaemonConfig::default()
        },
    )
    .await
    .unwrap();

    let IpcResponse::Json { value: status } = server.send(req("default", IpcCommand::DaemonStatus)).await else {
        panic!("expected DaemonStatus Json");
    };
    assert_eq!(status["daemon_pid"], std::process::id());
    assert_eq!(status["active_sessions"], 0);

    tokio::time::timeout(Duration::from_secs(2), server.wait_shutdown())
        .await
        .expect("idle daemon should auto-exit via background reaper");

    let sock2 = sandbox.socket("stop.sock");
    let server2 = DaemonServer::start(
        &sock2,
        DaemonConfig {
            daemon_idle_timeout: None,
            runtime_dir: Some(sandbox.runtime_dir()),
            chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
            ..DaemonConfig::default()
        },
    )
    .await
    .unwrap();
    let IpcResponse::Text { content } = server2.send(req("default", IpcCommand::DaemonStop)).await else {
        panic!("expected DaemonStop Text");
    };
    assert!(content.contains("stopped"));
    tokio::time::timeout(Duration::from_secs(2), server2.wait_shutdown())
        .await
        .expect("daemon stop should trigger clean shutdown");
}
