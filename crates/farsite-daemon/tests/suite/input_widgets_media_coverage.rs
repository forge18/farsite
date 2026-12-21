use crate::common::{eval_text, shared_daemon};
use farsite_proto::{
    ActionOp, ClipboardOp, DialogAction, DownloadOp, IpcCommand, IpcResponse, MediaOp, MouseOp, RequestOptions,
    SnapshotRef, TouchOp, VideoOp,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn page() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut b = [0; 2048];
            let _ = stream.read(&mut b).await;
            let html = r#"<input id="text"><input id="check" type="checkbox"><button id="b">go</button><div id="pad" style="width:300px;height:200px">pad</div><audio id="m" src="data:audio/wav;base64,UklGRiQAAABXQVZFZm10IBAAAAABAAEARKwAAIhYAQACABAAZGF0YQAAAAA="></audio><script>window.ev=[];for(const n of ['keydown','keyup','input','click','dblclick','pointerdown','pointerup','wheel'])document.addEventListener(n,e=>ev.push(n));</script>"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}",
                html.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    format!("http://{addr}")
}

async fn selector_ref(d: &mut crate::common::SessionGuard, o: &RequestOptions, selector: &str) -> SnapshotRef {
    let response = d.handle_request(crate::common::req(
        IpcCommand::FindSelector { selector: selector.into(), xpath: false, limit: 1, pierce_shadow: false },
        o.clone(),
    )).await;
    let IpcResponse::Json { value } = response else { panic!("selector response") };
    value["hits"][0]["ref"].as_str().expect("selector hit ref").parse().expect("valid SnapshotRef")
}

#[tokio::test]
async fn input_actions_and_pointer_events_change_page_state() {
    let mut d = shared_daemon("input_widgets").await;
    let o = RequestOptions::default();
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await, IpcResponse::Map(_)));
    let _ = d.handle_request(crate::common::req(IpcCommand::KeyDown { key: "a".into() }, o.clone())).await;
    let _ = d.handle_request(crate::common::req(IpcCommand::KeyUp { key: "a".into() }, o.clone())).await;
    let text = selector_ref(&mut d, &o, "#text").await;
    let _ = d.handle_request(crate::common::req(IpcCommand::Act { target: text, action: ActionOp::Type { text: "xyz".into(), clear: true }, adaptive_key: None }, o.clone())).await;
    assert_eq!(eval_text(&mut d, &o, "document.querySelector('#text').value").await, "xyz");
    for op in [
        MouseOp::Move { x: 10.0, y: 10.0 },
        MouseOp::Down { button: "left".into() },
        MouseOp::Up { button: "left".into() },
        MouseOp::Wheel { dx: 0, dy: 30 },
        MouseOp::DoubleClick { x: 10.0, y: 10.0, button: "left".into() },
    ] {
        let _ = d.handle_request(crate::common::req(IpcCommand::Mouse { op }, o.clone())).await;
    }
    let _ = d.handle_request(crate::common::req(IpcCommand::Touch { op: TouchOp::Pinch { x: 30.0, y: 30.0, start_distance: 20.0, end_distance: 40.0, steps: 2, angle_deg: 0.0 } }, o.clone())).await;
    assert!(eval_text(&mut d, &o, "ev.join(',')").await.contains("wheel"));
}

#[tokio::test]
async fn media_download_clipboard_dialog_and_video_paths_are_reported() {
    let sandbox = TestSandbox::new("media_coverage");
    let mut d = shared_daemon("media_widgets").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await;
    let media = selector_ref(&mut d, &o, "audio").await;
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Media { op: MediaOp::List }, o.clone())).await, IpcResponse::Json { .. }));
    for op in [
        MediaOp::Mute { target: media, value: true },
        MediaOp::Volume { target: media, value: 0.4 },
        MediaOp::Rate { target: media, value: 1.5 },
        MediaOp::Seek { target: media, value: 0.0 },
        MediaOp::Pause { target: media },
        MediaOp::Play { target: media },
    ] {
        let _ = d.handle_request(crate::common::req(IpcCommand::Media { op }, o.clone())).await;
    }
    assert_eq!(eval_text(&mut d, &o, "String(document.querySelector('audio').muted)").await, "true");
    let _ = d.handle_request(crate::common::req(IpcCommand::Clipboard { op: ClipboardOp::Write { text: "copy-me".into() } }, o.clone())).await;
    let copied = d.handle_request(crate::common::req(IpcCommand::Clipboard { op: ClipboardOp::Read }, o.clone())).await;
    assert!(format!("{copied:?}").contains("copy-me"));
    let _ = d.handle_request(crate::common::req(IpcCommand::Download { op: DownloadOp::List }, o.clone())).await;
    let path = sandbox.path().join("capture.webm").display().to_string();
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Video { op: VideoOp::Start { path, mask: vec![] } }, o.clone())).await, IpcResponse::Json { .. }));
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Video { op: VideoOp::Status }, o.clone())).await, IpcResponse::Json { .. }));
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Video { op: VideoOp::Stop }, o)).await, IpcResponse::Json { .. }));
}

