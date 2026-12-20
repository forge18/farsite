//! Protect tab isolation, request policy enforcement, and persisted browser state at the BiDi boundary.

mod support;
use farsite_bidi::{FirefoxStorageState, FirefoxTab};
use farsite_net::MockRule;
use farsite_proto::{EmulateConfig, HttpPolicy};
use serde_json::json;
use support::{MockBrowser, URL, VIEWPORT, cookie, frame_created, read_only, request};

#[tokio::test]
async fn popup_close_preserves_opener_user_context() {
    let mock = MockBrowser::new(false).await;
    let opener = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    let popup = mock.attach(HttpPolicy::default(), vec![]).await;
    popup.close().await;
    assert_eq!(
        mock.params("browsingContext.close").await,
        vec![json!({ "context": "popup" })]
    );
    assert!(mock.params("browser.removeUserContext").await.is_empty());
    opener.close().await;
    assert_eq!(
        mock.params("browser.removeUserContext").await,
        vec![json!({ "userContext": "uc-1" })]
    );
}

#[tokio::test]
async fn open_with_policy_fails_before_navigation_when_intercept_rejected() {
    let mock = MockBrowser::new(true).await;
    let result = FirefoxTab::open(
        mock.bidi.clone(),
        1,
        URL,
        VIEWPORT,
        false,
        read_only(),
        vec![],
        None,
    )
    .await;
    assert!(result.is_err());
    assert!(mock.params("browsingContext.navigate").await.is_empty());
    assert_eq!(
        mock.params("browser.removeUserContext").await,
        vec![json!({ "userContext": "uc-1" })]
    );
}

#[tokio::test]
async fn popup_with_mocks_fails_closed_when_intercept_rejected() {
    let mock = MockBrowser::new(true).await;
    let result = FirefoxTab::attach_existing_context(
        mock.bidi.clone(),
        2,
        "uc-1".into(),
        "popup".into(),
        VIEWPORT,
        false,
        HttpPolicy::default(),
        vec![MockRule::new("/mock", 200, "text/plain", b"ok")],
    )
    .await;
    assert!(result.is_err());
    assert_eq!(
        mock.params("network.addIntercept").await[0]["contexts"],
        json!(["popup"])
    );
    assert!(mock.params("browser.removeUserContext").await.is_empty());
}

#[tokio::test]
async fn popup_installs_policy_intercept_and_resolves_nested_frame_requests() {
    let mock = MockBrowser::new(false).await;
    let popup = mock.attach(read_only(), vec![]).await;
    assert_eq!(
        mock.params("network.addIntercept").await[0]["contexts"],
        json!(["popup"])
    );
    mock.emit(vec![
        frame_created("child", "popup"),
        frame_created("nested", "child"),
        request("nested", "post", "POST", URL),
    ])
    .await;
    mock.wait_for_request_action("network.failRequest", "post")
        .await;
    popup.close().await;
}

#[tokio::test]
async fn strict_offline_replay_fulfills_mocks_and_blocks_unmatched_requests() {
    let mock = MockBrowser::new(false).await;
    let mut tab = mock
        .open(
            HttpPolicy::default(),
            vec![MockRule::new("/mock", 201, "text/plain", b"recorded")],
            None,
            &[],
        )
        .await;
    tab.emulate(&EmulateConfig {
        offline: Some(true),
        ..Default::default()
    })
    .await
    .unwrap();
    mock.emit(vec![
        frame_created("child", "root"),
        request("child", "hit", "GET", "https://app.example.test/mock"),
        request("root", "miss", "GET", URL),
    ])
    .await;
    let response = mock
        .wait_for_request_action("network.provideResponse", "hit")
        .await;
    assert_eq!(response["statusCode"], 201);
    assert_eq!(response["body"]["value"], "recorded");
    mock.wait_for_request_action("network.failRequest", "miss")
        .await;
    tab.close().await;
}

#[tokio::test]
async fn storage_preload_is_origin_guarded_and_removed_after_initial_navigation() {
    let mock = MockBrowser::new(false).await;
    let storage = FirefoxStorageState {
        origin: "https://original.example.test".into(),
        local_storage: [("local-key".into(), "value".into())].into(),
        session_storage: [("session-key".into(), "value".into())].into(),
        ..Default::default()
    };
    let tab = mock
        .open(HttpPolicy::default(), vec![], Some(&storage), &[])
        .await;
    let calls = mock.calls.lock().await;
    let (install, preload) = calls
        .iter()
        .enumerate()
        .find(|(_, c)| {
            c["method"] == "script.addPreloadScript"
                && c["params"]["functionDeclaration"]
                    .as_str()
                    .unwrap()
                    .contains("__farsiteStorageRestored")
        })
        .unwrap();
    let declaration = preload["params"]["functionDeclaration"].as_str().unwrap();
    assert!(declaration.contains("if (location.origin === \"https://original.example.test\" && !globalThis.__farsiteStorageRestored)"));
    assert!(declaration.contains("globalThis.__farsiteStorageRestored = true;"));
    assert!(declaration.contains("local-key") && declaration.contains("session-key"));
    let navigate = calls
        .iter()
        .position(|c| c["method"] == "browsingContext.navigate")
        .unwrap();
    let remove = calls
        .iter()
        .position(|c| c["method"] == "script.removePreloadScript")
        .unwrap();
    assert!(install < navigate && navigate < remove);
    assert_eq!(
        calls[remove]["params"]["script"],
        format!("script-{}", preload["id"])
    );
    drop(calls);
    tab.close().await;
}

