//! Regression tests for CDP multi-touch pinch, stateful mouse, detached frames, and file chooser.

mod session_mock;

use serde_json::json;
use session_mock::{MockCdp, event};

#[tokio::test]
async fn pinch_dispatches_two_continuous_contacts() {
    use farsite_proto::TouchOp;
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.touch(&TouchOp::Pinch {
        x: 100.0,
        y: 80.0,
        start_distance: 20.0,
        end_distance: 60.0,
        steps: 2,
        angle_deg: 0.0,
    })
    .await
    .unwrap();
    let calls = mock.calls("Input.dispatchTouchEvent").await;
    assert_eq!(calls.len(), 6);
    for (i, call) in calls[..5].iter().enumerate() {
        let params = &call["params"];
        assert_eq!(
            params["type"],
            if i == 0 { "touchStart" } else { "touchMove" }
        );
        let points = params["touchPoints"].as_array().unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(points[0]["id"], 1);
        assert_eq!(points[1]["id"], 2);
        assert_eq!(points[0]["x"], 90.0 - 5.0 * i as f64);
        assert_eq!(points[1]["x"], 110.0 + 5.0 * i as f64);
        assert_eq!(points[0]["y"], 80.0);
    }
    assert_eq!(
        calls[5]["params"],
        json!({"type":"touchEnd", "touchPoints":[]})
    );
    tab.close().await;
}

#[tokio::test]
async fn raw_mouse_tracks_position() {
    use farsite_proto::MouseOp;
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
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
    let calls = mock.calls("Input.dispatchMouseEvent").await;
    for call in calls {
        assert_eq!(call["params"]["x"], 123.0);
        assert_eq!(call["params"]["y"], 456.0);
    }
    tab.close().await;
}

#[tokio::test]
async fn raw_click_dispatches_button_count_and_modifiers() {
    use farsite_proto::MouseOp;
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    tab.mouse(&MouseOp::Click {
        x: 45.0,
        y: 67.0,
        button: "right".into(),
        click_count: 2,
        modifiers: vec![
            "Alt".into(),
            "Control".into(),
            "Meta".into(),
            "Shift".into(),
        ],
    })
    .await
    .unwrap();
    let calls = mock.calls("Input.dispatchMouseEvent").await;
    let last = &calls.last().unwrap()["params"];
    assert_eq!(last["button"], "right");
    assert_eq!(last["modifiers"], 15);
    assert_eq!(last["clickCount"], 2);
    tab.close().await;
}

#[tokio::test]
async fn missing_frame_never_evaluates_in_main_document() {
    let mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    let before = mock.calls("Runtime.evaluate").await.len();
    let err = tab.eval_in_frame(99, "document.title").await.unwrap_err();
    assert!(err.to_string().contains("Detached frame 99"));
    assert_eq!(mock.calls("Runtime.evaluate").await.len(), before);
    tab.close().await;
}

#[tokio::test]
async fn armed_file_chooser_uploads_to_the_opened_backend_node() {
    use farsite_proto::FileChooserOp;
    let mut mock = MockCdp::new(None).await;
    let mut tab = mock.open(None).await;
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Set {
            paths: vec!["fixture.txt".into()]
        })
        .await
        .unwrap()["armed"],
        true
    );
    mock.emit_and_sync(vec![event(
        "main",
        "Page.fileChooserOpened",
        json!({"backendNodeId":23}),
    )])
    .await;
    assert_eq!(
        mock.calls("DOM.setFileInputFiles").await[0]["params"],
        json!({"backendNodeId":23,"files":["fixture.txt"]})
    );
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Clear).await.unwrap()["armed"],
        false
    );
    let calls = mock.calls("Page.setInterceptFileChooserDialog").await;
    assert_eq!(calls[0]["params"]["enabled"], true);
    assert_eq!(calls[1]["params"]["enabled"], false);
    tab.close().await;
}
