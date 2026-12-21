use crate::common::{find_first_ref, req, shared_daemon};
use farsite_proto::{AssertOp, DiagnosticCode, ExtractFormat, FindQuery, IpcCommand, IpcResponse, ReadFormat, RequestOptions, WaitElementState, WaitSpec};
use farsite_testkit::{RouteResponse, start_route_server};

async fn pages() -> String {
    start_route_server(|path, _| match path {
        "/robots.txt" => RouteResponse::text("200 OK", "User-agent: *\nDisallow: /blocked\n"),
        "/next" => RouteResponse::html("200 OK", "<html><body><h1>Second page</h1></body></html>"),
        _ => RouteResponse::html("200 OK", "<!doctype html><title>Crawl</title><main><h1>First page</h1><a href='/next'>Next</a><a href='/blocked/secret'>Blocked</a><input id='edit' aria-label='Email' aria-describedby='hint'><span id='hint'>Work email</span><button id='hide' style='display:none'>Hidden</button><div class='card'>Card</div></main>"),
    }).await
}

#[tokio::test]
async fn assertions_cover_regex_visibility_focus_editability_and_failures() {
    let base = pages().await;
    let mut d = shared_daemon("assert-detail-coverage").await;
    let o = RequestOptions::default();
    d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await;
    let edit = find_first_ref(&mut d, &o, "Email").await;
    let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Find(FindQuery { query: "Hidden".into(), visible_only: Some(false), ..FindQuery::default() }), o.clone())).await else { panic!("hidden find") };
    let hidden: farsite_proto::SnapshotRef = value["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    for (op, passed) in [
        (AssertOp::TextRegex { pattern: "First.*page".into() }, true),
        (AssertOp::TextRegex { pattern: "absent".into() }, false),
        (AssertOp::Visible { target: edit }, true), (AssertOp::Visible { target: hidden }, false),
        (AssertOp::Focused { target: edit }, false), (AssertOp::Editable { target: edit }, true),
    ] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Assert { op, timeout_ms: None }, o.clone())).await else { panic!("assert response") };
        assert_eq!(value["passed"], passed);
    }
    assert!(matches!(d.handle_request(req(IpcCommand::Assert { op: AssertOp::TextRegex { pattern: "[".into() }, timeout_ms: None }, o)).await, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn assertions_cover_accessible_class_route_hits_vitals_url_checked_and_not() {
    let base = pages().await;
    let mut d = shared_daemon("assert-ops-coverage").await;
    let o = RequestOptions::default();
    d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await;
    let edit = find_first_ref(&mut d, &o, "Email").await;
    for (op, passed) in [
        (AssertOp::AccessibleName { target: edit, expected: "Email".into() }, true),
        (AssertOp::AccessibleDescription { target: edit, expected: "Work email".into() }, true),
        (AssertOp::Class { target: edit, class_name: "card".into(), exact: true }, false),
        (AssertOp::RouteHits { url_pattern: "*".into(), expected: 0 }, true),
        (AssertOp::Vitals { lcp_ms: None, cls: Some(0.1), inp_ms: None, fcp_ms: None, ttfb_ms: None }, true),
        (AssertOp::Url { pattern: "*".into() }, true),
        (AssertOp::Checked { target: edit }, false),
        (AssertOp::Not { inner: Box::new(AssertOp::Text { needle: "First".into() }) }, false),
        (AssertOp::Not { inner: Box::new(AssertOp::Text { needle: "absent".into() }) }, true),
        (AssertOp::A11y { max_violations: 10, wcag: farsite_proto::WcagLevel::Aa }, true),
    ] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Assert { op, timeout_ms: None }, o.clone())).await else { panic!("assert response") };
        assert_eq!(value["passed"], passed);
    }
}

