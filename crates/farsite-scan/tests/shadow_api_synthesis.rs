use farsite_net::{MockRule, NetClient};
use farsite_scan::{ast_scan_cache_stats, scan_js_sources, synthesize_api_actions};

#[test]
fn ast_scan_cache_reuses_parsed_results_for_identical_bundles() {
    let unique_bundle = r#"
        async function loadCacheTest() {
            await fetch("/api/v9/cache-hit-check", { method: "POST" });
        }
    "#;
    let (hits_before, _) = ast_scan_cache_stats();
    let r1 = scan_js_sources([unique_bundle]);
    let r2 = scan_js_sources([unique_bundle]);
    let (hits_after, _) = ast_scan_cache_stats();
    assert_eq!(r1, r2);
    assert!(
        hits_after > hits_before,
        "expected AST scan cache hit on second scan of identical JS bundle"
    );
}

#[tokio::test]
async fn synthesizes_shadow_apis_from_live_network_and_js_ast_with_csrf() {
    let net = NetClient::new().unwrap();
    net.add_mock(MockRule::new(
        "/api/orders/*",
        200,
        "application/json",
        b"{\"id\":42,\"status\":\"paid\"}".to_vec(),
    ));

    // Simulate a live authenticated request carrying a CSRF header.
    net.fetch(
        "GET",
        "https://shop.example.test/api/orders/42",
        &[("X-CSRF-Token".to_string(), "csrf-live-99".to_string())],
        None,
    )
    .await
    .unwrap();

    // Also provide an inline script with an uncalled POST endpoint.
    let inline = vec![
        r#"
        async function cancel(id) {
            await fetch(`/api/orders/${id}/cancel`, { method: "POST" });
            await fetch("/api/orders/42");
        }
        "#
        .to_string(),
    ];

    let actions = synthesize_api_actions("https://shop.example.test/dashboard", &inline, &net);
    assert!(actions.len() >= 2);

    let get_order = actions
        .iter()
        .find(|a| a.method == "GET" && a.url_template == "https://shop.example.test/api/orders/:id")
        .expect("normalized GET /api/orders/:id");
    assert_eq!(get_order.source, "network");
    assert_eq!(
        get_order.csrf_header,
        Some(("X-CSRF-Token".to_string(), "csrf-live-99".to_string()))
    );

    let post_cancel = actions
        .iter()
        .find(|a| {
            a.method == "POST"
                && a.url_template == "https://shop.example.test/api/orders/:param/cancel"
        })
        .expect("static JS POST /api/orders/:param/cancel");
    assert_eq!(post_cancel.source, "js_ast");
    // Inherited live CSRF token from same origin!
    assert_eq!(
        post_cancel.csrf_header,
        Some(("X-CSRF-Token".to_string(), "csrf-live-99".to_string()))
    );
}
