
use crate::common::{shared_daemon, SessionGuard};
use farsite_proto::{
    IpcCommand, IpcRequest, IpcResponse, NetOp, RequestOptions, SwOp, WsOp,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn start_enterprise_server() -> String {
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
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let has_basic = req.lines().any(|l| {
                    l.to_ascii_lowercase()
                        .starts_with("authorization: basic ")
                });

                let (status, ctype, body) = if path == "/protected" {
                    if has_basic {
                        ("200 OK", "application/json", r#"{"auth":"ok"}"#)
                    } else {
                        ("401 Unauthorized", "text/plain", "denied")
                    }
                } else if path == "/sw.js" {
                    ("200 OK", "application/javascript", "self.addEventListener('install', () => self.skipWaiting());")
                } else {
                    ("200 OK", "text/html; charset=utf-8", WS_SW_HTML)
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

const WS_SW_HTML: &str = r#"<!doctype html>
<html>
<head><title>WS & Enterprise Lab</title></head>
<body>
  <main><div id="ws-log">empty</div></main>
  <script>
    window.__wsEvents = [];
    window.connectStream = function () {
      const ws = new WebSocket('wss://stream.test/orders');
      ws.addEventListener('message', (ev) => {
        window.__wsEvents.push(ev.data);
        document.getElementById('ws-log').textContent = ev.data;
      });
      window.__ws = ws;
    };
  </script>
</body>
</html>"#;

async fn ready_ws_session() -> SessionGuard {
    let base = start_enterprise_server().await;
    let mut daemon = shared_daemon("phase10_ws_chrome").await;
    let opts = RequestOptions::default();

    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Open {
                url: base,
                headed: false,
            },
            options: opts.clone(),
        })
        .await;

    // Register a mock message for wss://stream.test/*, then open the socket.
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Ws {
                op: WsOp::Mock {
                    url_pattern: "wss://stream.test/*".into(),
                    message: r#"{"type":"ping"}"#.into(),
                },
            },
            options: opts.clone(),
        })
        .await;
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "window.connectStream()".into(),
            },
            options: opts.clone(),
        })
        .await;

    // Push a heartbeat + a real JSON-RPC order event.
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Ws {
                op: WsOp::Send {
                    id: None,
                    message: "pong".into(),
                },
            },
            options: opts.clone(),
        })
        .await;
    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Ws {
                op: WsOp::Send {
                    id: None,
                    message: r#"{"jsonrpc":"2.0","method":"order_ready","id":9}"#.into(),
                },
            },
            options: opts.clone(),
        })
        .await;

    daemon
}

#[tokio::test]
async fn chrome_ws_messages_coalesce_heartbeats_and_decode_json_rpc() {
    let mut daemon = ready_ws_session().await;
    let opts = RequestOptions::default();
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Ws {
                op: WsOp::Messages {
                    id: None,
                    include_heartbeats: false,
                    limit: 20,
                },
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Json from ws messages");
    };
    assert_eq!(value["heartbeats_coalesced"], 2);
    assert_eq!(value["messages"].as_array().unwrap().len(), 1);
    assert_eq!(value["messages"][0]["decoded"]["method"], "order_ready");
}

#[tokio::test]
async fn chrome_ws_wait_matches_existing_and_mocked_messages() {
    let mut daemon = ready_ws_session().await;
    let opts = RequestOptions::default();
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Ws {
                op: WsOp::Wait {
                    pattern: "order_ready".into(),
                    timeout_ms: 1000,
                },
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Json from ws wait");
    };
    assert_eq!(value["matched"], true);
    assert_eq!(value["message"]["decoded"]["id"], 9);

    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Ws {
                op: WsOp::Mock {
                    url_pattern: "wss://stream.test/*".into(),
                    message: r#"{"event":"shipped","order":42}"#.into(),
                },
            },
            options: opts.clone(),
        })
        .await;
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Ws {
                op: WsOp::Wait {
                    pattern: "shipped".into(),
                    timeout_ms: 2000,
                },
            },
            options: opts,
        })
        .await
    else {
        panic!("expected mocked order event");
    };
    assert_eq!(value["matched"], true);
    assert_eq!(value["message"]["decoded"]["order"], 42);
}

