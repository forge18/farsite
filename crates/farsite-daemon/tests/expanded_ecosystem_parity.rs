//! Expanded ecosystem parity tests:
//! - Vitals, readability, links, security audit, and robots.txt crawl
//! - Response-stage JSON Merge Patch interception & route-hits counting
//! - Spatial locators & Shadow DOM piercing (`>>>`)
//! - Memory baseline diff, window controls, TOTP, and adaptive self-healing store

mod common;

use common::isolated_daemon;
use farsite_cache::AdaptiveStore;
use farsite_daemon::crawl::RobotsRules;
use farsite_daemon::vault::{generate_totp_at, vault_generate_totp, vault_set_totp};
use farsite_proto::{
    AssertOp, FindQuery, InterceptAction, InterceptStage, IpcCommand, IpcRequest, IpcResponse,
    NetOp, ReadFormat, RequestOptions, SnapshotRef, WindowOp,
};
use farsite_testkit::{RouteResponse, TestSandbox, start_route_server};

async fn spawn_fixture_server() -> String {
    start_route_server(|path, _| match path {
        "/robots.txt" => RouteResponse::text("200 OK", "User-agent: *\nDisallow: /private\nSitemap: /sitemap.xml\n"),
        "/sitemap.xml" => RouteResponse {
            status: "200 OK",
            content_type: "application/xml",
            headers: Vec::new(),
            body: "<urlset><url><loc>http://127.0.0.1/article</loc></url><url><loc>http://127.0.0.1/about</loc></url></urlset>".into(),
        },
        "/article" => RouteResponse::html(
            "200 OK",
            "<html><head><title>Article One</title></head><body>\
             <nav><a href='/nav'>Ignore Nav</a></nav>\
             <article><h1>Deep Dive</h1><p>Core engineering insights on browser engines.</p>\
             <ul><li>Fast layout</li><li>Zero Node</li></ul>\
             <a href='/about'>About Page</a> <a href='/missing'>Broken Link</a>\
             <a href='/private/secret'>Private Link</a></article>\
             <footer>Copyright footer noise</footer></body></html>",
        )
        .with_header("Access-Control-Allow-Origin", "*")
        .with_header("Access-Control-Allow-Credentials", "true"),
        "/about" => RouteResponse::html(
            "200 OK",
            "<html><head><title>About</title></head><body><main><h1>About Farsite</h1><p>Pure Rust browser runtime.</p></main></body></html>",
        )
        .with_header("Content-Security-Policy", "default-src 'self'; frame-ancestors 'none'")
        .with_header("X-Content-Type-Options", "nosniff")
        .with_header("Referrer-Policy", "no-referrer"),
        "/nav" => RouteResponse::html("200 OK", "<html><body>Nav</body></html>"),
        "/private/secret" => RouteResponse::html("200 OK", "<html><body><h1>Secret</h1><p>Should be skipped</p></body></html>"),
        "/api/user" => RouteResponse::json("200 OK", r#"{"user":"alice","role":"viewer","drop_me":1}"#),
        "/spatial" => RouteResponse::html(
            "200 OK",
            "<html><head><style>button{position:absolute;width:80px;height:30px;}#anchor{left:200px;top:200px;}#above{left:200px;top:120px;}#below{left:200px;top:280px;}#left{left:80px;top:200px;}#right{left:320px;top:200px;}</style></head><body>\
             <button id='anchor'>Anchor</button><button id='above'>AboveBtn</button><button id='below'>BelowBtn</button><button id='left'>LeftBtn</button><button id='right'>RightBtn</button></body></html>",
        ),
        "/shadow" => RouteResponse::html("200 OK", "<html><body><div id='host'></div><script>document.getElementById('host').attachShadow({mode:'open'}).innerHTML = '<button class=inner>Inside</button>';</script></body></html>"),
        _ => RouteResponse::text("404 Not Found", "not found"),
    })
    .await
}

async fn send(daemon: &mut farsite_daemon::DaemonState, sess: &str, command: IpcCommand) -> IpcResponse {
    daemon
        .handle_request(IpcRequest {
            options: RequestOptions { session: Some(sess.into()), ..RequestOptions::default() },
            command,
        })
        .await
}

#[tokio::test]
async fn vitals_readability_links_security_and_crawl_work_end_to_end() {
    let sb = TestSandbox::new("eco-read-crawl");
    let base = spawn_fixture_server().await;
    let mut daemon = isolated_daemon(&sb);

    assert!(matches!(send(&mut daemon, "s1", IpcCommand::Open { url: format!("{base}/article"), headed: false }).await, IpcResponse::Map(_)));
    let IpcResponse::Json { value: vitals } = send(&mut daemon, "s1", IpcCommand::Vitals).await else { panic!("vitals"); };
    assert!(vitals["ttfb_ms"].is_number());
    assert!(vitals["lcp_ms"].is_number() || vitals["grades"]["lcp"] == "unavailable");
    let IpcResponse::Json { value: v_assert } = send(&mut daemon, "s1", IpcCommand::Assert {
        op: AssertOp::Vitals { lcp_ms: vitals["lcp_ms"].as_f64().map(|_| 5000.0), cls: Some(0.5), inp_ms: None, fcp_ms: None, ttfb_ms: Some(5000.0) },
        timeout_ms: None,
    }).await else { panic!("assert vitals"); };
    assert_eq!(v_assert["passed"], true);

    let IpcResponse::Text { content: md } = send(&mut daemon, "s1", IpcCommand::Read { format: ReadFormat::Md }).await else { panic!("read md"); };
    assert!(md.contains("Core engineering insights") && !md.contains("Copyright footer noise"));

    let IpcResponse::Json { value: links } = send(&mut daemon, "s1", IpcCommand::Links { same_origin: true, check_broken: true, include_sitemap: true }).await else { panic!("links"); };
    assert_eq!((&links["broken_count"], &links["sitemap_count"]), (&serde_json::json!(1), &serde_json::json!(2)));

    let IpcResponse::Json { value: sec_weak } = send(&mut daemon, "s1", IpcCommand::AuditSecurity).await else { panic!("sec_weak"); };
    let findings = sec_weak["findings"].as_array().expect("findings");
    assert!(findings.iter().any(|f| f["id"] == "header-missing-csp"));
    assert!(findings.iter().any(|f| f["id"] == "cors-wildcard-with-credentials"));

    let _ = send(&mut daemon, "s2", IpcCommand::Open { url: format!("{base}/about"), headed: false }).await;
    let IpcResponse::Json { value: sec_strong } = send(&mut daemon, "s2", IpcCommand::AuditSecurity).await else { panic!("sec_strong"); };
    assert!(sec_strong["score"].as_u64().unwrap() > sec_weak["score"].as_u64().unwrap());

    let IpcResponse::Json { value: crawled } = send(&mut daemon, "s3", IpcCommand::Crawl {
        url: format!("{base}/article"), max_pages: 10, max_depth: 2, same_origin: true, respect_robots: true, format: ReadFormat::Md,
    }).await else { panic!("crawl"); };
    let urls: Vec<&str> = crawled["pages"].as_array().unwrap().iter().filter_map(|p| p["url"].as_str()).collect();
    assert!(urls.iter().any(|u| u.ends_with("/article")) && urls.iter().any(|u| u.ends_with("/about")));
    assert!(!urls.iter().any(|u| u.contains("/private")));
    assert!(!RobotsRules::parse("User-agent: *\nDisallow: /private\n", "farsite").is_allowed("/private/secret"));
}

#[tokio::test]
async fn response_intercept_patch_json_and_route_hits() {
    let sb = TestSandbox::new("eco-intercept");
    let base = spawn_fixture_server().await;
    let mut daemon = isolated_daemon(&sb);

    let _ = send(&mut daemon, "net", IpcCommand::Net {
        op: NetOp::Intercept {
            url_pattern: "*/api/user*".into(),
            action: InterceptAction::Continue,
            stage: InterceptStage::Response,
            status: 200,
            body: String::new(),
            patch_json: Some(r#"{"role":"admin","drop_me":null}"#.into()),
            replace_body: None,
            set_headers: vec![("x-patched".into(), "yes".into())],
            delay_ms: 0,
            status_override: None,
            times: None,
            method: None,
            body_contains: None,
            body_file: None,
            rewrite_url: None,
            rewrite_method: None,
            rewrite_post_data: None,
            fallback: false,
            strict_abort_unmatched: false,
        },
    }).await;
    let IpcResponse::Json { value: resp } = send(&mut daemon, "net", IpcCommand::Req {
        method: "GET".into(), url: format!("{base}/api/user"), headers: Vec::new(), data: None, assertions: Vec::new(),
    }).await else { panic!("expected req json"); };
    let body: serde_json::Value = serde_json::from_str(resp["body"].as_str().unwrap()).unwrap();
    assert_eq!((body["user"].as_str(), body["role"].as_str(), body.get("drop_me").is_none()), (Some("alice"), Some("admin"), true));

    let IpcResponse::Json { value: hits } = send(&mut daemon, "net", IpcCommand::Net {
        op: NetOp::RouteHits { url_pattern: Some("*/api/user*".into()) },
    }).await else { panic!("expected route hits"); };
    assert_eq!(hits["hits"]["*/api/user*"], 1);
}

#[tokio::test]
async fn spatial_locators_and_shadow_dom_piercing() {
    let sb = TestSandbox::new("eco-spatial-shadow");
    let base = spawn_fixture_server().await;
    let mut daemon = isolated_daemon(&sb);

    let _ = send(&mut daemon, "sp", IpcCommand::Open { url: format!("{base}/spatial"), headed: false }).await;
    let IpcResponse::Json { value: f_anchor } = send(&mut daemon, "sp", IpcCommand::Find(FindQuery { query: "Anchor".into(), ..FindQuery::default() })).await else { panic!("anchor find"); };
    let anchor_ref: SnapshotRef = f_anchor["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    for (q, want) in [
        (FindQuery { above: Some(anchor_ref), ..FindQuery::default() }, "AboveBtn"),
        (FindQuery { below: Some(anchor_ref), ..FindQuery::default() }, "BelowBtn"),
        (FindQuery { left_of: Some(anchor_ref), ..FindQuery::default() }, "LeftBtn"),
        (FindQuery { right_of: Some(anchor_ref), ..FindQuery::default() }, "RightBtn"),
    ] {
        let IpcResponse::Json { value } = send(&mut daemon, "sp", IpcCommand::Find(q)).await else { panic!("spatial find"); };
        assert_eq!(value["hits"][0]["name"], want);
    }

    let _ = send(&mut daemon, "sh", IpcCommand::Open { url: format!("{base}/shadow"), headed: false }).await;
    let IpcResponse::Json { value: sh_hits } = send(&mut daemon, "sh", IpcCommand::FindSelector {
        selector: "#host >>> button.inner".into(), xpath: false, limit: 5, pierce_shadow: true,
    }).await else { panic!("shadow selector"); };
    assert_eq!(sh_hits["hits"].as_array().unwrap().len(), 1);
    assert!(farsite_cdp::PRELOAD_SCRIPT.contains("queryShadowCombinator"));
}

#[tokio::test]
async fn memory_diff_window_controls_totp_and_adaptive_store() {
    let sb = TestSandbox::new("eco-mem-win-totp");
    let base = spawn_fixture_server().await;
    let mut daemon = isolated_daemon(&sb);

    assert_eq!(generate_totp_at("GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ", 59, 8, 30).unwrap(), "94287082");
    let vp = sb.file("vault.json");
    vault_set_totp(&vp, "mfa", "JBSWY3DPEHPK3PXP", 6, 30).unwrap();
    let code = vault_generate_totp(&vp, "mfa").unwrap();
    assert_eq!(code.code.len(), 6);
    assert!(code.code.chars().all(|c| c.is_ascii_digit()));

    let _ = send(&mut daemon, "sh", IpcCommand::Open { url: format!("{base}/shadow"), headed: false }).await;
    let _ = send(&mut daemon, "sh", IpcCommand::Memory { set_baseline: true, diff_baseline: false }).await;
    let _ = send(&mut daemon, "sh", IpcCommand::Eval { expression: "document.body.appendChild(document.createElement('span')); 'ok'".into() }).await;
    let IpcResponse::Json { value: mem_diff } = send(&mut daemon, "sh", IpcCommand::Memory { set_baseline: false, diff_baseline: true }).await else { panic!("memory diff"); };
    assert!(mem_diff["diff"]["delta_dom_nodes"].as_i64().unwrap() >= 1);

    let IpcResponse::Json { value: win_max } = send(&mut daemon, "sh", IpcCommand::Window { op: WindowOp::Maximize }).await else { panic!("win max"); };
    assert_eq!(win_max["state"], "maximized");
    let IpcResponse::Json { value: win_rect } = send(&mut daemon, "sh", IpcCommand::Window {
        op: WindowOp::SetRect { x: Some(15), y: Some(25), width: Some(900), height: Some(600) },
    }).await else { panic!("win rect"); };
    assert_eq!((win_rect["x"].as_i64(), win_rect["y"].as_i64(), win_rect["width"].as_u64(), win_rect["height"].as_u64()), (Some(15), Some(25), Some(900), Some(600)));

    let adaptive_path = sb.file("adaptive.json");
    let mut store = AdaptiveStore::load(&adaptive_path);
    let snap1: farsite_proto::PageSnapshot = serde_json::from_value(serde_json::json!({
        "engine": "chrome", "url": "https://shop.test/cart", "title": "", "generation": 1,
        "viewport": [1280, 720],
        "nodes": [
            {"id": 1, "frame_id": 0, "tag": "main", "role": "main", "opacity": 1.0, "offscreen": false, "untrusted_content": false},
            {"id": 2, "parent_id": 1, "frame_id": 0, "tag": "button", "role": "button", "name": "Buy Now",
             "attrs": [["data-testid", "checkout-cta"]], "rect": {"x": 10, "y": 10, "width": 100, "height": 40},
             "opacity": 1.0, "offscreen": false, "untrusted_content": false}
        ]
    })).unwrap();
    let graph1 = farsite_semantic::SemanticGraph::from_snapshot(&snap1, farsite_semantic::SemanticOptions::default());
    let pairs1: Vec<_> = graph1.regions().iter().map(|r| (r.summary.clone(), r.nodes.clone())).collect();
    let orig_ref = pairs1.iter().flat_map(|(_, ns)| ns.iter()).find(|n| n.role == "button").unwrap().r#ref;
    store.record_ref(&snap1.url, "cta", orig_ref, &snap1, &pairs1).unwrap();
    store.save(&adaptive_path).unwrap();

    let mut snap2 = snap1.clone();
    snap2.generation = 2;
    snap2.nodes[1].id = 3;
    snap2.nodes[1].name = Some("Complete Purchase".into());
    let graph2 = farsite_semantic::SemanticGraph::from_snapshot(&snap2, farsite_semantic::SemanticOptions::default());
    let pairs2: Vec<_> = graph2.regions().iter().map(|r| (r.summary.clone(), r.nodes.clone())).collect();
    let healed = AdaptiveStore::load(&adaptive_path).heal(&snap2.url, "cta", &snap2, &pairs2).expect("must self-heal");
    assert_eq!(healed.name.as_deref(), Some("Complete Purchase"));
    assert!(healed.reason.contains("adaptive-healed"));
}
