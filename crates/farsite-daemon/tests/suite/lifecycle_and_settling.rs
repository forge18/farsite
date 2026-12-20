//! Consolidated daemon lifecycle, settling heuristics, concurrent session TTL reaping,
//! NetClient ring-buffer cap, and background reaper tests.

use crate::common::{assert_owner_only, eval_text, shared_corpus_url, shared_daemon, standalone_daemon};
use farsite_daemon::{DaemonConfig, DaemonServer, DaemonState};
use farsite_net::{MockRule, NetClient};
use farsite_proto::{
    ActionOp, DiagnosticCode, IpcCommand, IpcRequest, IpcResponse, NetOp, RequestOptions, StorageOp,
    StorageScope,
};
use farsite_testkit::{TestSandbox, start_html_server};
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

#[cfg(unix)]
#[allow(unsafe_code)]
fn kill_browser_process(pid: u32) -> bool {
    unsafe extern "C" { fn kill(pid: i32, signal: i32) -> i32; }
    i32::try_from(pid).is_ok_and(|pid| unsafe { kill(pid, 9) == 0 })
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn kill_browser_process(pid: u32) -> bool {
    use std::ffi::c_void;
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
        fn TerminateProcess(process: *mut c_void, exit_code: u32) -> i32;
        fn CloseHandle(handle: *mut c_void) -> i32;
    }
    const PROCESS_TERMINATE: u32 = 0x0001;
    let process = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
    if process.is_null() { return false; }
    let killed = unsafe { TerminateProcess(process, 1) != 0 };
    unsafe { CloseHandle(process); }
    killed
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
    let base = shared_corpus_url();
    let mut state = DaemonState::new(DaemonConfig {
        max_tabs_per_session: 2,
        runtime_dir: Some(sb.runtime_dir()),
        chrome_disk_cache_dir: Some(sb.chrome_cache_dir()),
        ..DaemonConfig::default()
    });
    let url = format!("{}/01-static-article.html", base);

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
    state.shutdown().await;
}