async fn open_enterprise_auth_session() -> (TestSandbox, String, SessionGuard, RequestOptions) {
    let sb = TestSandbox::new("phase10_enterprise_chrome");
    let base = start_enterprise_server().await;
    let mut daemon = shared_daemon("phase10_enterprise_chrome").await;

    // Preload `--state <auth.json>` on open + configure `--http-auth`.
    let state_file = sb.path().join("auth_state.json");
    std::fs::write(
        &state_file,
        r#"{"local_storage":{"auth_user":"alice"},"session_storage":{"tab_token":"t99"}}"#,
    )
    .unwrap();
    let opts = RequestOptions {
        session: Some("ent".into()),
        http_auth: Some("alice:topsecretpw".into()),
        state_path: Some(state_file.to_string_lossy().into_owned()),
        ..RequestOptions::default()
    };

    let _ = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Open {
                url: base.clone(),
                headed: false,
            },
            options: opts.clone(),
        })
        .await;
    (sb, base, daemon, opts)
}

#[tokio::test]
async fn chrome_enterprise_state_preloads_local_storage() {
    let (_sb, _base, mut daemon, opts) = open_enterprise_auth_session().await;
    let IpcResponse::Text { content } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "localStorage.getItem('auth_user')".into(),
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected Eval text");
    };
    assert_eq!(content, "alice");
}

#[tokio::test]
async fn chrome_enterprise_http_auth_is_redacted_from_curl() {
    let (_sb, base, mut daemon, opts) = open_enterprise_auth_session().await;
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Req {
                method: "GET".into(),
                url: format!("{base}/protected"),
                headers: Vec::new(),
                data: None,
                assertions: Vec::new(),
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected protected Req json");
    };
    assert_eq!(value["status"], 200);
    let req_id = value["id"].as_u64().unwrap();

    let IpcResponse::Text { content: curl_cmd } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Net {
                op: NetOp::Curl {
                    request_id: req_id,
                    include_auth: true,
                },
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected curl text");
    };
    assert!(!curl_cmd.contains("topsecretpw"));
    assert!(!curl_cmd.contains("YWxpY2U6dG9wc2VjcmV0cHc="));
}

#[tokio::test]
async fn chrome_service_worker_register_list_block_and_clear() {
    let base = start_enterprise_server().await;
    let mut daemon = shared_daemon("phase10_sw").await;
    let opts = RequestOptions { grant_permissions: vec!["geolocation".into()], ..Default::default() };
    let open = daemon.handle_request(IpcRequest {
        command: IpcCommand::Open { url: base, headed: false },
        options: opts.clone(),
    }).await;
    assert!(matches!(open, IpcResponse::Map(_)));
    // Service worker register -> list -> clear -> block.
    let registration = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Eval {
                expression: "navigator.serviceWorker.register('/sw.js').then(r => r.scope)".into(),
            },
            options: opts.clone(),
        })
        .await;
    assert!(matches!(registration, IpcResponse::Text { .. }), "{registration:?}");
    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Sw { op: SwOp::List },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected sw list");
    };
    assert_eq!(value["registrations"].as_array().unwrap().len(), 1);

    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Sw {
                op: SwOp::Block { enabled: true },
            },
            options: opts.clone(),
        })
        .await
    else {
        panic!("expected sw block");
    };
    assert_eq!(value["blocked"], true);

    let IpcResponse::Json { value } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Sw { op: SwOp::Clear },
            options: opts,
        })
        .await
    else {
        panic!("expected sw clear");
    };
    assert_eq!(value["cleared"], 1);
}