#[tokio::test]
async fn clear_init_scripts_removes_only_user_preloads_and_is_idempotent() {
    let mock = MockBrowser::new(false).await;
    let mut tab = mock
        .open(
            HttpPolicy::default(),
            vec![],
            None,
            &["globalThis.first = true;".into()],
        )
        .await;
    tab.add_init_script("globalThis.second = true;")
        .await
        .unwrap();
    let user_ids: Vec<_> = mock
        .calls
        .lock()
        .await
        .iter()
        .filter(|c| {
            c["method"] == "script.addPreloadScript"
                && c["params"]["functionDeclaration"]
                    .as_str()
                    .is_some_and(|function| {
                        function.contains("globalThis.first = true;")
                            || function.contains("globalThis.second = true;")
                    })
        })
        .map(|c| format!("script-{}", c["id"]))
        .collect();
    assert_eq!(user_ids.len(), 2);
    tab.clear_init_scripts().await.unwrap();
    tab.clear_init_scripts().await.unwrap();
    let removed = mock.params("script.removePreloadScript").await;
    assert_eq!(
        removed,
        vec![
            json!({ "script": user_ids[1] }),
            json!({ "script": user_ids[0] })
        ]
    );
    tab.close().await;
}

#[tokio::test]
async fn cookies_export_plain_values_and_restore_both_formats() {
    let mock = MockBrowser::new(false).await;
    let mut normalized = cookie();
    normalized["value"] = json!("example");
    let storage = FirefoxStorageState {
        cookies: vec![cookie(), normalized.clone()],
        ..Default::default()
    };
    let tab = mock
        .open(HttpPolicy::default(), vec![], Some(&storage), &[])
        .await;
    assert_eq!(tab.get_cookies().await.unwrap(), vec![normalized.clone()]);
    assert_eq!(
        tab.export_storage_state().await.unwrap().cookies,
        vec![normalized]
    );
    let restored = mock.params("storage.setCookie").await;
    assert_eq!(restored.len(), 2);
    assert_eq!(restored[0]["cookie"], cookie());
    assert_eq!(restored[1]["cookie"], cookie());
    tab.close().await;
}

#[tokio::test]
async fn viewport_update_preserves_previous_dpr() {
    let mock = MockBrowser::new(false).await;
    let mut tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    tab.emulate(&EmulateConfig {
        dpr: Some(2.5),
        ..Default::default()
    })
    .await
    .unwrap();
    tab.emulate(&EmulateConfig {
        viewport: Some((800, 600)),
        ..Default::default()
    })
    .await
    .unwrap();
    let viewports = mock.params("browsingContext.setViewport").await;
    assert_eq!(viewports.len(), 3);
    assert_eq!(
        viewports[2]["viewport"],
        json!({ "width": 800, "height": 600 })
    );
    assert_eq!(viewports[2]["devicePixelRatio"], 2.5);
    tab.close().await;
}

#[tokio::test]
async fn blocked_frame_request_is_owned_by_intercept_id_when_creation_was_missed() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(read_only(), vec![], None, &[]).await;
    let mut foreign = request("unrelated", "foreign", "POST", URL);
    foreign["params"]["intercepts"] = json!(["another-intercept"]);
    let mut own = request("not-yet-discovered", "own", "POST", URL);
    own["params"]["intercepts"] = json!(["intercept-1"]);
    mock.emit(vec![foreign, own]).await;
    mock.wait_for_request_action("network.failRequest", "own")
        .await;
    let history = tab.network_history().await;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].request_id, "own");
    tab.close().await;
}

#[tokio::test]
async fn rejected_viewport_update_preserves_last_applied_dpr() {
    let mock = MockBrowser::new(false).await;
    let mut tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    tab.emulate(&EmulateConfig {
        dpr: Some(2.0),
        ..Default::default()
    })
    .await
    .unwrap();
    let failed = tab
        .emulate(&EmulateConfig {
            viewport: Some((0, 600)),
            dpr: Some(4.0),
            ..Default::default()
        })
        .await;
    assert!(failed.is_err());
    tab.emulate(&EmulateConfig {
        viewport: Some((800, 600)),
        ..Default::default()
    })
    .await
    .unwrap();
    let viewports = mock.params("browsingContext.setViewport").await;
    assert_eq!(viewports.last().unwrap()["devicePixelRatio"], 2.0);
    tab.close().await;
}

