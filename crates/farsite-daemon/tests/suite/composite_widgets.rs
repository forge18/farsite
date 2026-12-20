//! Phase 5 composite widget tests: `--clear-overlays`, `fill`, `pick`, `set-date`, and `collect`.


use crate::common::shared_corpus_url;
use crate::common::{eval_text, shared_daemon, session_req};
use farsite_proto::{IpcCommand, IpcResponse, RegionKind, RequestOptions};

#[tokio::test]
async fn clear_overlays_dismisses_cookie_banner_on_open() {
    let base = shared_corpus_url();
    let mut state = shared_daemon("p5-overlays").await;

    let IpcResponse::Map(cmap) = state
        .handle_request(session_req(
            "ov",
            RequestOptions { clear_overlays: true, ..Default::default() },
            IpcCommand::Open { url: format!("{}/04-cookie-overlay.html", base), headed: false },
        ))
        .await
    else {
        panic!("expected Map");
    };
    assert!(cmap.regions.iter().all(|r| r.kind != RegionKind::Dialog));
}

#[tokio::test]
async fn fill_populates_multiple_form_fields_in_one_call() {
    let base = shared_corpus_url();
    let mut state = shared_daemon("p5-fill").await;

    let IpcResponse::Map(lmap) = state
        .handle_request(session_req(
            "fill",
            Default::default(),
            IpcCommand::Open { url: format!("{}/02-login-form.html", base), headed: false },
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
    let base = shared_corpus_url();
    let mut state = shared_daemon("p5-pick-date").await;

    let IpcResponse::Map(pmap) = state
        .handle_request(session_req("pick", Default::default(), IpcCommand::Open { url: format!("{}/10-async-combobox.html", base), headed: false }))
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
        .handle_request(session_req("date", Default::default(), IpcCommand::Open { url: format!("{}/11-date-picker.html", base), headed: false }))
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
    let base = shared_corpus_url();
    let mut state = shared_daemon("p5-collect").await;

    let IpcResponse::Map(lmap) = state
        .handle_request(session_req("list", Default::default(), IpcCommand::Open { url: format!("{}/07-paginated-list.html", base), headed: false }))
        .await
    else {
        panic!("expected Map");
    };
    let list_r = lmap.regions.iter().find(|r| r.kind == RegionKind::List).unwrap().id;
    let IpcResponse::Json { value } = state
        .handle_request(session_req("list", Default::default(), IpcCommand::Collect { list: list_r, limit: Some(15), out: None, format: None, schema: None }))
        .await
    else {
        panic!("expected JSON from collect");
    };
    assert_eq!(value["count"], 15);
    assert!(value["items"][0].as_str().unwrap().contains("Widget #1"));
    assert!(value["items"][14].as_str().unwrap().contains("Widget #15"));
}
