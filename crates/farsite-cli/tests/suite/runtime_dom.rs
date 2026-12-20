//! Real DOM regression coverage for lost locator targets and editor transactions.
use farsite_cdp::{ChromeLaunchOptions, ChromeProcess, ChromeTab, find_chrome_binary};
use farsite_proto::NodeState;
use farsite_testkit::{TestSandbox, start_html_server};
use std::time::Duration;

async fn open_runtime_page(html: &'static str, init: &[String]) -> (TestSandbox, ChromeProcess, ChromeTab) {
    assert!(find_chrome_binary().is_some(), "live-chrome requires Chrome");
    let sandbox = TestSandbox::new("runtime-dom");
    let url = start_html_server(html).await;
    let chrome = ChromeProcess::launch(ChromeLaunchOptions {
        profile_dir: Some(sandbox.dir("profile")),
        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..Default::default()
    }).await.unwrap();
    let tab = ChromeTab::open_with_options(chrome.cdp().clone(), 1, &url, (800, 600), false,
        Default::default(), vec![], None, false, init, &[]).await.unwrap();
    (sandbox, chrome, tab)
}

#[tokio::test]
async fn snapshot_composes_slots_focus_and_accessible_names() {
    let (_sandbox, chrome, tab) = open_runtime_page(r#"<!doctype html>
        <div id="host"><button id="assigned" slot="assigned">Save</button>
          <button id="unassigned">Never rendered</button></div>
        <div id="react">Delegated action</div>
        <svg id="icon" width="30" height="30"><title>Chart</title><desc>Description</desc></svg>
        <svg id="description" width="30" height="30"><desc>Details</desc></svg>
        <math id="math"><mi>x</mi><mo>+</mo><mn>1</mn></math>
        <div style="margin-top: 3000px; content-visibility:auto; contain-intrinsic-size:100px">
          <button id="auto">Below fold</button></div>
        <script>
          const root = host.attachShadow({mode:"closed"});
          root.innerHTML = '<slot name="assigned"><button id="fallback">Fallback</button></slot><slot name="other"><button id="visible-fallback">Visible fallback</button></slot><div id="nested"></div>';
          const nested = root.getElementById("nested").attachShadow({mode:"open"});
          nested.innerHTML = '<input id="focused">';
          nested.getElementById("focused").focus({preventScroll:true});
          react["__reactProps$fixture"] = {onClick(){}};
          const fn = () => {};
          assigned.addEventListener("click", fn, true);
          assigned.addEventListener("click", fn, false);
          assigned.removeEventListener("click", fn, false);
        </script>"#, &[]).await;
    let nodes = &tab.snapshot().nodes;
    let lookup = |id| nodes.iter().find(|node| node.attr("id") == Some(id));
    let assigned = lookup("assigned").unwrap();
    let parent = nodes.iter().find(|node| Some(node.id) == assigned.parent_id).unwrap();
    assert_eq!(parent.tag, "slot");
    assert!(assigned.listeners.iter().any(|event| event == "click"));
    assert_eq!(nodes.iter().filter(|node| node.attr("id") == Some("assigned")).count(), 1);
    assert!(lookup("fallback").is_none() && lookup("unassigned").is_none());
    assert!(lookup("visible-fallback").is_some());
    assert!(lookup("focused").unwrap().states.contains(&NodeState::Focused));
    assert!(!lookup("host").unwrap().states.contains(&NodeState::Focused));
    assert_eq!(lookup("react").unwrap().name.as_deref(), Some("Delegated action"));
    assert!(lookup("react").unwrap().listeners.iter().any(|event| event == "click"));
    assert_eq!(lookup("icon").unwrap().name.as_deref(), Some("Chart"));
    assert_eq!(lookup("description").unwrap().name.as_deref(), Some("Details"));
    assert_eq!(lookup("math").unwrap().name.as_deref(), Some("x + 1"));
    assert!(!lookup("auto").unwrap().states.contains(&NodeState::Hidden));
    tab.close().await;
    chrome.close().await;
}

#[tokio::test]
async fn clearing_editor_respects_beforeinput_and_ime_composition() {
    let (_sandbox, chrome, mut tab) = open_runtime_page(r#"<!doctype html>
        <div id="editor" contenteditable><p>Existing text</p></div>
        <script>
          window.events = [];
          editor.addEventListener("beforeinput", e => {
            events.push(e.inputType);
            if (e.inputType === "deleteContentBackward") {
              e.preventDefault();
              editor.firstElementChild.replaceChildren(document.createElement("br"));
            }
          });
          editor.addEventListener("input", () => events.push("input"));
          editor.addEventListener("change", () => events.push("change"));
          for (const type of ["compositionstart","compositionupdate","compositionend"])
            editor.addEventListener(type, e => events.push(type + ":" + e.data));
        </script>"#, &[]).await;
    let node = tab.snapshot().nodes.iter().find(|node| node.attr("id") == Some("editor")).unwrap();
    let id = node.id;
    assert_eq!(tab.eval(&format!("__farsiteSetValue({id}, '', true)")).await.unwrap(), "true");
    assert_eq!(tab.eval("editor.firstElementChild.tagName").await.unwrap(), "P");
    assert_eq!(tab.eval(&format!("__farsiteInsertComposition({id}, '日本', true)")).await.unwrap(), "true");
    let events = tab.eval("JSON.stringify(events)").await.unwrap();
    assert_eq!(serde_json::from_str::<Vec<String>>(&events).unwrap(),
        ["deleteContentBackward", "compositionstart:", "compositionupdate:日本",
            "insertCompositionText", "input", "compositionend:日本", "change"]);
    assert_eq!(tab.eval("editor.textContent").await.unwrap(), "日本");
    tab.close().await;
    chrome.close().await;
}

#[tokio::test]
async fn headless_identity_and_init_script_service_worker_block_survive_navigation() {
    let (_sandbox, chrome, mut tab) = open_runtime_page(r#"<!doctype html>
        <script>window.attempt = navigator.serviceWorker.register('/worker.js')
            .then(() => 'registered', error => error.name);</script>"#,
        &["window.__farsiteBlockSw = true;".into()]).await;
    assert_eq!(tab.eval("window.attempt").await.unwrap(), "SecurityError");
    assert_eq!(tab.eval("!navigator.userAgent.includes('HeadlessChrome') && !navigator.webdriver && !!window.chrome && outerWidth > 0 && outerHeight > 0").await.unwrap(), "true");
    assert_eq!(tab.eval("navigator.userAgentData.getHighEntropyValues(['fullVersionList']).then(data => !JSON.stringify(data).includes('HeadlessChrome'))").await.unwrap(), "true");
    let url = tab.snapshot().url.clone();
    tab.eval("__farsiteSw.block(false)").await.unwrap();
    tab.navigate(&url, Duration::from_secs(5), Default::default()).await.unwrap();
    assert_eq!(tab.eval("window.attempt").await.unwrap(), "SecurityError");
    tab.raw_cdp("Emulation.setUserAgentOverride", serde_json::json!({"userAgent":"FarsiteChrome/1.0"})).await.unwrap();
    assert_eq!(tab.eval("navigator.userAgent").await.unwrap(), "FarsiteChrome/1.0");
    let error = tab.eval("__farsiteCollectSnapshot(1, 0, 0, 1, 0)").await.unwrap_err();
    assert!(error.to_string().contains("frame ID namespace"));
    tab.close().await;
    chrome.close().await;
}
