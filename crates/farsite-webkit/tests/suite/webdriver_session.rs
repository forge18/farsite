//! End-to-end W3C WebDriver protocol tests for `farsite-webkit::WebKitTab`
//! using an in-process mock W3C WebDriver HTTP server (zero external browser required).

use base64::Engine as _;
use farsite_net::MockRule;
use farsite_proto::{ActionOp, EmulateConfig, HttpPolicy, MouseOp, PdfOptions};
use farsite_semantic::SemanticOptions;
use farsite_webkit::{WebDriverClient, WebKitTab};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

#[derive(Default)]
struct MockWdState {
    url: String,
    cookies: BTreeMap<String, String>,
    actions_log: Vec<Value>,
    pdf_requests: Vec<Value>,
    closed_sessions: Vec<String>,
}

async fn start_mock_webdriver() -> (String, Arc<Mutex<MockWdState>>) {
    let state = Arc::new(Mutex::new(MockWdState::default()));
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    let st = Arc::clone(&state);

    // 1x1 valid PNG encoded as base64 for `/screenshot`.
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, 2, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        let mut w = enc.write_header().expect("hdr");
        w.write_image_data(&[255u8; 16]).expect("data");
    }
    let png_b64 = base64::engine::general_purpose::STANDARD.encode(&png_bytes);
    let pdf_b64 = base64::engine::general_purpose::STANDARD.encode(b"%PDF-1.4\n%%EOF\n");

    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let st_c = Arc::clone(&st);
            let png_b64_c = png_b64.clone();
            let pdf_b64_c = pdf_b64.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(&mut sock);
                let mut first = String::new();
                if reader.read_line(&mut first).await.unwrap_or(0) == 0 {
                    return;
                }
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    if reader.read_line(&mut header).await.unwrap_or(0) == 0 {
                        return;
                    }
                    if header == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = header.split_once(':')
                        && key.eq_ignore_ascii_case("content-length")
                    {
                        length = value.trim().parse().unwrap();
                    }
                }
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).await.unwrap();
                let mut parts = first.split_whitespace();
                let method = parts.next().unwrap_or("GET");
                let path = parts.next().unwrap_or("/");
                let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));

                if path == "/session/wk-sess-1/malformed" {
                    let response =
                        "HTTP/1.1 200 OK\r\nContent-Length: 8\r\nConnection: close\r\n\r\nnot-json";
                    sock.write_all(response.as_bytes()).await.unwrap();
                    return;
                }
                let resp_val: Value = match (method, path) {
                    ("GET", "/status") => json!({ "ready": true }),
                    ("POST", "/session") => json!({ "sessionId": "wk-sess-1", "capabilities": {} }),
                    ("DELETE", p) if p.starts_with("/session/") && !p[9..].contains('/') => {
                        st_c.lock()
                            .unwrap()
                            .closed_sessions
                            .push(p[9..].to_string());
                        json!(null)
                    }
                    ("POST", "/session/wk-sess-1/url") => {
                        st_c.lock().unwrap().url = body["url"].as_str().unwrap_or("").to_string();
                        json!(null)
                    }
                    ("POST", "/session/wk-sess-1/window/rect") => {
                        json!({ "width": 1280, "height": 720 })
                    }
                    ("POST", "/session/wk-sess-1/actions") => {
                        st_c.lock().unwrap().actions_log.push(body);
                        json!(null)
                    }
                    ("GET", "/session/wk-sess-1/screenshot") => json!(png_b64_c),
                    ("POST", "/session/wk-sess-1/print") => {
                        st_c.lock().unwrap().pdf_requests.push(body);
                        json!(pdf_b64_c)
                    }
                    ("POST", "/session/wk-sess-1/cookie") => {
                        let name = body["cookie"]["name"].as_str().unwrap_or("").to_string();
                        let val = body["cookie"]["value"].as_str().unwrap_or("").to_string();
                        st_c.lock().unwrap().cookies.insert(name, val);
                        json!(null)
                    }
                    ("GET", "/session/wk-sess-1/cookie") => {
                        let arr: Vec<Value> = st_c
                            .lock()
                            .unwrap()
                            .cookies
                            .iter()
                            .map(|(k, v)| json!({ "name": k, "value": v }))
                            .collect();
                        json!(arr)
                    }
                    ("DELETE", p) if p.starts_with("/session/wk-sess-1/cookie/") => {
                        let name = &p["/session/wk-sess-1/cookie/".len()..];
                        st_c.lock().unwrap().cookies.remove(name);
                        json!(null)
                    }
                    ("DELETE", "/session/wk-sess-1/cookie") => {
                        st_c.lock().unwrap().cookies.clear();
                        json!(null)
                    }
                    ("POST", "/session/wk-sess-1/execute/sync") => {
                        let script = body["script"].as_str().unwrap_or("");
                        let cur_url = st_c.lock().unwrap().url.clone();
                        if script.contains("__farsiteCollectSnapshot(")
                            && script.starts_with("return ")
                        {
                            json!(serde_json::to_string(&json!({
                                "url": cur_url,
                                "title": "WebKit Test",
                                "viewport": [1280, 720],
                                "nodes": [{
                                    "id": 10,
                                    "parent_id": null,
                                    "frame_id": 0,
                                    "tag": "button",
                                    "role": "button",
                                    "name": "Submit Order",
                                    "value": null,
                                    "attrs": [["data-testid", "submit-btn"]],
                                    "text": "Submit Order",
                                    "states": [],
                                    "rect": { "x": 20.0, "y": 40.0, "width": 120.0, "height": 36.0 },
                                    "occluded_by": null,
                                    "listeners": ["click"],
                                    "opacity": 1.0,
                                    "offscreen": false,
                                    "untrusted_content": false
                                }],
                                "dirty_ids": [],
                                "removed_refs": [],
                                "iframe_rects": []
                            })).unwrap())
                        } else {
                            json!("ok")
                        }
                    }
                    ("POST", "/session/wk-sess-1/execute/async") => {
                        let script = body["script"].as_str().unwrap_or("");
                        if script.contains("Promise.reject") {
                            let payload = json!({"value":{"ok":false,"message":"Error: rejected"}})
                                .to_string();
                            let response = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
                                payload.len()
                            );
                            sock.write_all(response.as_bytes()).await.unwrap();
                            return;
                        }
                        let value = if script.contains("__farsitePrepareAction(") {
                            json!({"ok":true,"x":80,"y":58,"left":20,"top":40}).to_string()
                        } else if script.contains("document.readyState") {
                            "true".to_string()
                        } else if script.contains("document.styleSheets") {
                            r#"{"engine":"webkit","js_files":1,"js_used_bytes":42,"js_total_bytes":42,"js_pct":100.0,"css_rules_used":2,"css_rules_total":4,"css_pct":50.0}"#.into()
                        } else if script.contains("__farsiteWkNet") {
                            json!([
                                {"id":1,"method":"GET","url":"https://wk.test/api","status":200,"mime_type":"application/json","request_headers":[],"response_headers":[],"failed":false,"body":"{\"ok\":true}"},
                                {"id":2,"method":"GET","url":"https://wk.test/api","status":200,"mime_type":"text/plain","request_headers":[],"response_headers":[],"failed":false,"body":"partial","truncated":true},
                                {"id":3,"method":"GET","url":"https://wk.test/api","status":200,"mime_type":"text/plain","request_headers":[],"response_headers":[],"failed":false}
                            ]).to_string()
                        } else {
                            "ok".into()
                        };
                        json!({"ok":true,"value":value})
                    }
                    _ => json!(null),
                };

                let payload = json!({ "value": resp_val }).to_string();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    payload.len(),
                    payload
                );
                let _ = sock.write_all(resp.as_bytes()).await;
            });
        }
    });

    (format!("http://127.0.0.1:{port}"), state)
}

