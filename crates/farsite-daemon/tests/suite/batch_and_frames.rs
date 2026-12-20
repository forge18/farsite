//! Batch execution and frame-scoping integration tests: pipelined `batch` (success + fail-closed short-circuit),
//! `find --css` / `--xpath`, `frames` + `--frame <id>` scoping.


use crate::common::{SessionGuard, shared_daemon, req};
use farsite_proto::EngineKind;
use farsite_proto::{BatchStep, BatchStepOptions, IpcCommand, IpcResponse, RegionId, RequestOptions};
use farsite_testkit::{start_http_server};

async fn start_frames_server() -> String {
    start_http_server(|path, _| {
        let body = match path {
            "/batch" => r#"<!doctype html><html><head><title>Batch App</title></head><body>
                <section class="card" data-k="2">
                  <button data-role="go">Launch Rocket</button>
                  <span>Hidden Needle Inside</span>
                </section>
                </body></html>"#,
            "/inner" => r#"<!doctype html><html><body><main>
                <script>window.__frameSecret = 'inside_iframe_42';</script>
                <p>Child Frame Body</p>
                <button class="inner-btn" data-test="pay">Pay Inside Frame</button>
                </main></body></html>"#,
            _ => r#"<!doctype html><html><body>
                <script>window.__frameSecret = 'top_frame';</script>
                <h1 id="top-h1">Outer Shell</h1>
                <iframe src="/inner" width="400" height="200"></iframe>
                </body></html>"#,
        };
        ("text/html; charset=utf-8", body.to_string())
    })
    .await
}

#[tokio::test]
async fn batch_pipelines_commands() {
    let mut daemon = shared_daemon("p12-batch-chrome").await;
    let base = start_frames_server().await;

    let ok_batch = daemon
        .handle_request(req(
            IpcCommand::Batch {
                continue_on_error: false,
                commands: vec![
                    IpcCommand::Open {
                        url: format!("{base}/batch"),
                        headed: false,
                    },
                    IpcCommand::FindSelector {
                        selector: ".card[data-k='2'] button".into(),
                        xpath: false,
                        limit: 5,
                        pierce_shadow: true,
                    },
                    IpcCommand::FindSelector {
                        selector: "//span[contains(.,'Needle')]".into(),
                        xpath: true,
                        limit: 5,
                        pierce_shadow: true,
                    },
                    IpcCommand::Frames,
                ],
            },
            RequestOptions::default(),
        ))
        .await;
    let IpcResponse::Json { value } = ok_batch else {
        panic!("expected Json batch response, got {ok_batch:?}");
    };
    assert_eq!(value["ok"], true);
    assert_eq!(value["completed_steps"], 4);
    assert!(value["failed_at_step"].is_null());

    let css_hits = value["results"][1]["response"]["value"]["hits"]
        .as_array()
        .expect("css hits");
    assert_eq!(css_hits.len(), 1);
    assert_eq!(css_hits[0]["tag"], "button");

    let xpath_hits = value["results"][2]["response"]["value"]["hits"]
        .as_array()
        .expect("xpath hits");
    assert_eq!(xpath_hits.len(), 1);
    assert_eq!(xpath_hits[0]["tag"], "span");

    let frames = value["results"][3]["response"]["value"]["frames"]
        .as_array()
        .expect("frames");
    assert_eq!(frames[0]["frame_id"], 0);
    assert_eq!(frames[0]["is_main"], true);
}

