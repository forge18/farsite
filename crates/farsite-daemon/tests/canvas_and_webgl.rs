#[cfg(feature = "live-chrome")]
use farsite_cdp::find_chrome_binary;
use farsite_daemon::{DaemonConfig, DaemonState};
use farsite_paint::decode_image_to_frame;
#[cfg(feature = "live-chrome")]
use farsite_proto::EngineKind;
use farsite_proto::{
    IpcCommand, IpcRequest, IpcResponse, RequestOptions, ShotFormat, ShotOptions,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_canvas_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let html = match path {
                    "/webgl" => r#"<!doctype html><html><head><title>WebGL Scene</title></head><body>
                        <main><canvas id="gl" width="200" height="120"></canvas><div id="gl-out">none</div></main>
                        <script>
                            const c = document.getElementById('gl');
                            const gl = c.getContext('webgl2') || c.getContext('webgl');
                            if (gl) {
                                gl.clearColor(0.0, 1.0, 0.0, 1.0);
                                gl.clear(gl.COLOR_BUFFER_BIT);
                                document.getElementById('gl-out').textContent = 'webgl:' + gl.getParameter(gl.VERSION);
                            }
                        </script>
                    </body></html>"#,
                    _ => r#"<!doctype html><html><head><title>Canvas 2D</title><style>
                        body { margin: 0; }
                        canvas { display: block; width: 200px; height: 120px; }
                    </style></head><body>
                        <main><canvas id="c" width="200" height="120"></canvas></main>
                        <script>
                            const c = document.getElementById('c');
                            const ctx = c.getContext('2d');
                            ctx.fillStyle = '#ff0000';
                            ctx.fillRect(0, 0, 200, 120);
                            ctx.fillStyle = '#0000ff';
                            ctx.beginPath();
                            ctx.arc(100, 60, 25, 0, Math.PI * 2);
                            ctx.fill();
                        </script>
                    </body></html>"#,
                };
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
async fn native_canvas_2d_renders_pixels_and_composites_screenshot() {
    let sandbox = TestSandbox::new("canvas-2d");
    let base = spawn_canvas_server().await;
    let mut state = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    });

    // 1. Native Canvas 2D: renders shapes in QuickJS, getImageData + toDataURL + composited screenshot!
    let open = state
        .handle_request(req(
            "c2d",
            RequestOptions::default(),
            IpcCommand::Open {
                url: format!("{base}/2d"),
                headed: false,
            },
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    let IpcResponse::Text { content: px } = state
        .handle_request(req(
            "c2d",
            RequestOptions::default(),
            IpcCommand::Eval {
                expression: "(function(){ const ctx = document.getElementById('c').getContext('2d'); const r = ctx.getImageData(10, 10, 1, 1).data; const b = ctx.getImageData(100, 60, 1, 1).data; return r[0]+','+r[1]+','+r[2]+'|'+b[0]+','+b[1]+','+b[2]+'|'+document.getElementById('c').toDataURL().slice(0,22); })()".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(px, "255,0,0|0,0,255|data:image/png;base64,");

    // Verify native `shot` composites the red/blue Canvas 2D pixels onto the screenshot!
    let shot_file = sandbox.file("c2d.png");
    let _ = state
        .handle_request(req(
            "c2d",
            RequestOptions::default(),
            IpcCommand::Shot(ShotOptions {
                out: Some(shot_file.display().to_string()),
                format: ShotFormat::Png,
                ..Default::default()
            }),
        ))
        .await;
    let decoded = decode_image_to_frame(&std::fs::read(&shot_file).unwrap()).unwrap();
    // Pixel (10, 10) inside the canvas is pure red (255, 0, 0), and (100, 60) is pure blue (0, 0, 255)!
    let idx_red = (10 * decoded.width as usize + 10) * 4;
    assert_eq!(decoded.rgba[idx_red], 255);
    assert_eq!(decoded.rgba[idx_red + 2], 0);
    let idx_blue = (60 * decoded.width as usize + 100) * 4;
    assert_eq!(decoded.rgba[idx_blue], 0);
    assert_eq!(decoded.rgba[idx_blue + 2], 255);
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn auto_engine_escalates_webgl_to_live_chrome() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome enabled but no Chrome binary found"
    );
    let sandbox = TestSandbox::new("canvas-webgl");
    let base = spawn_canvas_server().await;
    let mut state = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    });

    let open_gl = state
        .handle_request(req(
            "gl-auto",
            RequestOptions {
                engine: EngineKind::Auto,
                ..Default::default()
            },
            IpcCommand::Open {
                url: format!("{base}/webgl"),
                headed: false,
            },
        ))
        .await;
    assert!(matches!(open_gl, IpcResponse::Map(_)));

    let IpcResponse::Json { value: perf } = state
        .handle_request(req("gl-auto", RequestOptions::default(), IpcCommand::Perf))
        .await
    else {
        panic!("expected Perf Json");
    };
    assert_eq!(perf["engine"], "chrome");

    let IpcResponse::Text { content: gl_out } = state
        .handle_request(req(
            "gl-auto",
            RequestOptions::default(),
            IpcCommand::Eval {
                expression: "document.getElementById('gl-out').textContent".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert!(
        gl_out.starts_with("webgl:WebGL"),
        "expected real WebGL context in escalated Chrome, got: {gl_out}"
    );
    state.shutdown().await;
}