async fn open_mock_tab() -> (WebKitTab, Arc<Mutex<MockWdState>>) {
    let (base_url, state) = start_mock_webdriver().await;
    let client = WebDriverClient::new(&base_url).expect("client");

    let tab = WebKitTab::open_with_options(
        client.clone(),
        1,
        "https://wk.test/home",
        (1280, 720),
        false,
        false,
        None,
        HttpPolicy::default(),
        vec![MockRule::new(
            "*/api/mock",
            200,
            "application/json",
            b"{\"m\":1}".to_vec(),
        )],
        None,
        &["window.__wkInit = true;".into()],
        &[],
    )
    .await
    .expect("open webkit tab");

    (tab, state)
}

#[tokio::test]
async fn webkit_tab_drives_actions_and_routes() {
    let (mut tab, state) = open_mock_tab().await;
    assert_eq!(tab.url(), "https://wk.test/home");
    assert_eq!(tab.snapshot().title, "WebKit Test");
    assert_eq!(tab.list_mocks().len(), 1);
    assert_eq!(tab.unroute(Some("*/api/mock")).await, 1);
    assert!(tab.list_mocks().is_empty());

    // Actions & ref-less mouse + keyboard
    let target = tab.snapshot().node_ref(10);
    let _diff = tab
        .act(
            target,
            &ActionOp::Click {
                modifiers: Vec::new(),
                force: false,
                trial: false,
                button: None,
                click_count: None,
            },
            Duration::from_secs(1),
            SemanticOptions::default(),
        )
        .await
        .expect("click");
    tab.mouse(&MouseOp::Move { x: 50.0, y: 60.0 })
        .await
        .expect("mouse move");
    tab.type_focused("hello").await.expect("type focused");
    assert!(state.lock().unwrap().actions_log.len() >= 3);

    tab.close().await;
    assert_eq!(state.lock().unwrap().closed_sessions, vec!["wk-sess-1"]);
}

