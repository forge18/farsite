//! Phase 5 composite widget tests: `--clear-overlays`, `fill`, `pick`, `set-date`, and `collect`.

mod common;

use common::{eval_text, isolated_daemon, session_req};
use farsite_net::corpus_server::CorpusServer;
use farsite_proto::{IpcCommand, IpcResponse, RegionKind, RequestOptions};
use farsite_testkit::{TestSandbox, corpus_root};

#[tokio::test]
async fn clear_overlays_dismisses_cookie_banner_on_open() {
    let sb = TestSandbox::new("p5-overlays");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Map(cmap) = state
        .handle_request(session_req(
            "ov",
            RequestOptions { clear_overlays: true, ..Default::default() },
            IpcCommand::Open { url: format!("{}/04-cookie-overlay.html", server.base_url()), headed: false },
        ))
        .await
    else {
        panic!("expected Map");
    };
    assert!(cmap.regions.iter().all(|r| r.kind != RegionKind::Dialog));
}

#[tokio::test]
async fn fill_populates_multiple_form_fields_in_one_call() {
    let sb = TestSandbox::new("p5-fill");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Map(lmap) = state
        .handle_request(session_req(
            "fill",
            Default::default(),
            IpcCommand::Open { url: format!("{}/02-login-form.html", server.base_url()), headed: false },
        ))
        .await
    else {
        panic!("expected Map");
    };
    let form = lmap.regions.iter().find(|r| r.kind == RegionKind::Form).unwrap().id;
    let IpcResponse::Diff { diff, .. } = state
        .handle_request(session_req(
            "fill",
            Default::default(),
            IpcCommand::Fill {
                form,
                fields: vec![
                    ("email".into(), "grace@sim.dev".into()),
                    ("password".into(), "hunter2".into()),
                    ("remember".into(), "true".into()),
                ],
            },
        ))
        .await
    else {
        panic!("expected Diff from fill");
    };
    assert!(!diff.no_effect);
    let opts = RequestOptions { session: Some("fill".into()), ..Default::default() };
    assert_eq!(
        eval_text(&mut state, &opts, "document.getElementById('email').value + ':' + document.getElementById('remember').checked").await,
        "grace@sim.dev:true"
    );
}

#[tokio::test]
async fn pick_selects_async_combobox_and_set_date_updates_input() {
    let sb = TestSandbox::new("p5-pick-date");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Map(pmap) = state
        .handle_request(session_req("pick", Default::default(), IpcCommand::Open { url: format!("{}/10-async-combobox.html", server.base_url()), headed: false }))
        .await
    else {
        panic!("expected Map");
    };
    let IpcResponse::Zoom(pzoom) = state
        .handle_request(session_req("pick", Default::default(), IpcCommand::Zoom { region: pmap.regions[0].id }))
        .await
    else {
        panic!("expected Zoom");
    };
    let combo_ref = pzoom.nodes.iter().find(|n| n.role == "combobox").unwrap().r#ref;
    let IpcResponse::Diff { diff, .. } = state
        .handle_request(session_req("pick", Default::default(), IpcCommand::Pick { target: combo_ref, value: "Austin".into() }))
        .await
    else {
        panic!("expected Diff from pick");
    };
    assert!(!diff.no_effect);
    let pick_opts = RequestOptions { session: Some("pick".into()), ..Default::default() };
    assert_eq!(eval_text(&mut state, &pick_opts, "document.getElementById('selected-city').textContent").await, "Selected: Austin, TX");

    let IpcResponse::Map(dmap) = state
        .handle_request(session_req("date", Default::default(), IpcCommand::Open { url: format!("{}/11-date-picker.html", server.base_url()), headed: false }))
        .await
    else {
        panic!("expected Map");
    };
    let IpcResponse::Zoom(dzoom) = state
        .handle_request(session_req("date", Default::default(), IpcCommand::Zoom { region: dmap.regions[0].id }))
        .await
    else {
        panic!("expected Zoom");
    };
    let date_ref = dzoom.nodes.iter().find(|n| n.role == "textbox").unwrap().r#ref;
    let IpcResponse::Diff { diff, .. } = state
        .handle_request(session_req("date", Default::default(), IpcCommand::SetDate { target: date_ref, iso_date: "2026-12-25".into() }))
        .await
    else {
        panic!("expected Diff from set-date");
    };
    assert!(!diff.no_effect);
}

#[tokio::test]
async fn collect_traverses_all_pages_of_paginated_list() {
    let sb = TestSandbox::new("p5-collect");
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Map(lmap) = state
        .handle_request(session_req("list", Default::default(), IpcCommand::Open { url: format!("{}/07-paginated-list.html", server.base_url()), headed: false }))
        .await
    else {
        panic!("expected Map");
    };
    let list_r = lmap.regions.iter().find(|r| r.kind == RegionKind::List).unwrap().id;
    let IpcResponse::Json { value } = state
        .handle_request(session_req("list", Default::default(), IpcCommand::Collect { list: list_r, limit: Some(15) }))
        .await
    else {
        panic!("expected JSON from collect");
    };
    assert_eq!(value["count"], 15);
    assert!(value["items"][0].as_str().unwrap().contains("Widget #1"));
    assert!(value["items"][14].as_str().unwrap().contains("Widget #15"));
}
