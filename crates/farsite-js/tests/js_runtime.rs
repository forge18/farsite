//! Consolidated `farsite-js` DOM bindings, SPA routing, event loop, and fetch/XHR bridge tests.

use farsite_dom::SimDocument;
use farsite_js::{EventInit, JsEngine, QuickJsEngine};
use farsite_net::corpus_server::CorpusServer;
use farsite_net::{MockRule, NetClient};
use farsite_testkit::corpus_root;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

fn trusted_click() -> EventInit {
    EventInit { bubbles: true, cancelable: true, trusted: true, key: None }
}

#[test]
fn dom_bindings_run_wizard_mutation_observer_and_storage() {
    let html = std::fs::read_to_string(corpus_root().join("14-multi-step-wizard.html")).unwrap();
    let doc = Rc::new(RefCell::new(SimDocument::from_html(&html, "http://localhost/14-multi-step-wizard.html", 1024, 768)));
    let mut js = QuickJsEngine::new(Rc::clone(&doc), NetClient::new().unwrap()).unwrap();
    assert!(js.run_inline_scripts().is_empty());

    assert_eq!(js.eval("document.getElementById('to-2') === document.getElementById('to-2')").unwrap(), "true");
    js.eval(
        "globalThis.__muts = 0;\
         new MutationObserver(r => { globalThis.__muts += r.length; }).observe(document.getElementById('step-2'), { attributes: true });\
         localStorage.setItem('user', 'alice');\
         document.getElementById('wiz-name').value = 'Alice';",
    )
    .unwrap();
    assert_eq!(js.local_storage_snapshot().get("user").map(String::as_str), Some("alice"));

    let to2 = doc.borrow().get_element_by_id("to-2").unwrap();
    assert!(doc.borrow().listeners(to2).contains(&"click".to_string()));
    assert_eq!(js.dispatch_event(to2, "click", trusted_click()).unwrap().listeners_invoked, 1);
    assert!(js.eval("globalThis.__muts").unwrap().parse::<u64>().unwrap() >= 1);

    let to3 = doc.borrow().get_element_by_id("to-3").unwrap();
    js.dispatch_event(to3, "click", trusted_click()).unwrap();
    let summary_id = doc.borrow().get_element_by_id("summary").unwrap();
    assert_eq!(doc.borrow().text_content(summary_id), "Alice (Engineer)");

    let finish = doc.borrow().get_element_by_id("finish").unwrap();
    js.dispatch_event(finish, "click", trusted_click()).unwrap();
    let done_id = doc.borrow().get_element_by_id("done-msg").unwrap();
    assert_eq!(doc.borrow().text_content(done_id), "Completed");
}

#[test]
fn spa_tabs_and_history_push_state_update_url_and_aria() {
    let html = std::fs::read_to_string(corpus_root().join("15-spa-tabs-routing.html")).unwrap();
    let doc = Rc::new(RefCell::new(SimDocument::from_html(&html, "http://localhost/15-spa-tabs-routing.html", 1024, 768)));
    let mut js = QuickJsEngine::new(Rc::clone(&doc), NetClient::new().unwrap()).unwrap();
    assert!(js.run_inline_scripts().is_empty());

    let billing = doc.borrow().query_selector("button[data-tab='billing']").unwrap().unwrap();
    js.dispatch_event(billing, "click", trusted_click()).unwrap();
    assert!(doc.borrow().url().ends_with("#billing"));
    assert_eq!(doc.borrow().attr_value(billing, "aria-selected"), Some("true"));
}

#[test]
fn microtasks_timers_raf_and_console_capture() {
    let doc = Rc::new(RefCell::new(SimDocument::from_html("<!doctype html><html><body></body></html>", "https://example.test/", 800, 600)));
    let mut js = QuickJsEngine::new(doc, NetClient::new().unwrap()).unwrap();
    js.eval(
        "const order = []; console.log('start', 1); console.warn('careful');\
         Promise.resolve().then(() => { order.push('microtask'); console.info('micro-done'); });\
         setTimeout(() => { order.push('timer'); console.log('timer-done'); }, 20);\
         requestAnimationFrame(() => { order.push('raf'); });\
         globalThis.__order = order;",
    )
    .unwrap();

    assert!(js.eval("JSON.stringify(globalThis.__order)").unwrap().contains("microtask"));
    js.advance_timers(Duration::from_millis(35));
    assert!(js.drain(16).timers_fired >= 1);

    let final_order = js.eval("JSON.stringify(globalThis.__order)").unwrap();
    assert!(final_order.contains("microtask") && final_order.contains("timer") && final_order.contains("raf"));
    assert_eq!(js.pending_timer_count(), 0);
    let logs = js.console_logs();
    assert!(logs.iter().any(|l| l.level == "log" && l.message == "start 1"));
    assert!(logs.iter().any(|l| l.level == "warn" && l.message == "careful"));
    assert!(logs.iter().any(|l| l.level == "log" && l.message == "timer-done"));
}

#[tokio::test]
async fn js_fetch_and_xhr_bridge_to_net_client_and_mocks() {
    let server = CorpusServer::start(&corpus_root()).await.unwrap();
    let net = NetClient::new().unwrap();
    net.add_mock(MockRule::new("/api/mocked", 200, "application/json", b"{\"answer\":42}".to_vec()));

    let doc = Rc::new(RefCell::new(SimDocument::from_html(
        "<!doctype html><html><body><div id='out'></div><div id='xhr'></div></body></html>",
        format!("{}/01-static-article.html", server.base_url()),
        800,
        600,
    )));
    let mut js = QuickJsEngine::new(Rc::clone(&doc), net.clone()).unwrap();
    js.eval(
        "fetch('/api/mocked').then(r => r.json()).then(d => { document.getElementById('out').textContent = 'answer=' + d.answer; });\
         fetch('/api/fail-500');\
         const xhr = new XMLHttpRequest(); xhr.open('GET', '/api/account');\
         xhr.onload = () => { document.getElementById('xhr').textContent = xhr.status + ':' + xhr.responseText; };\
         xhr.send();",
    )
    .unwrap();

    js.wait_for_fetches(Duration::from_secs(2)).await;
    js.drain(32);
    assert_eq!(js.pending_fetch_count(), 0);
    let out_id = doc.borrow().get_element_by_id("out").unwrap();
    let xhr_id = doc.borrow().get_element_by_id("xhr").unwrap();
    assert_eq!(doc.borrow().text_content(out_id), "answer=42");
    assert_eq!(doc.borrow().text_content(xhr_id), "200:{\"ok\":true}");
    assert_eq!((net.failed_requests().len(), net.failed_requests()[0].status), (1, 500));
}