#[tokio::test]
async fn webkit_tab_manages_cookies() {
    let (tab, _) = open_mock_tab().await;
    // Cookie CRUD including single-key delete
    tab.set_cookie("sid", "abc").await.expect("set cookie");
    tab.set_cookie("keep", "1").await.expect("set keep");
    assert_eq!(tab.get_cookies().await.expect("cookies").len(), 2);
    tab.delete_cookie("sid").await.expect("delete cookie");
    let remaining = tab.get_cookies().await.expect("remaining");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0]["name"], "keep");

    tab.close().await;
}

#[tokio::test]
async fn webkit_tab_exports_screenshot_pdf_network_and_coverage() {
    let (mut tab, state) = open_mock_tab().await;
    // Screenshot, PDF options, net body, emulate, coverage, and clean close
    let frame = tab.capture_frame().await.expect("screenshot");
    assert_eq!((frame.width, frame.height), (2, 2));

    let mut pdf_opts = PdfOptions::from_path("out.pdf");
    pdf_opts.format = Some("A4".into());
    pdf_opts.landscape = true;
    let pdf = tab.print_pdf_with_options(&pdf_opts).await.expect("pdf");
    assert!(pdf.starts_with(b"%PDF-1.4"));
    assert_eq!(
        state.lock().unwrap().pdf_requests[0]["orientation"],
        "landscape"
    );

    let body = tab.get_response_body(1).await.expect("net body");
    assert!(body.contains("\"ok\":true"));

    tab.emulate(&EmulateConfig {
        media: Some("print".into()),
        cpu_throttle: Some(4.0),
        clear_permissions: true,
        ..EmulateConfig::default()
    })
    .await
    .expect("emulate");

    let cov = tab.coverage_stop().await.expect("coverage");
    assert_eq!(cov["engine"], "webkit");
    assert_eq!(cov["css_pct"], 50.0);

    tab.close().await;
    assert_eq!(state.lock().unwrap().closed_sessions, vec!["wk-sess-1"]);
}

#[tokio::test]
async fn webdriver_rejections_and_unsupported_operations_are_errors() {
    let (mut tab, _) = open_mock_tab().await;
    assert!(
        tab.eval("Promise.reject(new Error('rejected'))")
            .await
            .unwrap_err()
            .to_string()
            .contains("rejected")
    );
    assert!(tab.capture_frame_with_options(true, None).await.is_err());
    assert!(
        tab.get_response_body(2)
            .await
            .unwrap_err()
            .to_string()
            .contains("truncated")
    );
    assert!(
        tab.get_response_body(3)
            .await
            .unwrap_err()
            .to_string()
            .contains("unavailable")
    );
    assert!(tab.get_response_body(99).await.is_err());
    assert!(tab.set_strict_unmatched_abort(true).await.is_err());
    assert!(
        tab.set_extra_headers(vec![("X-Required".into(), "yes".into())])
            .await
            .is_err()
    );
    tab.set_http_policy(HttpPolicy {
        read_only_http: true,
        ..Default::default()
    })
    .await;
    assert!(
        tab.eval("1")
            .await
            .unwrap_err()
            .to_string()
            .contains("HTTP policy")
    );
    tab.close().await;
}

#[tokio::test]
async fn webdriver_transport_rejects_malformed_success_response() {
    let (base_url, _) = start_mock_webdriver().await;
    let client = WebDriverClient::new(&base_url).unwrap();
    let error = client.get("wk-sess-1", "/malformed").await.unwrap_err();
    assert!(error.to_string().contains("invalid_json"));
}
