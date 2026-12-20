use crate::common::shared_daemon;
use farsite_proto::{
    ActionOp, EmulateConfig, FindQuery, IpcCommand, IpcRequest, IpcResponse, RequestOptions,
};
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
    let mut state = shared_daemon("tablet-chrome").await;

    for (device, metrics, expected, steps, throttle) in [
        (
            "ipad-pro",
            "window.innerWidth + 'x' + window.innerHeight + '|' + screen.orientation.type + '|' + matchMedia('(orientation: landscape)').matches + '|' + matchMedia('(pointer: coarse)').matches",
            "1366x1024|landscape-primary|true|true",
            5,
            None,
        ),
        (
            "galaxy-tab",
            "window.innerWidth + 'x' + window.innerHeight + '@' + window.devicePixelRatio",
            "1280x800@2",
            4,
            Some("4g".into()),
        ),
    ] {
        let open = state
            .handle_request(req(
                device,
                RequestOptions {
                    device: Some(device.into()),
                    landscape: true,
                    ..Default::default()
                },
                IpcCommand::Open {
                    url: format!("{base}/"),
                    headed: false,
                },
            ))
            .await;
        assert!(matches!(open, IpcResponse::Map(_)), "{device}: {open:?}");

        let IpcResponse::Text { content: info } = state
            .handle_request(req(
                device,
                RequestOptions::default(),
                IpcCommand::Eval {
                    expression: metrics.into(),
                },
            ))
            .await
        else {
            panic!("expected device metrics");
        };
        assert_eq!(info, expected, "{device}");

        let _ = state
            .handle_request(req(
                device,
                RequestOptions::default(),
                IpcCommand::Emulate(EmulateConfig {
                    color_scheme: Some("dark".into()),
                    reduced_motion: Some(true),
                    throttle,
                    ..Default::default()
                }),
            ))
            .await;
        let IpcResponse::Text { content: media } = state.handle_request(req(device, RequestOptions::default(), IpcCommand::Eval {
            expression: "matchMedia('(prefers-color-scheme: dark)').matches + '|' + matchMedia('(prefers-reduced-motion: reduce)').matches".into(),
        })).await else { panic!("expected media preferences"); };
        assert_eq!(media, "true|true", "{device}");

        let IpcResponse::Json { value: f } = state
            .handle_request(req(
                device,
                RequestOptions::default(),
                IpcCommand::Find(FindQuery {
                    query: "swipe card".into(),
                    role: Some("button".into()),
                    limit: 1,
                    ..Default::default()
                }),
            ))
            .await
        else {
            panic!("expected Find");
        };
        let card_ref = f["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
        let _ = state
            .handle_request(req(
                device,
                RequestOptions::default(),
                IpcCommand::Act {
                    target: card_ref,
                    action: ActionOp::Swipe {
                        dx: -120,
                        dy: 0,
                        steps,
                    },
                    adaptive_key: None,
                },
            ))
            .await;
        let IpcResponse::Text { content: log } = state
            .handle_request(req(
                device,
                RequestOptions::default(),
                IpcCommand::Eval {
                    expression: "document.getElementById('log').textContent".into(),
                },
            ))
            .await
        else {
            panic!("expected touch event log");
        };
        let events: Vec<_> = log.split(',').collect();
        assert!(events.len() >= 3, "{device}: {log}");
        assert_eq!(events.first(), Some(&"touchstart:true"));
        assert_eq!(events.last(), Some(&"touchend:true"));
        assert!(
            events[1..events.len() - 1]
                .iter()
                .all(|e| *e == "touchmove:true")
        );
    }
}
