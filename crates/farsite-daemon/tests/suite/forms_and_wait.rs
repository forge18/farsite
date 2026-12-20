//! Phase 9 shard 1: hover/dblclick/rightclick/check/drag-to/focus/tab/blur inputs + racing `wait --any`.


use crate::common::{eval_text, find_first_ref, shared_daemon, req};
use farsite_proto::{ActionOp, DiagnosticCode, IpcCommand, IpcResponse, RequestOptions, WaitSpec};
use farsite_proto::RegionKind;
use farsite_testkit::{TestSandbox, start_html_server};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const INPUTS_HTML: &str = r#"<!doctype html>
<html>
<head><title>Phase 9 Inputs</title></head>
<body>
  <main>
    <button id="menu-trigger">Actions Menu</button>
    <div id="menu-host"></div>
    <button id="dbl-btn">Rename Row</button>
    <button id="ctx-btn">Context Target</button>
    <input id="agree" type="checkbox" aria-label="Accept Terms" />
    <input id="first-input" type="text" placeholder="First Field" value="" />
    <input id="second-input" type="text" placeholder="Second Field" value="" />
    <button id="drag-src" draggable="true">Card Alpha</button>
    <button id="drag-dst">Done Column</button>
    <button id="trigger-err">Break Async</button>
    <div id="status">idle</div>
  </main>
  <script>
    const host = document.getElementById('menu-host');
    const addBtn = (text, id) => {
      const b = document.createElement('button');
      if (id) b.id = id;
      b.textContent = text;
      host.appendChild(b);
    };
    document.getElementById('menu-trigger').addEventListener('mouseenter', () => {
      if (!host.querySelector('#revealed-item')) addBtn('Export Archive', 'revealed-item');
    });
    document.getElementById('dbl-btn').addEventListener('dblclick', () => addBtn('Saved Rename'));
    document.getElementById('ctx-btn').addEventListener('contextmenu', (e) => {
      e.preventDefault();
      addBtn('Copy Link');
    });
    document.getElementById('drag-src').addEventListener('dragstart', e => e.dataTransfer.setData('text/plain', 'Card Alpha'));
    document.getElementById('drag-dst').addEventListener('dragover', e => e.preventDefault());
    document.getElementById('drag-dst').addEventListener('drop', e => { e.preventDefault(); addBtn('Card Alpha In Done'); });
    document.getElementById('trigger-err').addEventListener('click', () => {
      fetch('/fail-api');
      setTimeout(() => { throw new Error('checkout failed'); }, 5);
    });
  </script>
</body>
</html>"#;

async fn start_inputs_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]);
                let path = raw
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, ctype, body) = if path == "/fail-api" {
                    ("500 Internal Server Error", "text/plain", "backend boom")
                } else {
                    ("200 OK", "text/html; charset=utf-8", INPUTS_HTML)
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn chrome_hover_dblclick_rightclick_check_and_drag_to() {
    let base = start_inputs_server().await;
    let mut daemon = shared_daemon("phase9_pointer_inputs").await;
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone()))
        .await;

    for (query, action, expected) in [
        ("Actions Menu", ActionOp::Hover, "Export Archive"),
        ("Rename Row", ActionOp::DoubleClick, "Saved Rename"),
        ("Context Target", ActionOp::RightClick, "Copy Link"),
    ] {
        let target = find_first_ref(&mut daemon, &opts, query).await;
        let IpcResponse::Diff { diff, .. } = daemon
            .handle_request(req(IpcCommand::Act { target, action, adaptive_key: None, }, opts.clone()))
            .await
        else {
            panic!("expected Diff for {query}");
        };
        assert!(diff.added.iter().any(|n| n.name.as_deref() == Some(expected)));
    }

    let agree1 = find_first_ref(&mut daemon, &opts, "Accept Terms").await;
    let _ = daemon
        .handle_request(req(IpcCommand::Act { target: agree1, action: ActionOp::Check, adaptive_key: None, }, opts.clone()))
        .await;
    let agree2 = find_first_ref(&mut daemon, &opts, "Accept Terms").await;
    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(IpcCommand::Act { target: agree2, action: ActionOp::Check, adaptive_key: None, }, opts.clone()))
        .await
    else {
        panic!("expected Diff from idempotent Check");
    };
    assert!(diff.updated.is_empty(), "idempotent check must not re-fire change");

    let src = find_first_ref(&mut daemon, &opts, "Card Alpha").await;
    let dst = find_first_ref(&mut daemon, &opts, "Done Column").await;
    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(
            IpcCommand::Act { target: src, action: ActionOp::DragTo { target: dst }, adaptive_key: None, },
            opts.clone(),
        ))
        .await
    else {
        panic!("expected Diff from DragTo");
    };
    assert!(diff.added.iter().any(|n| n.name.as_deref() == Some("Card Alpha In Done")));
}