#[tokio::test]
async fn destroyed_child_request_completion_is_still_recorded() {
    let mock = MockBrowser::new(false).await;
    let tab = mock.open(read_only(), vec![], None, &[]).await;
    mock.emit(vec![
        frame_created("child", "root"),
        request("child", "child-request", "POST", URL),
    ])
    .await;
    mock.wait_for_request_action("network.failRequest", "child-request")
        .await;
    mock.emit(vec![
        json!({ "type": "event", "method": "browsingContext.contextDestroyed", "params": {"context": "child"} }),
        json!({ "type": "event", "method": "network.fetchError", "params": { "context": "child", "request": {"request": "child-request"} } }),
        request("root", "barrier", "POST", URL),
    ]).await;
    mock.wait_for_request_action("network.failRequest", "barrier")
        .await;
    assert_eq!(tab.in_flight_count(), 1);
    assert!(tab.network_history().await[0].failed);
    tab.close().await;
}

#[tokio::test]
async fn pinch_uses_two_synchronized_touch_sources_and_releases() {
    use farsite_proto::TouchOp;
    let mock = MockBrowser::new(false).await;
    let mut tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    tab.touch(&TouchOp::Pinch {
        x: 100.0,
        y: 80.0,
        start_distance: 20.0,
        end_distance: 60.0,
        steps: 1,
        angle_deg: 0.0,
    })
    .await
    .unwrap();
    let calls = mock.params("input.performActions").await;
    let sources = calls[0]["actions"].as_array().unwrap();
    assert_eq!(sources.len(), 2);
    for (i, source) in sources.iter().enumerate() {
        assert_eq!(source["id"], format!("finger{}", i + 1));
        assert_eq!(source["parameters"]["pointerType"], "touch");
        let ticks = source["actions"].as_array().unwrap();
        assert_eq!(ticks.len(), 7);
        assert_eq!(ticks[0]["x"], if i == 0 { 90 } else { 110 });
        assert_eq!(ticks[1]["type"], "pointerDown");
        assert_eq!(ticks[5]["x"], if i == 0 { 70 } else { 130 });
        assert_eq!(ticks[6]["type"], "pointerUp");
    }
    assert_eq!(
        mock.params("input.releaseActions").await,
        vec![json!({"context":"root"})]
    );
    tab.close().await;
}

#[tokio::test]
async fn raw_mouse_down_up_and_wheel_follow_the_last_move() {
    use farsite_proto::MouseOp;
    let mock = MockBrowser::new(false).await;
    let mut tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    tab.mouse(&MouseOp::Move { x: 123.0, y: 456.0 })
        .await
        .unwrap();
    tab.mouse(&MouseOp::Down {
        button: "left".into(),
    })
    .await
    .unwrap();
    tab.mouse(&MouseOp::Wheel { dx: 0, dy: 20 }).await.unwrap();
    tab.mouse(&MouseOp::Up {
        button: "left".into(),
    })
    .await
    .unwrap();
    for call in mock.params("input.performActions").await {
        let tick = &call["actions"][0]["actions"][0];
        assert_eq!(tick["x"], 123);
        assert_eq!(tick["y"], 456);
    }
    tab.close().await;
}

#[tokio::test]
async fn missing_frame_never_evaluates_in_main_document() {
    let mock = MockBrowser::new(false).await;
    let mut tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    let before = mock.params("script.evaluate").await.len();
    let err = tab.eval_in_frame(99, "document.title").await.unwrap_err();
    assert!(err.to_string().contains("Detached frame 99"));
    assert_eq!(mock.params("script.evaluate").await.len(), before);
    tab.close().await;
}

#[tokio::test]
async fn armed_file_chooser_uploads_to_the_dialog_element() {
    use farsite_proto::FileChooserOp;
    let mock = MockBrowser::new(false).await;
    let mut tab = mock.open(HttpPolicy::default(), vec![], None, &[]).await;
    tab.file_chooser(&FileChooserOp::Set {
        paths: vec!["fixture.txt".into()],
    })
    .await
    .unwrap();
    mock.emit(vec![
        json!({"type":"event","method":"input.fileDialogOpened",
        "params":{"context":"root","element":{"sharedId":"upload"},"multiple":false}}),
    ])
    .await;
    assert_eq!(
        mock.wait_for_method("input.setFiles").await,
        json!({"context":"root","element":{"sharedId":"upload"},"files":["fixture.txt"]})
    );
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Clear).await.unwrap()["armed"],
        false
    );
    assert_eq!(
        mock.params("session.unsubscribe").await[0]["events"],
        json!(["input.fileDialogOpened"])
    );
    tab.close().await;
}
