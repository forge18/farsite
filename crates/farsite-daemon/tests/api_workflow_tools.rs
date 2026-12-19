//! API workflow tools: `req` interpolation/assertions, cookie-jar inheritance, redacted `net curl`, and `HttpPolicy`.

mod common;

use common::{isolated_daemon, session_req};
use farsite_proto::{
    DiagnosticCode, EnvOp, HttpPolicy, IpcCommand, IpcResponse, NetOp, RequestOptions,
};
use farsite_testkit::{TestSandbox, parse_http_header};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_api_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else { break };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else { return };
                let raw = String::from_utf8_lossy(&buf[..n]);
                let path = raw.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("/");
                let resp = match path {
                    "/login" => "HTTP/1.1 200 OK\r\nSet-Cookie: sid=live-session-42; Path=/\r\nContent-Type: text/html\r\nContent-Length: 26\r\nConnection: close\r\n\r\n<html><body>ok</body></html>".to_string(),
                    "/api/me" => {
                        let cookie = parse_http_header(&raw, "cookie");
                        let auth = parse_http_header(&raw, "authorization");
                        let body = format!("{{\"ok\":true,\"cookie\":\"{cookie}\",\"auth\":\"{auth}\"}}");
                        format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len())
                    }
                    _ => "HTTP/1.1 404 Not Found\r\nContent-Type: application/json\r\nContent-Length: 14\r\nConnection: close\r\n\r\n{\"ok\":false}".to_string(),
                };
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn req_interpolates_env_inherits_cookies_and_evaluates_assertions() {
    let sb = TestSandbox::new("api-req-assert");
    let base = spawn_api_server().await;
    let mut state = isolated_daemon(&sb);

    assert!(matches!(
        state.handle_request(session_req("api", Default::default(), IpcCommand::Open { url: format!("{base}/login"), headed: false })).await,
        IpcResponse::Map(_)
    ));
    for (k, v) in [("base", base), ("token", "secret-tok-99".into())] {
        let _ = state.handle_request(session_req("api", Default::default(), IpcCommand::Env { op: EnvOp::Set { key: k.into(), value: v } })).await;
    }

    let IpcResponse::Json { value: res } = state
        .handle_request(session_req(
            "api",
            Default::default(),
            IpcCommand::Req {
                method: "GET".into(),
                url: "{{base}}/api/me".into(),
                headers: vec![("Authorization".into(), "Bearer {{token}}".into())],
                data: None,
                assertions: vec![
                    "status=200".into(),
                    "header.content-type~json".into(),
                    "$.ok=true".into(),
                    "$.cookie~sid=live-session-42".into(),
                    "$.auth=Bearer secret-tok-99".into(),
                ],
            },
        ))
        .await
    else {
        panic!("expected Json from req");
    };
    assert_eq!(res["status"], 200);

    let IpcResponse::Error { diagnostic } = state
        .handle_request(session_req(
            "api",
            Default::default(),
            IpcCommand::Req { method: "GET".into(), url: "{{base}}/api/me".into(), headers: vec![], data: None, assertions: vec!["status=201".into()] },
        ))
        .await
    else {
        panic!("expected Error on failed assertion");
    };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
    assert!(diagnostic.message.contains("status=200"));
}

#[tokio::test]
async fn net_curl_redacts_auth_and_req_enforces_http_policy() {
    let sb = TestSandbox::new("api-curl-policy");
    let base = spawn_api_server().await;
    let mut state = isolated_daemon(&sb);

    let IpcResponse::Json { value: res } = state
        .handle_request(session_req(
            "api",
            Default::default(),
            IpcCommand::Req {
                method: "GET".into(),
                url: format!("{base}/api/me"),
                headers: vec![("Authorization".into(), "Bearer secret-tok-99".into())],
                data: None,
                assertions: vec![],
            },
        ))
        .await
    else {
        panic!("expected Json from req");
    };
    let req_id = res["id"].as_u64().unwrap();

    let IpcResponse::Text { content: safe_curl } = state
        .handle_request(session_req("api", Default::default(), IpcCommand::Net { op: NetOp::Curl { request_id: req_id, include_auth: false } }))
        .await
    else {
        panic!("expected Text curl");
    };
    assert!(safe_curl.contains("<REDACTED>") && !safe_curl.contains("secret-tok-99"));

    let IpcResponse::Text { content: raw_curl } = state
        .handle_request(session_req("api", Default::default(), IpcCommand::Net { op: NetOp::Curl { request_id: req_id, include_auth: true } }))
        .await
    else {
        panic!("expected Text curl");
    };
    assert!(raw_curl.contains("secret-tok-99"));

    let IpcResponse::Error { diagnostic } = state
        .handle_request(session_req(
            "api",
            RequestOptions { http_policy: HttpPolicy { read_only_http: true, ..Default::default() }, ..Default::default() },
            IpcCommand::Req { method: "POST".into(), url: format!("{base}/api/me"), headers: vec![], data: Some("{}".into()), assertions: vec![] },
        ))
        .await
    else {
        panic!("expected policy block");
    };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
    assert!(diagnostic.message.contains("read_only_http"));
}