#[tokio::test]
async fn chrome_focus_tab_and_blur_track_focused_node() {
    let base = start_inputs_server().await;
    let mut daemon = shared_daemon("phase9_focus_inputs").await;
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone()))
        .await;

    let first = find_first_ref(&mut daemon, &opts, "First Field").await;
    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(IpcCommand::Act { target: first, action: ActionOp::Focus, adaptive_key: None, }, opts.clone()))
        .await
    else {
        panic!("expected Diff from Focus");
    };
    assert_eq!(diff.focused.as_ref().and_then(|f| f.name.as_deref()), Some("First Field"));

    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(IpcCommand::Press { key: "Tab".into() }, opts.clone()))
        .await
    else {
        panic!("expected Diff from Tab");
    };
    assert_eq!(diff.focused.as_ref().and_then(|f| f.name.as_deref()), Some("Second Field"));

    let second = find_first_ref(&mut daemon, &opts, "Second Field").await;
    let IpcResponse::Diff { diff, .. } = daemon
        .handle_request(req(IpcCommand::Act { target: second, action: ActionOp::Blur, adaptive_key: None, }, opts.clone()))
        .await
    else {
        panic!("expected Diff from Blur");
    };
    assert!(diff.focused.is_none());
}

#[tokio::test]
async fn chrome_wait_any_races_and_diagnoses_timeout() {
    let base = start_inputs_server().await;
    let mut daemon = shared_daemon("phase9_wait").await;
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(req(IpcCommand::Open { url: base, headed: false }, opts.clone()))
        .await;

    let IpcResponse::Json { value } = daemon
        .handle_request(req(
            IpcCommand::Wait(WaitSpec {
                text: Some("Actions Menu".into()),
                url: Some("**/never-matches/**".into()),
                any: true,
                timeout_ms: 1000,
                ..WaitSpec::default()
            }),
            opts.clone(),
        ))
        .await
    else {
        panic!("expected satisfied Wait response");
    };
    assert_eq!(value["satisfied"], true);
    assert_eq!(value["matched_by"][0], "text:Actions Menu");

    let err_ref = find_first_ref(&mut daemon, &opts, "Break Async").await;
    let _ = daemon
        .handle_request(req(IpcCommand::Act { target: err_ref, action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None, }, opts.clone()))
        .await;

    let IpcResponse::Error { diagnostic } = daemon
        .handle_request(req(
            IpcCommand::Wait(WaitSpec {
                text: Some("Will Never Appear".into()),
                timeout_ms: 40,
                ..WaitSpec::default()
            }),
            opts,
        ))
        .await
    else {
        panic!("expected SettleTimeout diagnostic");
    };
    assert_eq!(diagnostic.code, DiagnosticCode::SettleTimeout);
    assert!(diagnostic.message.contains("last_failed_http="), "{}", diagnostic.message);
    assert!(diagnostic.message.contains("500"), "{}", diagnostic.message);
    assert!(diagnostic.message.contains("checkout failed"), "{}", diagnostic.message);
}

#[tokio::test]
async fn chrome_wait_region_changed_settles_after_last_update() {
    let _sandbox = TestSandbox::new("changed-wait");
    let mut daemon = shared_daemon("changed-wait").await;
    let url = start_html_server(r#"<main><button id="status">Initial</button></main>
      <script>window.startChanges=()=>{const statusNode=document.getElementById('status');
      setTimeout(()=>statusNode.textContent='first update',100);
      setTimeout(()=>statusNode.textContent='settled update',180);};</script>"#).await;
    let opts = RequestOptions::default();
    let IpcResponse::Map(map) = daemon.handle_request(req(IpcCommand::Open { url, headed: false }, opts.clone())).await else { panic!("expected map"); };
    let region = map.regions.iter().find(|entry| entry.kind == RegionKind::Main).unwrap().id;
    eval_text(&mut daemon, &opts, "window.startChanges()").await;
    let response = daemon.handle_request(req(IpcCommand::Wait(WaitSpec {
        region: Some(region), changed: true, settle_ms: 200, timeout_ms: 3000, ..WaitSpec::default()
    }), opts)).await;
    let IpcResponse::Json { value } = response else { panic!("expected settled wait: {response:?}"); };
    assert_eq!(value["satisfied"], true);
    assert!(value["changed_at_ms"].is_number());
    assert!(value["diff"]["updated"].as_array().unwrap().iter().any(|node| node["name"] == "settled update"), "{value}");
}
