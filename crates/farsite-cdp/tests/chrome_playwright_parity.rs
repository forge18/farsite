#![cfg(feature = "live-chrome")]

use farsite_cdp::{ChromeLaunchOptions, ChromeProcess, ChromeTab, find_chrome_binary};
use farsite_net::MockRule;
use farsite_paint::{AnnotationTarget, annotate_frame};
use farsite_proto::{ActionOp, DialogAction, EmulateConfig, FindQuery, HttpPolicy, SnapshotRef};
use farsite_semantic::{SemanticOptions, find_targets};
use farsite_testkit::{TestSandbox, start_http_server};
use std::time::Duration;

const PARITY_HTML: &str = r#"<!doctype html><html><head><title>Parity Lab</title></head><body>
    <main>
        <form aria-label="Profile">
            <label for="name">Full Name</label>
            <input id="name" type="text" />
            <select id="plan"><option value="free">Free</option><option value="pro">Pro</option></select>
            <input id="file" type="file" aria-label="Upload Avatar" />
            <button id="save" type="button">Save Profile</button>
        </form>
        <div id="out"></div>
        <a id="next" href="/page2">Go Page 2</a>
    </main>
    <script>
        document.getElementById('save').addEventListener('click', (ev) => {
            const name = document.getElementById('name').value;
            const plan = document.getElementById('plan').value;
            const file = document.getElementById('file').value;
            const ok = confirm('Save?');
            const note = prompt('Note?');
            document.getElementById('out').textContent =
                `trusted=${ev.isTrusted}|name=${name}|plan=${plan}|ok=${ok}|note=${note}|hasFile=${file.length > 0}`;
        });
    </script>
</body></html>"#;

async fn spawn_parity_server() -> String {
    start_http_server(|path, _| match path {
        "/page2" => (
            "text/html; charset=utf-8",
            "<!doctype html><html><head><title>Page Two</title></head><body><h1>Second Page</h1></body></html>".to_string(),
        ),
        _ => ("text/html; charset=utf-8", PARITY_HTML.to_string()),
    })
    .await
}

fn find_ref(tab: &ChromeTab, query: &str, role: Option<&str>) -> SnapshotRef {
    find_targets(
        tab.snapshot(),
        tab.graph(),
        &FindQuery { query: query.into(), role: role.map(Into::into), region: None, limit: 2, ..FindQuery::default() },
    )[0]
    .r#ref
}

#[tokio::test]
async fn chrome_cdp_trusted_inputs_dialogs_and_fetch_policy() {
    assert!(find_chrome_binary().is_some(), "live-chrome enabled but no Chrome binary found");
    let sandbox = TestSandbox::new("cdp-parity-inputs");
    let base = spawn_parity_server().await;
    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..ChromeLaunchOptions::default()
    })
    .await
    .expect("launch Chrome");

    let mut tab = ChromeTab::open(chrome.cdp().clone(), 1, &format!("{base}/"), (1280, 720), false, HttpPolicy::default(), Vec::new(), None)
        .await
        .expect("open tab");

    tab.set_dialog_policy(DialogAction::Accept, Some("ship-it".into())).await;

    let name_ref = find_ref(&tab, "full name", Some("textbox"));
    tab.act(name_ref, &ActionOp::Type { text: "Ada Lovelace".into(), clear: true }, Duration::from_secs(3), SemanticOptions::default()).await.unwrap();
    let plan_ref = find_ref(&tab, "plan", Some("combobox"));
    tab.act(plan_ref, &ActionOp::Select { value: "pro".into() }, Duration::from_secs(3), SemanticOptions::default()).await.unwrap();

    let tmp_file = sandbox.file("upload.txt");
    std::fs::write(&tmp_file, b"hello upload").unwrap();
    let file_ref = find_ref(&tab, "upload avatar", None);
    tab.act(file_ref, &ActionOp::Upload { path: tmp_file.display().to_string() }, Duration::from_secs(3), SemanticOptions::default()).await.unwrap();

    let save_ref = find_ref(&tab, "save profile", Some("button"));
    tab.act(
        save_ref,
        &ActionOp::Click {
            modifiers: vec![],
            force: false,
            trial: false,
            button: None,
            click_count: None,
        },
        Duration::from_secs(3),
        SemanticOptions::default(),
    )
    .await
    .unwrap();
    assert_eq!(
        tab.eval("document.getElementById('out').textContent").await.unwrap(),
        "trusted=true|name=Ada Lovelace|plan=pro|ok=true|note=ship-it|hasFile=true"
    );

    tab.add_mock(MockRule::new("/api/mocked", 200, "application/json", b"{\"mocked\":true}".to_vec())).await.unwrap();
    assert_eq!(tab.eval("fetch('/api/mocked').then(r => r.text())").await.unwrap(), "{\"mocked\":true}");

    tab.set_http_policy(HttpPolicy { read_only_http: true, ..Default::default() }).await.unwrap();
    assert_eq!(tab.eval("fetch('/api/write', { method: 'POST', body: '{}' }).then(() => 'allowed').catch(() => 'blocked')").await.unwrap(), "blocked");

    tab.close().await;
    chrome.close().await;
}

#[tokio::test]
async fn chrome_cdp_emulation_annotated_shot_pdf_and_history() {
    assert!(find_chrome_binary().is_some(), "live-chrome enabled but no Chrome binary found");
    let sandbox = TestSandbox::new("cdp-parity-media");
    let base = spawn_parity_server().await;
    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..ChromeLaunchOptions::default()
    })
    .await
    .expect("launch Chrome");

    let mut tab = ChromeTab::open(chrome.cdp().clone(), 1, &format!("{base}/"), (1280, 720), false, HttpPolicy::default(), Vec::new(), None)
        .await
        .expect("open tab");

    tab.emulate(&EmulateConfig { viewport: Some((800, 600)), user_agent: Some("FarsiteChrome/1.0".into()), ..Default::default() }).await.unwrap();
    assert_eq!(tab.eval("navigator.userAgent + '@' + window.innerWidth").await.unwrap(), "FarsiteChrome/1.0@800");

    let mut frame = tab.capture_frame(false, None).await.unwrap();
    assert_eq!((frame.width, frame.height), (800, 600));
    let targets: Vec<AnnotationTarget> = tab.graph().regions().iter().flat_map(|r| {
        r.nodes.iter().map(|n| AnnotationTarget { r#ref: n.r#ref, rect: n.rect, occluded: n.occluded_by.is_some() })
    }).collect();
    annotate_frame(&mut frame, &targets);
    assert!(frame.has_visual_variance());
    assert!(tab.print_pdf().await.unwrap().starts_with(b"%PDF-"));

    tab.navigate(&format!("{base}/page2"), Duration::from_secs(3), SemanticOptions::default()).await.unwrap();
    assert_eq!(tab.title(), "Page Two");
    tab.back(Duration::from_secs(3), SemanticOptions::default()).await.unwrap();
    assert_eq!(tab.title(), "Parity Lab");
    tab.forward(Duration::from_secs(3), SemanticOptions::default()).await.unwrap();
    assert_eq!(tab.title(), "Page Two");
    tab.reload(Duration::from_secs(3), SemanticOptions::default()).await.unwrap();
    assert_eq!(tab.title(), "Page Two");

    tab.close().await;
    chrome.close().await;
}
