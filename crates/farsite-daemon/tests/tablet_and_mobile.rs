#[cfg(feature = "live-chrome")]
use farsite_cdp::find_chrome_binary;
use farsite_daemon::{DaemonConfig, DaemonState};
#[cfg(feature = "live-chrome")]
use farsite_proto::EngineKind;
use farsite_proto::{
    ActionOp, EmulateConfig, FindQuery, IpcCommand, IpcRequest, IpcResponse, RequestOptions,
};
#[cfg(feature = "live-chrome")]
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_touch_page() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let html = r#"<!doctype html><html><head><title>Touch &amp; Responsive</title></head><body>
        <main>
            <button id="card" style="width:300px;height:120px;">Swipe Card</button>
            <div id="log"></div>
        </main>
        <script>
            const events = [];
            const card = document.getElementById('card');
            for (const t of ['touchstart', 'touchmove', 'touchend']) {
                card.addEventListener(t, (ev) => {
                    events.push(t + ':' + ev.isTrusted);
                    document.getElementById('log').textContent = events.join(',');
                });
            }
        </script>
    </body></html>"#;

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

fn req(session: &str, opts: RequestOptions, command: IpcCommand) -> IpcRequest {
    IpcRequest {
        options: RequestOptions {
            session: Some(session.into()),
            ..opts
        },
        command,
    }
}

#[tokio::test]
async fn tablet_landscape_dark_mode_and_touch_gestures_work_on_chrome() {
    let base = spawn_touch_page().await;
    let mut state = DaemonState::new(DaemonConfig::default());

    // 1. Chrome: iPad Pro in landscape (1366x1024) + dark mode + reduced motion + tap/swipe
    let open = state
        .handle_request(req(
            "ipad-chrome",
            RequestOptions {
                device: Some("ipad-pro".into()),
                landscape: true,
                ..Default::default()
            },
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    let IpcResponse::Text { content: info } = state
        .handle_request(req(
            "ipad-chrome",
            RequestOptions::default(),
            IpcCommand::Eval {
                expression: "window.innerWidth + 'x' + window.innerHeight + '|' + screen.orientation.type + '|' + matchMedia('(orientation: landscape)').matches + '|' + matchMedia('(pointer: coarse)').matches".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(info, "1366x1024|landscape-primary|true|true");

    let _ = state
        .handle_request(req(
            "ipad-chrome",
            RequestOptions::default(),
            IpcCommand::Emulate(EmulateConfig {
                color_scheme: Some("dark".into()),
                reduced_motion: Some(true),
                ..Default::default()
            }),
        ))
        .await;
    let IpcResponse::Text { content: media } = state
        .handle_request(req(
            "ipad-chrome",
            RequestOptions::default(),
            IpcCommand::Eval {
                expression: "matchMedia('(prefers-color-scheme: dark)').matches + '|' + matchMedia('(prefers-reduced-motion: reduce)').matches".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(media, "true|true");

    let IpcResponse::Json { value: f } = state
        .handle_request(req(
            "ipad-chrome",
            RequestOptions::default(),
            IpcCommand::Find(FindQuery {
                query: "swipe card".into(),
                role: Some("button".into()),
                region: None,
                limit: 1, ..FindQuery::default() }),
        ))
        .await
    else {
        panic!("expected Find");
    };
    let card_ref = f["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    let _ = state
        .handle_request(req(
            "ipad-chrome",
            RequestOptions::default(),
            IpcCommand::Act {
                target: card_ref,
                action: ActionOp::Swipe {
                    dx: -120,
                    dy: 0,
                    steps: 5,
                },
                adaptive_key: None,
            },
        ))
        .await;

    let IpcResponse::Text { content: log } = state
        .handle_request(req(
            "ipad-chrome",
            RequestOptions::default(),
            IpcCommand::Eval {
                expression: "document.getElementById('log').textContent".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    let events: Vec<_> = log.split(',').collect();
    assert_eq!(events.first(), Some(&"touchstart:true"));
    assert_eq!(events.last(), Some(&"touchend:true"));
    assert!(events[1..events.len()-1].iter().all(|e| *e == "touchmove:true"));
    assert!(events.len() >= 3);
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn tablet_landscape_dark_mode_and_touch_gestures_work_on_live_chrome() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome enabled but no Chrome binary found"
    );
    let sandbox = TestSandbox::new("tablet-chrome");
    let base = spawn_touch_page().await;
    let mut state = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    });

    let chrome_opts = RequestOptions {
        engine: EngineKind::Chrome,
        device: Some("galaxy-tab".into()),
        landscape: true,
        ..Default::default()
    };
    let open_c = state
        .handle_request(req(
            "tab-chrome",
            chrome_opts.clone(),
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
        ))
        .await;
    assert!(matches!(open_c, IpcResponse::Map(_)));

    let IpcResponse::Text { content: c_vp } = state
        .handle_request(req(
            "tab-chrome",
            chrome_opts.clone(),
            IpcCommand::Eval {
                expression: "window.innerWidth + 'x' + window.innerHeight + '@' + window.devicePixelRatio".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(c_vp, "1280x800@2");

    let _ = state
        .handle_request(req(
            "tab-chrome",
            chrome_opts.clone(),
            IpcCommand::Emulate(EmulateConfig {
                color_scheme: Some("dark".into()),
                reduced_motion: Some(true),
                throttle: Some("4g".into()),
                ..Default::default()
            }),
        ))
        .await;
    let IpcResponse::Text { content: c_media } = state
        .handle_request(req(
            "tab-chrome",
            chrome_opts.clone(),
            IpcCommand::Eval {
                expression: "matchMedia('(prefers-color-scheme: dark)').matches + '|' + matchMedia('(prefers-reduced-motion: reduce)').matches".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(c_media, "true|true");

    let IpcResponse::Json { value: fc } = state
        .handle_request(req(
            "tab-chrome",
            chrome_opts.clone(),
            IpcCommand::Find(FindQuery {
                query: "swipe card".into(),
                role: Some("button".into()),
                region: None,
                limit: 1, ..FindQuery::default() }),
        ))
        .await
    else {
        panic!("expected Find");
    };
    let c_card = fc["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    let _ = state
        .handle_request(req(
            "tab-chrome",
            chrome_opts.clone(),
            IpcCommand::Act {
                target: c_card,
                action: ActionOp::Swipe {
                    dx: -120,
                    dy: 0,
                    steps: 4,
                },
                adaptive_key: None,
            },
        ))
        .await;

    let IpcResponse::Text { content: c_log } = state
        .handle_request(req(
            "tab-chrome",
            chrome_opts,
            IpcCommand::Eval {
                expression: "document.getElementById('log').textContent".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert!(
        c_log.contains("touchstart:true")
            && c_log.contains("touchmove:true")
            && c_log.contains("touchend:true"),
        "unexpected Chrome touch log: {c_log}"
    );
    state.shutdown().await;
}