#[tokio::test]
async fn chrome_handoff_waits_for_login_redirect_and_returns_storage_headless() {
    let sandbox = TestSandbox::new("handoff");
    let base = start_html_server(r#"<title>Account</title><main>Authentication is processing</main><script>document.cookie='auth=preserved; path=/';if(location.pathname==='/home')document.querySelector('main').innerHTML='<h1>Welcome to your account dashboard</h1><button>Continue</button>';else setTimeout(()=>location.href='/home',300)</script>"#).await;
    let saved = sandbox.path().join("storage.json");
    let mut daemon = shared_daemon("handoff").await;
    let opts = RequestOptions::default();
    daemon.handle_request(IpcRequest { command: IpcCommand::Open { url: base, headed: false }, options: opts.clone() }).await;
    let response = daemon.handle_request(IpcRequest {
        command: IpcCommand::Handoff { until_url: Some("**/home".into()), wait_ready: true, timeout_ms: 5000, return_headless: true, save_state: Some(saved.to_string_lossy().into_owned()) },
        options: opts.clone(),
    }).await;
    let IpcResponse::Json { value } = response else { panic!("expected handoff JSON, got {response:?}"); };
    assert_eq!(value["handed_off"], true);
    assert_eq!(value["returned_headless"], true);
    assert!(value["url"].as_str().unwrap().ends_with("/home"));
    assert_owner_only(&saved);
    assert!(eval_text(&mut daemon, &opts, "document.cookie").await.contains("auth=preserved"));
}

#[tokio::test]
async fn concurrent_isolated_sessions_respect_ram_cap_and_ttl_expiry() {
    let sb = TestSandbox::new("ttl-reap");
    let base = shared_corpus_url();
    let mut state = DaemonState::new(DaemonConfig {
        session_ttl: Duration::from_secs(60),
        max_sessions: 16,
        max_session_mem_bytes: 64 * 1024 * 1024,
        runtime_dir: Some(sb.runtime_dir()),
        chrome_disk_cache_dir: Some(sb.chrome_cache_dir()),
        ..DaemonConfig::default()
    });

    for i in 0..10 {
        let sid = format!("agent-{i}");
        assert!(matches!(
            state.handle_request(req(&sid, IpcCommand::Open { url: format!("{}/01-static-article.html", base), headed: false })).await,
            IpcResponse::Map(_)
        ));
        assert!(matches!(
            state.handle_request(req(&sid, IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Set { key: "who".into(), value: sid.clone() } })).await,
            IpcResponse::Json { .. }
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
    assert!(perf_val["estimated_mem_bytes"].as_u64().unwrap() < 64 * 1024 * 1024);

    let reaped = state.reap_expired_at(std::time::Instant::now() + Duration::from_secs(120)).await;
    assert_eq!((reaped, state.session_count()), (10, 0));
    state.shutdown().await;
}

#[tokio::test]
async fn settling_waits_for_async_fetch_and_reports_timeout_when_stuck() {
    let sb = TestSandbox::new("settling");
    let base = shared_corpus_url();
    let mut state = DaemonState::new(DaemonConfig {
        settle_timeout: Duration::from_millis(500),
        runtime_dir: Some(sb.runtime_dir()),
        chrome_disk_cache_dir: Some(sb.chrome_cache_dir()),
        ..DaemonConfig::default()
    });

    let IpcResponse::Map(map) = state
        .handle_request(req("diag", IpcCommand::Open { url: format!("{}/24-console-network-errors.html", base), headed: false }))
        .await
    else { panic!("expected Map"); };
    let IpcResponse::Zoom(zoom) = state.handle_request(req("diag", IpcCommand::Zoom { region: map.regions[0].id })).await else {
        panic!("expected Zoom");
    };
    let fail_btn = zoom.nodes.iter().find(|n| n.name.as_deref() == Some("Trigger Failed Fetch")).unwrap().r#ref;
    let _ = state.handle_request(req("diag", IpcCommand::Act { target: fail_btn, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None })).await;

    let IpcResponse::Json { value: diag } = state.handle_request(req("diag", IpcCommand::Diag)).await else {
        panic!("expected Diag JSON");
    };
    assert!(diag["console"].as_array().unwrap().iter().any(|c| c["message"] == "Deprecated widget loaded"));
    assert_eq!(diag["failed_requests"].as_array().unwrap().len(), 1);
    assert_eq!(diag["failed_requests"][0]["status"], 500);

    state.shutdown().await;

    let mut short_state = DaemonState::new(DaemonConfig {
        settle_timeout: Duration::from_millis(40),
        runtime_dir: Some(sb.runtime_dir()),
        chrome_disk_cache_dir: Some(sb.chrome_cache_dir()),
        ..DaemonConfig::default()
    });
    let IpcResponse::Map(m2) = short_state
        .handle_request(req("slow", IpcCommand::Open { url: format!("{}/01-static-article.html", base), headed: false }))
        .await
    else { panic!("expected Map"); };
    let _ = short_state.handle_request(req("slow", IpcCommand::Eval { expression: "setInterval(() => document.body.dataset.tick = String(Date.now()), 10)".into() })).await;
    let nav_region = m2.regions.iter().find(|r| r.interactive_count > 0).unwrap().id;
    let IpcResponse::Zoom(z2) = short_state.handle_request(req("slow", IpcCommand::Zoom { region: nav_region })).await else {
        panic!("expected Zoom");
    };
    let IpcResponse::Error { diagnostic } = short_state
        .handle_request(req("slow", IpcCommand::Act { target: z2.nodes[0].r#ref, action: ActionOp::Hover, adaptive_key: None }))
        .await
    else { panic!("expected settle diagnostic"); };
    assert_eq!(diagnostic.code, DiagnosticCode::SettleTimeout);
    short_state.shutdown().await;
}

#[tokio::test]
async fn chrome_recovers_cleanly_after_browser_process_crash() {
    let sandbox = TestSandbox::new("crash-rec");
    let url = start_html_server("<main><h1>Crash recovery</h1></main>").await;
    let mut daemon = standalone_daemon(&sandbox);
    assert!(matches!(daemon.handle_request(req("crash", IpcCommand::Open { url: url.clone(), headed: false })).await, IpcResponse::Map(_)));
    let IpcResponse::Json { value: status } = daemon.handle_request(req("crash", IpcCommand::DaemonStatus)).await else { panic!("expected DaemonStatus"); };
    let pid = u32::try_from(status["chrome_pids"][0].as_u64().expect("managed Chrome pid")).expect("pid fits u32");
    assert!(kill_browser_process(pid), "failed to kill managed Chrome pid {pid}");
    let failed = tokio::time::timeout(Duration::from_secs(5), daemon.handle_request(req("crash", IpcCommand::Eval { expression: "document.title".into() }))).await.expect("dead browser request must not hang");
    assert!(matches!(failed, IpcResponse::Error { .. }), "expected clean dead-browser error: {failed:?}");
    assert!(matches!(tokio::time::timeout(Duration::from_secs(15), daemon.handle_request(req("crash", IpcCommand::Open { url, headed: false }))).await.expect("relaunch must not hang"), IpcResponse::Map(_)));
    daemon.handle_request(req("crash", IpcCommand::SessionClose { name: None })).await;
    let IpcResponse::Json { value: final_status } = daemon.handle_request(req("crash", IpcCommand::DaemonStatus)).await else { panic!("expected final DaemonStatus"); };
    assert!(final_status["chrome_pids"].as_array().unwrap().is_empty(), "browser processes remain: {final_status}");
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
    server2.shutdown().await;
    assert!(!sock2.exists());
    assert!(!std::fs::read_dir(sandbox.runtime_dir()).unwrap().any(|entry| entry.unwrap().path().extension().is_some_and(|ext| ext == "json")));
}

#[tokio::test]
async fn session_list_filters_by_owner() {
    let mut state = DaemonState::new(DaemonConfig::default());
    for (id, owner) in [("a", "alice"), ("b", "bob")] {
        let mut request = req(id, IpcCommand::Net { op: NetOp::RouteList });
        request.options.owner = Some(owner.into());
        let _ = state.handle_request(request).await;
    }
    let IpcResponse::Json { value } = state.handle_request(req("x", IpcCommand::SessionList { owner: Some("alice".into()) })).await else { panic!("expected sessions JSON"); };
    assert_eq!(value["count"], 1);
    assert_eq!(value["sessions"][0]["owner"], "alice");
    state.shutdown().await;
}

#[tokio::test]
async fn daemon_drain_rejects_new_sessions_and_shuts_down_after_close() {
    let sandbox = TestSandbox::new("drain");
    let socket = sandbox.socket("drain.sock");
    let server = DaemonServer::start(&socket, DaemonConfig { daemon_idle_timeout: None, runtime_dir: Some(sandbox.runtime_dir()), ..Default::default() }).await.unwrap();
    assert!(matches!(server.send(req("kept", IpcCommand::Net { op: NetOp::RouteList })).await, IpcResponse::Json { .. }));
    let IpcResponse::Json { value: waiting } = server.send(req("ctl", IpcCommand::DaemonDrain { timeout_ms: Some(0) })).await else { panic!("expected drain status"); };
    assert_eq!(waiting["drained"], false);
    let IpcResponse::Json { value: status } = server.send(req("ctl", IpcCommand::DaemonStatus)).await else { panic!("expected daemon status"); };
    assert_eq!(status["draining"], true);
    let IpcResponse::Error { diagnostic } = server.send(req("new", IpcCommand::Net { op: NetOp::RouteList })).await else { panic!("expected drain rejection"); };
    assert_eq!((diagnostic.code, diagnostic.message.as_str()), (DiagnosticCode::Detached, "daemon is draining; refusing new sessions"));
    assert!(matches!(server.send(req("kept", IpcCommand::SessionClose { name: None })).await, IpcResponse::Json { .. }));
    let IpcResponse::Json { value: drained } = server.send(req("ctl", IpcCommand::DaemonDrain { timeout_ms: Some(1000) })).await else { panic!("expected drained response"); };
    assert_eq!(drained["drained"], true);
    server.wait_shutdown().await;
    assert!(!socket.exists());
}
