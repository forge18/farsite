//! Regression tests for BiDi multi-touch pinch, stateful mouse, detached frames, and file chooser.

mod support;
use farsite_proto::HttpPolicy;
use serde_json::json;
use support::MockBrowser;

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
