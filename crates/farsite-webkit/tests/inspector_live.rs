//! Live pipe regression coverage: a lost target, missing bootstrap, or a bypassed
//! browser interception can silently break automation or violate the HTTP policy.

use farsite_net::MockRule;
use farsite_proto::{
    ActionOp, DialogAction, EmulateConfig, FileChooserOp, HttpPolicy, InterceptStage, TouchOp,
};
use farsite_semantic::SemanticOptions;
use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};
use farsite_webkit::{
    WebDriverClient, WebKitLaunchOptions, WebKitProcess, WebKitStorageState, WebKitTab,
    find_webkit_binary,
};
use serde_json::json;
use std::time::Duration;

async fn open(
    client: WebDriverClient,
    id: u64,
    url: &str,
    scripts: &[String],
    storage: Option<&WebKitStorageState>,
) -> WebKitTab {
    WebKitTab::open_with_options(
        client,
        id,
        url,
        (640, 480),
        false,
        false,
        None,
        HttpPolicy::default(),
        vec![MockRule::new(
            "*/mock",
            201,
            "text/plain",
            b"intercepted".to_vec(),
        )],
        storage,
        scripts,
        &[],
    )
    .await
    .expect("open inspector page")
}

#[tokio::test]
async fn inspector_pipe_browser_parity() {
    if find_webkit_binary(false).is_none() {
        eprintln!(
            "No Playwright WebKit installed; live inspector test requires farsite install webkit"
        );
        return;
    }
    let sandbox = TestSandbox::new("webkit-inspector");
    let server = start_route_server(|path,request| match path {
        "/frame"=>RouteResponse::html("200 OK","<title>Child frame</title><p>Frame text</p>"),
        "/mock"=>RouteResponse::text("200 OK","original"),
        "/response"=>RouteResponse::text("200 OK","before"),
        "/json"=>RouteResponse::json("200 OK",json!({"keep":1,"change":0,
            "cookie":request.lines().any(|line|line.to_ascii_lowercase().starts_with("cookie:") && line.contains("sid=one"))}).to_string()),
        _=>RouteResponse::html("200 OK",r#"<!doctype html><title>Inspector</title>
        <script>window.early=window.initMarker;window.restoredEarly=localStorage.getItem('startup');window.shadow=document.createElement('div').attachShadow({mode:'closed'});</script>
        <button id="button" onclick="window.clicked=true">Click</button>
        <input id="input"><input id="upload" type="file"><div id="edit" contenteditable>old</div><div style="height:1400px"></div>
        <iframe src="/frame"></iframe>"#),
    }).await;
    let process = WebKitProcess::launch_with_download_dir(
        WebKitLaunchOptions::default(),
        sandbox.dir("downloads"),
    )
    .await
    .expect("launch");
    let client = WebDriverClient::new(process.base_url()).expect("pipe client");
    let scripts = vec!["window.initMarker = 'before-document'".to_string()];
    let mut tab = open(client.clone(), 1, &server, &scripts, None).await;
    assert_eq!(tab.snapshot().title, "Inspector");
    assert_eq!(tab.eval("window.early").await.unwrap(), "before-document");
    assert_eq!(tab.eval("1 + 2").await.unwrap(), "3");
    assert_eq!(tab.eval("Promise.resolve(42)").await.unwrap(), "42");
    let frame = tab.capture_frame().await.expect("viewport screenshot");
    let full = tab
        .capture_frame_with_options(true, None)
        .await
        .expect("full page screenshot");
    assert!(full.height > frame.height);
    assert_eq!((frame.width, frame.height), (640, 480));
    let child = tab
        .snapshot()
        .frames
        .iter()
        .find(|f| f.url.ends_with("/frame"))
        .expect("child frame")
        .frame_id;
    assert_eq!(
        tab.eval_in_frame(child, "document.title").await.unwrap(),
        "Child frame"
    );
    tab.set_cookie("sid", "one").await.unwrap();
    assert!(
        tab.get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "sid" && c["value"] == "one")
    );
    let mut second = open(client.clone(), 2, &server, &[], None).await;
    assert!(
        second
            .get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "sid")
    );
    tab.eval("window.marker=1").await.unwrap();
    assert_eq!(
        second.eval("typeof window.marker").await.unwrap(),
        "undefined"
    );
    assert_eq!(
        tab.eval("fetch('/mock').then(r=>r.text())").await.unwrap(),
        "intercepted"
    );
    assert_eq!(tab.route_hits(Some("*/mock")).await["*/mock"], 1);
    assert!(
        tab.network_history()
            .await
            .iter()
            .any(|r| r.url.ends_with("/mock") && r.status == 201)
    );
    tab.add_mock(
        MockRule::new("*/response", 202, "text/plain", b"changed".to_vec())
            .with_stage(InterceptStage::Response),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("fetch('/response').then(r=>r.text())")
            .await
            .unwrap(),
        "changed"
    );
    assert_eq!(tab.unroute(Some("*/response")).await, 1);
    assert_eq!(
        tab.eval("fetch('/response').then(r=>r.text())")
            .await
            .unwrap(),
        "before"
    );
    tab.add_mock(
        MockRule::new("*/json", 200, "application/json", vec![])
            .with_stage(InterceptStage::Response)
            .with_patch_json(Some(r#"{"change":2}"#.into())),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval(
            "fetch('/json').then(r=>r.json()).then(x=>JSON.stringify([x.keep,x.change,x.cookie]))"
        )
        .await
        .unwrap(),
        "[1,2,true]"
    );
    tab.unroute(Some("*/json")).await;
    tab.set_http_policy(HttpPolicy {
        read_only_http: true,
        ..Default::default()
    })
    .await;
    assert_eq!(
        tab.eval("fetch('/mock',{method:'POST'}).then(()=> 'allowed',()=> 'blocked')")
            .await
            .unwrap(),
        "blocked"
    );
    tab.set_http_policy(HttpPolicy::default()).await;
    tab.set_dialog_policy(DialogAction::Accept, Some("answer".into()));
    assert_eq!(tab.eval("prompt('question')").await.unwrap(), "answer");
    assert_eq!(tab.last_dialog_message().await.as_deref(), Some("question"));
    assert_eq!(tab.last_dialog_message().await, None);
    let button = tab
        .snapshot()
        .nodes
        .iter()
        .find(|n| n.attr("id") == Some("button"))
        .expect("button")
        .id;
    tab.act(
        tab.snapshot().node_ref(button),
        &ActionOp::Click {
            modifiers: vec![],
            force: false,
            trial: false,
            button: None,
            click_count: None,
        },
        Duration::from_secs(2),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(tab.eval("window.clicked").await.unwrap(), "true");
    let input = tab
        .snapshot()
        .nodes
        .iter()
        .find(|n| n.attr("id") == Some("input"))
        .unwrap()
        .id;
    tab.act(
        tab.snapshot().node_ref(input),
        &ActionOp::Type {
            text: "hello".into(),
            clear: true,
        },
        Duration::from_secs(2),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("document.getElementById('input').value")
            .await
            .unwrap(),
        "hello"
    );
    let editable = tab
        .snapshot()
        .nodes
        .iter()
        .find(|n| n.attr("id") == Some("edit"))
        .unwrap()
        .id;
    tab.act(
        tab.snapshot().node_ref(editable),
        &ActionOp::Type {
            text: "new".into(),
            clear: true,
        },
        Duration::from_secs(2),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("document.getElementById('edit').textContent")
            .await
            .unwrap(),
        "new"
    );
    let file = sandbox.file("upload.txt");
    std::fs::write(&file, b"upload content").unwrap();
    let upload = tab
        .snapshot()
        .nodes
        .iter()
        .find(|n| n.attr("id") == Some("upload"))
        .unwrap()
        .id;
    let path = farsite_proto::format_display_path(&file);
    tab.act(
        tab.snapshot().node_ref(upload),
        &ActionOp::Upload { path: path.clone() },
        Duration::from_secs(2),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("document.getElementById('upload').files[0].text()")
            .await
            .unwrap(),
        "upload content"
    );
    assert!(
        tab.act(
            tab.snapshot().node_ref(upload),
            &ActionOp::Upload {
                path: farsite_proto::format_display_path(&sandbox.file("missing.txt"))
            },
            Duration::from_secs(2),
            SemanticOptions::default()
        )
        .await
        .is_err()
    );
    tab.eval("document.getElementById('upload').click();true")
        .await
        .unwrap();
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Status).await.unwrap()["pending"],
        true
    );
    tab.file_chooser(&FileChooserOp::Set { paths: vec![path] })
        .await
        .unwrap();
    assert_eq!(
        tab.file_chooser(&FileChooserOp::Status).await.unwrap()["pending"],
        false
    );
    tab.emulate(&EmulateConfig {
        viewport: Some((700, 500)),
        dpr: Some(1.5),
        color_scheme: Some("dark".into()),
        reduced_motion: Some(true),
        media: Some("print".into()),
        user_agent: Some("Farsite WebKit Test".into()),
        ..Default::default()
    })
    .await
    .unwrap();
    assert_eq!(tab.eval("JSON.stringify([innerWidth,innerHeight,devicePixelRatio,matchMedia('(prefers-color-scheme:dark)').matches,matchMedia('(prefers-reduced-motion:reduce)').matches, matchMedia('print').matches,navigator.userAgent])").await.unwrap(),r#"[700,500,1.5,true,true,true,"Farsite WebKit Test"]"#);
    tab.touch(&TouchOp::Pinch {
        x: 300.0,
        y: 200.0,
        start_distance: 40.0,
        end_distance: 100.0,
        steps: 3,
        angle_deg: 0.0,
    })
    .await
    .expect("pinch");
    tab.eval("window.open('about:blank'); true").await.unwrap();
    let popups = tab.drain_popups().await;
    assert_eq!(popups.len(), 1);
    let popup = tab.adopt_popup(3, &popups[0]).await.unwrap();
    popup.close().await;
    tab.clear_init_scripts();
    tab.reload(SemanticOptions::default()).await.unwrap();
    assert_eq!(
        tab.eval("typeof window.initMarker").await.unwrap(),
        "undefined"
    );
    let storage = WebKitStorageState {
        origin: server.clone(),
        cookies: vec![
            json!({"name":"private","value":"secret","domain":"127.0.0.1","path":"/","httpOnly":true,"sameSite":"Strict"}),
        ],
        local_storage: std::collections::BTreeMap::from([("startup".into(), "restored".into())]),
        ..Default::default()
    };
    let mut restored = open(client.isolated(), 4, &server, &[], Some(&storage)).await;
    assert!(
        restored
            .get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "private" && c["httpOnly"] == true && c["sameSite"] == "Strict")
    );
    assert_eq!(
        restored.eval("window.restoredEarly").await.unwrap(),
        "restored"
    );
    restored.delete_cookie("private").await.unwrap();
    assert!(
        !restored
            .get_cookies()
            .await
            .unwrap()
            .iter()
            .any(|c| c["name"] == "private")
    );
    tab.close().await;
    second.close().await;
    restored.close().await;
    client.close_context().await.unwrap();
    drop(process);
    assert!(
        client.status().await.is_err(),
        "pipe must close with process"
    );
}
