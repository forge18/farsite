//! Consolidated trusted input, fail-closed occlusion diagnostics, and mutation guardrails
//! (`--confirm-writes`, `--dry-run`).

mod common;

use common::{eval_text, isolated_daemon, session_req};
use farsite_net::corpus_server::CorpusServer;
use farsite_proto::{
    ActionOp, DiagnosticCode, IpcCommand, IpcResponse, NetOp, RegionKind, RequestOptions,
};
use farsite_testkit::{TestSandbox, corpus_root};

#[tokio::test]
async fn trusted_input_types_email_and_submits_login_form() {
    let sb = TestSandbox::new("p4-login");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Map(map) = state
        .handle_request(session_req(
            "login",
            Default::default(),
            IpcCommand::Open { url: format!("{}/02-login-form.html", server.base_url()), headed: false },
        ))
        .await
    else { panic!("expected Map"); };
    let form_r = map.regions.iter().find(|r| r.kind == RegionKind::Form).unwrap().id;
    let IpcResponse::Zoom(zoom) = state
        .handle_request(session_req("login", Default::default(), IpcCommand::Zoom { region: form_r }))
        .await
    else { panic!("expected Zoom"); };
    let email_ref = zoom.nodes.iter().find(|n| n.name.as_deref() == Some("Email")).unwrap().r#ref;
    let IpcResponse::Diff { diff, .. } = state
        .handle_request(session_req(
            "login",
            Default::default(),
            IpcCommand::Act { target: email_ref, action: ActionOp::Type { text: "ada@sim.dev".into(), clear: true }, adaptive_key: None },
        ))
        .await
    else { panic!("expected Diff on type"); };
    assert!(!diff.no_effect);

    let IpcResponse::Zoom(zoom2) = state
        .handle_request(session_req("login", Default::default(), IpcCommand::Zoom { region: form_r }))
        .await
    else { panic!("expected Zoom2"); };
    // Real HTML constraint validation requires both fields.
    let password = zoom2.nodes.iter().find(|n| n.name.as_deref() == Some("Password")).unwrap().r#ref;
    let filled = state.handle_request(session_req("login", Default::default(),
        IpcCommand::Act { target: password, action: ActionOp::Type { text: "test-password".into(), clear: true }, adaptive_key: None })).await;
    assert!(matches!(filled, IpcResponse::Diff { .. }));
    let IpcResponse::Zoom(zoom2) = state.handle_request(session_req("login", Default::default(),
        IpcCommand::Zoom { region: form_r })).await else { panic!("expected updated zoom"); };
    let submit_ref = zoom2.nodes.iter().find(|n| n.role == "button").unwrap().r#ref;
    let IpcResponse::Diff { diff, .. } = state
        .handle_request(session_req(
            "login",
            Default::default(),
            IpcCommand::Act { target: submit_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None },
        ))
        .await
    else { panic!("expected Diff on submit"); };
    assert!(!diff.no_effect);

    let opts = RequestOptions { session: Some("login".into()), ..Default::default() };
    assert_eq!(eval_text(&mut state, &opts, "document.getElementById('status').textContent").await, "Signed in as ada@sim.dev");
}

#[tokio::test]
async fn occluded_cta_fails_closed_with_suggested_dismiss_ref() {
    let sb = TestSandbox::new("p4-occlusion");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Map(cmap) = state
        .handle_request(session_req(
            "cookie",
            Default::default(),
            IpcCommand::Open { url: format!("{}/04-cookie-overlay.html", server.base_url()), headed: false },
        ))
        .await
    else { panic!("expected Map"); };
    let main_r = cmap.regions.iter().find(|r| r.kind == RegionKind::Main).unwrap().id;
    let IpcResponse::Zoom(czoom) = state
        .handle_request(session_req("cookie", Default::default(), IpcCommand::Zoom { region: main_r }))
        .await
    else { panic!("expected Zoom"); };
    let dl_ref = czoom.nodes.iter().find(|n| n.name.as_deref() == Some("Download PDF")).unwrap().r#ref;

    let IpcResponse::Error { diagnostic } = state
        .handle_request(session_req(
            "cookie",
            Default::default(),
            IpcCommand::Act { target: dl_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None },
        ))
        .await
    else { panic!("expected OCCLUDED error"); };
    assert_eq!(diagnostic.code, DiagnosticCode::Occluded);
    let accept_ref = diagnostic.suggested_ref.expect("suggested Accept button");

    let IpcResponse::Diff { diff, .. } = state
        .handle_request(session_req(
            "cookie",
            Default::default(),
            IpcCommand::Act { target: accept_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None },
        ))
        .await
    else { panic!("expected Diff after dismiss"); };
    assert!(!diff.no_effect);

    let IpcResponse::Map(cmap2) = state.handle_request(session_req("cookie", Default::default(), IpcCommand::Map)).await else {
        panic!("expected Map2");
    };
    assert!(cmap2.regions.iter().all(|r| r.kind != RegionKind::Dialog));
}

#[tokio::test]
async fn dry_run_and_confirm_writes_gate_destructive_actions() {
    let sb = TestSandbox::new("guardrails");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Map(map) = state
        .handle_request(session_req(
            "guard",
            Default::default(),
            IpcCommand::Open { url: format!("{}/22-destructive-actions.html", server.base_url()), headed: false },
        ))
        .await
    else { panic!("expected Map"); };
    let form_r = map.regions.iter().find(|r| r.kind == RegionKind::Form).unwrap().id;
    let IpcResponse::Zoom(zoom) = state
        .handle_request(session_req("guard", Default::default(), IpcCommand::Zoom { region: form_r }))
        .await
    else { panic!("expected Zoom"); };
    let delete_ref = zoom.nodes.iter().find(|n| n.name.as_deref() == Some("Delete Workspace")).unwrap().r#ref;

    // 1. `--confirm-writes` blocks DELETE submit before touching backend.
    let IpcResponse::Error { diagnostic } = state
        .handle_request(session_req(
            "guard",
            RequestOptions { confirm_writes: true, ..Default::default() },
            IpcCommand::Act { target: delete_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None },
        ))
        .await
    else { panic!("expected BLOCKED_BY_GUARDRAIL under --confirm-writes"); };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
    assert!(diagnostic.message.contains("DELETE"), "actual: {}", diagnostic.message);

    // 2. `--dry-run` previews without executing.
    let IpcResponse::Error { diagnostic: dry_diag } = state
        .handle_request(session_req(
            "guard",
            RequestOptions { dry_run: true, ..Default::default() },
            IpcCommand::Act { target: delete_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None },
        ))
        .await
    else { panic!("expected BLOCKED_BY_GUARDRAIL under --dry-run"); };
    assert_eq!(dry_diag.code, DiagnosticCode::BlockedByGuardrail);
    assert!(dry_diag.message.contains("DRY_RUN"));

    let IpcResponse::Json { value: net_list } = state
        .handle_request(session_req("guard", Default::default(), IpcCommand::Net { op: NetOp::List }))
        .await
    else { panic!("expected Net list"); };
    assert!(net_list["requests"].as_array().unwrap().iter().all(|request| request["method"] == "GET"));

    // 3. Re-running without guardrail commits cleanly.
    let IpcResponse::Diff { diff, .. } = state
        .handle_request(session_req(
            "guard",
            Default::default(),
            IpcCommand::Act { target: delete_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None },
        ))
        .await
    else { panic!("expected Diff when committed"); };
    assert!(!diff.no_effect);
}