#[tokio::test]
async fn batch_short_circuits_on_error() {
    let mut daemon = shared_daemon("p12-batch-chrome").await;
    let base = start_frames_server().await;

    let open = daemon
        .handle_request(req(
            IpcCommand::Open { url: format!("{base}/batch"), headed: false },
            RequestOptions::default(),
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    let bad_batch = daemon
        .handle_request(req(
            IpcCommand::Batch {
                continue_on_error: false,
                commands: vec![
                    IpcCommand::Eval {
                        expression: "globalThis.__ranStep0 = true; 's0'".into(),
                    },
                    IpcCommand::Zoom {
                        region: RegionId(999_999),
                    },
                    IpcCommand::Eval {
                        expression: "globalThis.__ranStep2 = true; 's2'".into(),
                    },
                ],
            },
            RequestOptions::default(),
        ))
        .await;
    let IpcResponse::Json { value } = bad_batch else {
        panic!("expected Json batch response, got {bad_batch:?}");
    };
    assert_eq!(value["ok"], false);
    assert_eq!(value["failed_at_step"], 1);
    assert_eq!(value["completed_steps"], 2);

    let side_effect = daemon
        .handle_request(req(
            IpcCommand::Eval {
                expression: "String(Boolean(globalThis.__ranStep0)) + ',' + String(Boolean(globalThis.__ranStep2))".into(),
            },
            RequestOptions::default(),
        ))
        .await;
    match side_effect {
        IpcResponse::Text { content } => assert_eq!(content, "true,false"),
        other => panic!("unexpected side_effect: {other:?}"),
    }
}

fn batch_step(command: serde_json::Value, save_as: Option<&str>) -> IpcCommand {
    IpcCommand::BatchStep(BatchStep {
        command,
        options: BatchStepOptions { save_as: save_as.map(str::to_string), ..Default::default() },
    })
}

#[tokio::test]
async fn batch_substitutes_named_url_and_text_variables() {
    let mut daemon = shared_daemon("batch-named-vars").await;
    let base = start_frames_server().await;
    let commands = vec![
        batch_step(serde_json::json!({"type":"open","url":format!("{base}/batch"),"headed":false}), Some("page_url")),
        batch_step(serde_json::json!({"type":"open","url":"$page_url","headed":false}), None),
        IpcCommand::Eval { expression: "document.title".into() },
        batch_step(serde_json::json!({"type":"eval","expression":"'$last_text'"}), None),
        batch_step(serde_json::json!({"type":"eval","expression":"'$last_url'"}), None),
    ];
    let response = daemon.handle_request(req(IpcCommand::Batch { commands, continue_on_error: false }, RequestOptions::default())).await;
    let IpcResponse::Json { value } = response else { panic!("expected batch response: {response:?}") };
    assert_eq!(value["ok"], true);
    assert_eq!(value["results"][3]["response"]["content"], "Batch App");
    assert_eq!(value["results"][4]["response"]["content"], format!("{base}/batch"));
}

#[tokio::test]
async fn batch_continues_after_a_failed_step() {
    let mut daemon = shared_daemon("batch-continue-errors").await;
    let base = start_frames_server().await;
    daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/batch"), headed: false }, RequestOptions::default())).await;
    let commands = vec![
        IpcCommand::Eval { expression: "globalThis.__continued = false".into() },
        IpcCommand::Zoom { region: RegionId(999_999) },
        IpcCommand::Eval { expression: "globalThis.__continued = true".into() },
    ];
    let response = daemon.handle_request(req(IpcCommand::Batch { commands, continue_on_error: true }, RequestOptions::default())).await;
    let IpcResponse::Json { value } = response else { panic!("expected batch response: {response:?}") };
    assert_eq!(value["failed_count"], 1);
    assert_eq!(value["completed_steps"], 3);
    assert_eq!(value["results"][1]["failed"], true);
    let response = daemon.handle_request(req(IpcCommand::Eval { expression: "String(globalThis.__continued)".into() }, RequestOptions::default())).await;
    assert!(matches!(response, IpcResponse::Text { content } if content == "true"));
}

#[tokio::test]
async fn chrome_tail_collects_live_console_error_and_network_events() {
    let mut daemon = shared_daemon("chrome-live-tail").await;
    let base = start_frames_server().await;
    let response = daemon.handle_request(req(IpcCommand::Open { url: format!("{base}/batch"), headed: false }, RequestOptions::default())).await;
    assert!(matches!(response, IpcResponse::Map(_)));
    daemon.handle_request(req(IpcCommand::Eval { expression: "setTimeout(() => { console.log('tail_console'); console.error('tail_error'); fetch('/batch'); setTimeout(() => { throw new Error('tail_js_error') }, 0) }, 50); 'started'".into() }, RequestOptions::default())).await;
    let response = daemon.handle_request(req(IpcCommand::Tail { console: true, network: true, errors: true,
        duration_ms: Some(400), limit: Some(20) }, RequestOptions::default())).await;
    let IpcResponse::Json { value } = response else { panic!("expected tail response: {response:?}") };
    let events = value["events"].as_array().expect("events");
    assert!(events.iter().any(|event| event["type"] == "console"));
    assert!(events.iter().any(|event| event["type"] == "js_error"));
    assert!(events.iter().any(|event| event["type"] == "network"));
}

async fn open_chrome_frames() -> (SessionGuard, u64) {

    let mut daemon = shared_daemon("p12-live-frames").await;
    let base = start_frames_server().await;

    let open = daemon
        .handle_request(req(
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
            RequestOptions {
                engine: EngineKind::Chrome,
                ..RequestOptions::default()
            },
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)), "open failed: {open:?}");

    let frames_resp = daemon
        .handle_request(req(IpcCommand::Frames, RequestOptions::default()))
        .await;
    let IpcResponse::Json { value } = frames_resp else {
        panic!("expected Json frames, got {frames_resp:?}");
    };
    let frames = value["frames"].as_array().expect("frames array");
    assert!(frames.len() >= 2, "expected main + child frame: {frames:?}");
    let child_id = frames
        .iter()
        .find(|f| f["is_main"] == false)
        .and_then(|f| f["frame_id"].as_u64())
        .expect("child frame_id");

    (daemon, child_id)
}

#[tokio::test]
async fn chrome_frames_scoped_eval() {
    let (mut daemon, child_id) = open_chrome_frames().await;
    let top_val = daemon
        .handle_request(req(
            IpcCommand::Eval {
                expression: "window.__frameSecret".into(),
            },
            RequestOptions::default(),
        ))
        .await;
    match top_val {
        IpcResponse::Text { content } => assert_eq!(content, "top_frame"),
        other => panic!("unexpected top eval: {other:?}"),
    }

    let child_val = daemon
        .handle_request(req(
            IpcCommand::Eval {
                expression: "window.__frameSecret".into(),
            },
            RequestOptions {
                frame: Some(child_id),
                ..RequestOptions::default()
            },
        ))
        .await;
    match child_val {
        IpcResponse::Text { content } => assert_eq!(content, "inside_iframe_42"),
        other => panic!("unexpected child frame eval: {other:?}"),
    }
}

#[tokio::test]
async fn chrome_frames_scoped_css_find() {
    let (mut daemon, child_id) = open_chrome_frames().await;
    let css_child = daemon
        .handle_request(req(
            IpcCommand::FindSelector {
                selector: "button.inner-btn[data-test='pay']".into(),
                xpath: false,
                limit: 5,
                pierce_shadow: true,
            },
            RequestOptions {
                frame: Some(child_id),
                ..RequestOptions::default()
            },
        ))
        .await;
    let IpcResponse::Json { value } = css_child else {
        panic!("expected Json css hits, got {css_child:?}");
    };
    let hits = value["hits"].as_array().expect("hits");
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["frame_id"], child_id);
    assert!(hits[0]["text"].as_str().unwrap_or("").contains("Pay Inside Frame"));
}