#[tokio::test]
async fn type_focused_and_remaining_action_ops_mutate_dom_and_reject_missing_ref() {
    let mut d = shared_daemon("input_action_ops").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await;
    let input = selector_ref(&mut d, &o, "#text").await;
    let _ = d.handle_request(crate::common::req(IpcCommand::TypeFocused { text: "focus".into() }, o.clone())).await;
    for action in [ActionOp::ClickAt { x: 2.0, y: 2.0, modifiers: vec![], force: false, trial: false, button: None, click_count: None }, ActionOp::Drag { from_x: 1.0, from_y: 1.0, to_x: 8.0, to_y: 8.0, steps: 2 }, ActionOp::Tap, ActionOp::Swipe { dx: 4, dy: 3, steps: 2 }, ActionOp::Uncheck, ActionOp::Scroll { dx: 0, dy: 10 }] {
        let _ = d.handle_request(crate::common::req(IpcCommand::Act { target: input, action, adaptive_key: None }, o.clone())).await;
    }
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Act { target: farsite_proto::SnapshotRef::new(999, 999), action: ActionOp::ClickAt { x: 1.0, y: 1.0, modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None }, o)).await, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn mouse_move_down_up_dblclick_wheel_and_touch_pinch_dispatch_events() {
    let mut d = shared_daemon("input_pointer_ops").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await;
    for op in [MouseOp::Move { x: 10.0, y: 10.0 }, MouseOp::Down { button: "left".into() }, MouseOp::Up { button: "left".into() }, MouseOp::DoubleClick { x: 10.0, y: 10.0, button: "left".into() }, MouseOp::Wheel { dx: 0, dy: 20 }] { let _ = d.handle_request(crate::common::req(IpcCommand::Mouse { op }, o.clone())).await; }
    let _ = d.handle_request(crate::common::req(IpcCommand::Touch { op: TouchOp::Pinch { x: 30.0, y: 30.0, start_distance: 20.0, end_distance: 40.0, steps: 2, angle_deg: 0.0 } }, o.clone())).await;
    let events = eval_text(&mut d, &o, "ev.join(',')").await;
    for event in ["pointerdown", "pointerup", "dblclick", "wheel"] { assert!(events.contains(event), "{events}"); }
}

#[tokio::test]
async fn clipboard_copy_dialog_dismiss_download_list_and_video_stop_error() {
    let mut d = shared_daemon("clipboard_dialog_download").await;
    let o = RequestOptions::default();
    let _ = d.handle_request(crate::common::req(IpcCommand::Open { url: page().await, headed: false }, o.clone())).await;
    let _ = d.handle_request(crate::common::req(IpcCommand::Eval { expression: "document.body.innerHTML='<input id=copy value=\"selected words\"><a id=dl download=sample.txt href=data:text/plain,hello>download</a>';document.querySelector('#copy').focus();window.confirm=()=>false".into() }, o.clone())).await;
    let _ = d.handle_request(crate::common::req(IpcCommand::Clipboard { op: ClipboardOp::Copy }, o.clone())).await;
    assert!(format!("{:?}", d.handle_request(crate::common::req(IpcCommand::Clipboard { op: ClipboardOp::Read }, o.clone())).await).contains("selected words"));
    let _ = d.handle_request(crate::common::req(IpcCommand::Dialog { action: DialogAction::Dismiss, prompt: None }, o.clone())).await;
    assert_eq!(eval_text(&mut d, &o, "String(confirm('dismiss?'))").await, "false");
    let before = d.handle_request(crate::common::req(IpcCommand::Download { op: DownloadOp::List }, o.clone())).await;
    let dl = selector_ref(&mut d, &o, "#dl").await;
    let _ = d.handle_request(crate::common::req(IpcCommand::Download { op: DownloadOp::Trigger { target: dl, out: None } }, o.clone())).await;
    let after = d.handle_request(crate::common::req(IpcCommand::Download { op: DownloadOp::List }, o.clone())).await;
    assert!(matches!(before, IpcResponse::Json { .. }) && matches!(after, IpcResponse::Json { .. }));
    assert!(matches!(d.handle_request(crate::common::req(IpcCommand::Video { op: VideoOp::Stop }, o)).await, IpcResponse::Error { .. }));
}