#[tokio::test]
async fn wait_covers_element_states_network_idle_and_fn_timeout() {
    let base = start_route_server(|_, _| RouteResponse::html("200 OK", "<div id='hide'>hide</div><div id='detach'>detach</div>")).await;
    let mut d = shared_daemon("wait-more-coverage").await;
    let o = RequestOptions::default();
    d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await;
    let sel = |s: &str| req(IpcCommand::FindSelector { selector: s.into(), xpath: false, limit: 1, pierce_shadow: true }, o.clone());
    let IpcResponse::Json { value: h } = d.handle_request(sel("#hide")).await else { panic!("hide") };
    let IpcResponse::Json { value: dt } = d.handle_request(sel("#detach")).await else { panic!("detach") };
    let hide: farsite_proto::SnapshotRef = h["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    let detach: farsite_proto::SnapshotRef = dt["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    let _ = crate::common::eval_text(&mut d, &o, "setTimeout(()=>{document.body.insertAdjacentHTML('beforeend','<b id=show>shown</b>');document.querySelector('#hide').style.display='none';document.querySelector('#detach').remove();window.ready=true},80);'armed'").await;
    for (target, state) in [(hide, WaitElementState::Hidden), (detach, WaitElementState::Detached)] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Wait(WaitSpec { target: Some(target), state: Some(state), timeout_ms: 1000, ..WaitSpec::default() }), o.clone())).await else { panic!("wait") };
        assert_eq!(value["satisfied"], true);
    }
    let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Wait(WaitSpec { text: Some("shown".into()), timeout_ms: 1000, ..WaitSpec::default() }), o.clone())).await else { panic!("wait text") };
    assert_eq!(value["satisfied"], true);
    let IpcResponse::Json { value: sh } = d.handle_request(sel("#show")).await else { panic!("show") };
    let show: farsite_proto::SnapshotRef = sh["hits"][0]["ref"].as_str().unwrap().parse().unwrap();
    assert!(matches!(d.handle_request(req(IpcCommand::Wait(WaitSpec { target: Some(show), state: Some(WaitElementState::Visible), timeout_ms: 500, ..WaitSpec::default() }), o.clone())).await, IpcResponse::Json { .. }));
    for spec in [WaitSpec { network_idle: true, timeout_ms: 1000, ..WaitSpec::default() }, WaitSpec { fn_expr: Some("window.ready === true".into()), timeout_ms: 500, ..WaitSpec::default() }] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Wait(spec), o.clone())).await else { panic!("wait") };
        assert_eq!(value["satisfied"], true);
    }
    assert!(matches!(d.handle_request(req(IpcCommand::Wait(WaitSpec { fn_expr: Some("false".into()), timeout_ms: 30, ..WaitSpec::default() }), o)).await, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn crawl_respects_robots_and_allow_external_toggle() {
    let external = start_route_server(|_, _| RouteResponse::html("200 OK", "<title>External</title>")).await;
    let ext_link = external.clone();
    let base = start_route_server(move |path, _| match path {
        "/robots.txt" => RouteResponse::text("200 OK", "User-agent: *\nDisallow: /secret\n"),
        "/" => RouteResponse::html("200 OK", format!("<a href='/allowed'>allowed</a><a href='/secret'>secret</a><a href='{ext_link}/out'>external</a>")),
        "/allowed" | "/secret" => RouteResponse::html("200 OK", "<title>Visited</title>"),
        _ => RouteResponse::text("404 Not Found", "missing"),
    }).await;
    let mut d = shared_daemon("crawl-robots-origin").await;
    let o = RequestOptions::default();
    for (same_origin, respect_robots, forbidden) in [(true, true, true), (true, false, false), (false, false, false)] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Crawl { url: base.clone(), max_pages: 6, max_depth: 2, same_origin, respect_robots, format: ReadFormat::Text, rps: None }, o.clone())).await else { panic!("crawl") };
        let pages = value["pages"].to_string();
        assert_eq!(pages.contains("/secret"), !forbidden);
        assert_eq!(pages.contains(&external), !same_origin);
    }
}