#[tokio::test]
async fn chrome_frames_main_xpath_find() {
    let (mut daemon, _) = open_chrome_frames().await;
    let xpath_main = daemon
        .handle_request(req(
            IpcCommand::FindSelector {
                selector: "//h1[@id='top-h1']".into(),
                xpath: true,
                limit: 5,
                pierce_shadow: true,
            },
            RequestOptions::default(),
        ))
        .await;
    let IpcResponse::Json { value } = xpath_main else {
        panic!("expected Json xpath hits, got {xpath_main:?}");
    };
    let xhits = value["hits"].as_array().expect("xhits");
    assert_eq!(xhits.len(), 1);
    assert_eq!(xhits[0]["text"], "Outer Shell");
}

#[tokio::test]
async fn chrome_frames_scoped_extract() {
    let (mut daemon, child_id) = open_chrome_frames().await;
    let IpcResponse::Map(map) = daemon.handle_request(req(
        IpcCommand::Map,
        RequestOptions { frame: Some(0), ..RequestOptions::default() },
    )).await else {
        panic!("expected map");
    };
    let top_region = map.regions.first().expect("top region").id;
    let child_opts = RequestOptions { frame: Some(child_id), ..RequestOptions::default() };
    let denied = daemon.handle_request(req(
        IpcCommand::Extract { region: top_region, format: farsite_proto::ExtractFormat::Md, schema: None, out: None },
        child_opts.clone(),
    )).await;
    assert!(matches!(denied, IpcResponse::Error { .. }), "expected top region rejected in child frame: {denied:?}");
    let IpcResponse::Map(child_map) = daemon.handle_request(req(IpcCommand::Map, child_opts.clone())).await else {
        panic!("expected child frame map");
    };
    let child_region = child_map.regions.first().expect("child region").id;
    let extracted = daemon.handle_request(req(
        IpcCommand::Extract { region: child_region, format: farsite_proto::ExtractFormat::Md, schema: None, out: None },
        child_opts,
    )).await;
    match extracted {
        IpcResponse::Text { content } => {
            assert!(content.contains("Child Frame Body") && !content.contains("Outer Shell"), "{content}");
        }
        other => panic!("expected child extract text, got {other:?}"),
    }
}