#[tokio::test]
async fn read_and_extract_cover_all_formats_and_invalid_target_error() {
    let base = start_route_server(|_, _| RouteResponse::html("200 OK", "<article><h1>Report</h1><p>Article body</p><table><tr><th>Name</th><th>Count</th></tr><tr><td>Widget</td><td>3</td></tr></table></article>")).await;
    let mut d = shared_daemon("read-extract-formats").await;
    let o = RequestOptions::default();
    let IpcResponse::Map(map) = d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await else { panic!("open") };
    for format in [ReadFormat::Md, ReadFormat::Text, ReadFormat::Json] {
        let response = d.handle_request(req(IpcCommand::Read { format }, o.clone())).await;
        assert!(matches!((format, response), (ReadFormat::Json, IpcResponse::Json { .. }) | (ReadFormat::Md | ReadFormat::Text, IpcResponse::Text { .. })));
    }
    let region = map.regions[0].id;
    for format in [ExtractFormat::Md, ExtractFormat::Json, ExtractFormat::Table, ExtractFormat::Csv, ExtractFormat::Jsonl] {
        assert!(!matches!(d.handle_request(req(IpcCommand::Extract { region, format, schema: None, out: None }, o.clone())).await, IpcResponse::Error { .. }));
    }
    assert!(matches!(d.handle_request(req(IpcCommand::Extract { region: farsite_proto::RegionId(999_999), format: ExtractFormat::Md, schema: None, out: None }, o)).await, IpcResponse::Error { .. }));
}

#[tokio::test]
async fn assertions_and_wait_states_report_pass_and_failure() {
    let base = pages().await;
    let mut d = shared_daemon("assert-wait-coverage").await;
    let o = RequestOptions::default();
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: base.clone(), headed: false }, o.clone())).await, IpcResponse::Map(_)));
    for (op, passed) in [
        (AssertOp::TextRegex { pattern: "First.*page".into() }, true),
        (AssertOp::TextRegex { pattern: "missing".into() }, false),
        (AssertOp::Url { pattern: "*/".into() }, true),
        (AssertOp::Not { inner: Box::new(AssertOp::Text { needle: "absent".into() }) }, true),
    ] {
        let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Assert { op, timeout_ms: None }, o.clone())).await else { panic!("assert response") };
        assert_eq!(value["passed"], passed);
    }
    let target = find_first_ref(&mut d, &o, "First page").await;
    let IpcResponse::Json { value } = d.handle_request(req(IpcCommand::Wait(WaitSpec { target: Some(target), state: Some(WaitElementState::Visible), timeout_ms: 200, ..WaitSpec::default() }), o.clone())).await else { panic!("wait response") };
    assert_eq!(value["satisfied"], true);
    assert!(matches!(d.handle_request(req(IpcCommand::Wait(WaitSpec { fn_expr: Some("false".into()), timeout_ms: 30, ..WaitSpec::default() }), o)).await, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::SettleTimeout));
}

#[tokio::test]
async fn crawl_respects_limits_and_rejects_invalid_rates() {
    let base = pages().await;
    let mut d = shared_daemon("crawl-coverage").await;
    let o = RequestOptions::default();
    let run = |rps| IpcCommand::Crawl { url: base.clone(), max_pages: 1, max_depth: 2, same_origin: true, respect_robots: true, format: ReadFormat::Text, rps };
    let IpcResponse::Json { value } = d.handle_request(req(run(None), o.clone())).await else { panic!("crawl") };
    assert_eq!(value["pages"].as_array().map(Vec::len), Some(1));
    for rps in [Some(0.0), Some(-1.0), Some(f64::NAN)] {
        assert!(matches!(d.handle_request(req(run(rps), o.clone())).await, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::InvalidQuery));
    }
    assert!(matches!(d.handle_request(req(IpcCommand::Open { url: base, headed: false }, o.clone())).await, IpcResponse::Map(_)));
    assert!(matches!(d.handle_request(req(IpcCommand::Read { format: ReadFormat::Text }, o)).await, IpcResponse::Text { content } if content.contains("First page")));
}
