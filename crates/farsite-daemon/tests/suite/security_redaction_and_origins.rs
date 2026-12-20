//! Positive & negative regression tests for Pass-2 security fixes:
//! - `PublicAssetCache` cookie-jar / `Vary: Cookie` isolation & offline-before-cache order
//! - `HttpPolicy` blocking `file://` & disallowed origins up front on Chrome, Firefox, and WebKit
//! - Origin matching helper (`farsite_runtime::url_origin`) for scoped `--http-auth`


use crate::common::{shared_daemon, SessionGuard};
use farsite_daemon::middleware::finalize_vault_fill_response;
use farsite_net::{NetClient, NetError, PublicAssetCache, is_cacheable_public_asset};
use farsite_proto::{
    ActionDiagnostic, ActionOp, DiagnosticCode, EngineKind, GetProp, HttpPolicy, IpcCommand,
    IpcRequest, IpcResponse, RequestOptions, SemanticDiff, SnapshotRef, TabOp,
};
use farsite_testkit::{RouteResponse, start_route_server};
use std::sync::Arc;

async fn spawn_cookie_cache_server() -> String {
    start_route_server(|path, raw| {
        let has_alice = raw.to_ascii_lowercase().contains("cookie: sid=alice");
        match path {
            "/login" => RouteResponse::text("200 OK", "ok")
                .with_header("Set-Cookie", "sid=alice; Path=/"),
            "/user.js" => RouteResponse {
                status: "200 OK",
                content_type: "application/javascript",
                headers: vec![("Cache-Control".into(), "max-age=60".into())],
                body: if has_alice { "window.USER='alice';".into() } else { "window.USER='anon';".into() },
            },
            "/public.js" => RouteResponse {
                status: "200 OK",
                content_type: "application/javascript",
                headers: vec![("Cache-Control".into(), "public, max-age=60".into())],
                body: "const x=1;".into(),
            },
            _ => RouteResponse::text("404 Not Found", ""),
        }
    })
    .await
}

#[tokio::test]
async fn asset_cache_isolates_cookie_jar_sessions_vary_and_offline() {
    let cache = Arc::new(PublicAssetCache::new());
    let base = spawn_cookie_cache_server().await;

    // Positive: `Vary: Cookie` / `Vary: Authorization` / `Vary: *` responses are never cacheable.
    assert!(!is_cacheable_public_asset(
        "GET",
        "https://app.test/a.js",
        200,
        &[],
        &[("cache-control".into(), "public, max-age=60".into()), ("vary".into(), "Cookie".into())],
        10,
    ));
    assert!(!is_cacheable_public_asset(
        "GET",
        "https://app.test/a.js",
        200,
        &[],
        &[("cache-control".into(), "public, max-age=60".into()), ("vary".into(), "*".into())],
        10,
    ));

    // Positive: Session A with reqwest cookie jar must NOT poison PublicAssetCache for Session B.
    let sess_a = NetClient::new().unwrap().with_asset_cache(Arc::clone(&cache));
    let sess_b = NetClient::new().unwrap().with_asset_cache(Arc::clone(&cache));
    sess_a.get(&format!("{base}/login")).await.unwrap();
    let a_js = sess_a.get(&format!("{base}/user.js")).await.unwrap();
    assert_eq!(a_js.text(), "window.USER='alice';");

    let b_js = sess_b.get(&format!("{base}/user.js")).await.unwrap();
    assert_eq!(b_js.text(), "window.USER='anon';", "Session B must never receive Session A's cookie-scoped JS");

    // Negative: unauthenticated public static asset caches normally, and offline mode still blocks it.
    let p1 = sess_b.get(&format!("{base}/public.js")).await.unwrap();
    assert_eq!(p1.status, 200);
    let p2 = sess_b.get(&format!("{base}/public.js")).await.unwrap();
    assert_eq!(p2.http_version, "CACHE");

    sess_b.set_offline(true);
    let off = sess_b.get(&format!("{base}/public.js")).await;
    assert!(matches!(off, Err(NetError::Offline(_))));
}

#[tokio::test]
async fn chrome_firefox_webkit_enforce_http_policy_on_file_open_and_tab_new() {
    let mut daemon = shared_daemon("sec_bridge_policy").await;
    let policy = HttpPolicy {
        allow_origins: vec!["https://trusted.example".into()],
        ..HttpPolicy::default()
    };

    // Positive: Chrome, Firefox, and WebKit all reject `file://` on Open and TabOp::New BEFORE launch.
    for engine in [EngineKind::Chrome, EngineKind::Firefox, EngineKind::Webkit] {
        for cmd in [
            IpcCommand::Open {
                url: "file:///etc/hosts".into(),
                headed: false,
            },
            IpcCommand::Tab {
                op: TabOp::New {
                    url: "https://evil.example/steal".into(),
                },
            },
        ] {
            let resp = daemon
                .handle_request(IpcRequest {
                    command: cmd,
                    options: RequestOptions {
                        session: Some(format!("pol-{engine:?}")),
                        engine,
                        http_policy: policy.clone(),
                        ..RequestOptions::default()
                    },
                })
                .await;
            let IpcResponse::Error { diagnostic } = resp else {
                panic!("expected BlockedByGuardrail for {engine:?}");
            };
            assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
        }
    }

    // Origin extraction for scoped `--http-auth` matches case-insensitively and drops path/query.
    assert_eq!(
        farsite_runtime::url_origin("HTTPS://App.Example:8443/login?next=/"),
        "https://app.example:8443"
    );
    assert_eq!(farsite_runtime::url_origin("file:///etc/passwd"), "file://");
}

async fn filled_password_input() -> (SessionGuard, farsite_proto::RegionId, IpcResponse) {
    let mut daemon = shared_daemon("sec_pw_redact").await;
    let base = start_route_server(|_, _| {
        RouteResponse::html(
            "200 OK",
            r#"<!doctype html><html><body><form>
              <input id="user" type="text" aria-label="Username" />
              <input id="pw" type="password" aria-label="Password" />
            </form></body></html>"#,
        )
    })
    .await;

    let IpcResponse::Map(map) = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
        })
        .await
    else {
        panic!("expected Map");
    };
    let r1 = map.regions[0].id;
    let IpcResponse::Zoom(z) = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Zoom { region: r1 },
        })
        .await
    else {
        panic!("expected Zoom");
    };
    let user_ref = z
        .nodes
        .iter()
        .find(|n| n.name.as_deref() == Some("Username"))
        .unwrap()
        .r#ref;
    let _ = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Act {
                target: user_ref,
                action: ActionOp::Type {
                    text: "alice".into(),
                    clear: true,
                },
                adaptive_key: None,
            },
        })
        .await;
    let IpcResponse::Zoom(z2) = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Zoom { region: r1 },
        })
        .await
    else {
        panic!("expected Zoom2");
    };
    let pw_ref2 = z2
        .nodes
        .iter()
        .find(|n| n.name.as_deref() == Some("Password"))
        .unwrap()
        .r#ref;
    let diff = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Act {
                target: pw_ref2,
                action: ActionOp::Type {
                    text: "SuperSecretVault#99".into(),
                    clear: true,
                },
                adaptive_key: None,
            },
        })
        .await;
    (daemon, r1, diff)
}

#[tokio::test]
async fn password_diff_and_zoom_redact_password_but_preserve_username() {
    let (mut daemon, r1, response) = filled_password_input().await;
    let IpcResponse::Diff { diff, .. } = response else {
        panic!("expected Diff");
    };
    assert!(
        !serde_json::to_string(&diff)
            .unwrap()
            .contains("SuperSecretVault#99")
    );

    let IpcResponse::Zoom(z3) = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Zoom { region: r1 },
        })
        .await
    else {
        panic!("expected Zoom3");
    };
    let pw_node = z3
        .nodes
        .iter()
        .find(|n| n.name.as_deref() == Some("Password"))
        .unwrap();
    let user_node = z3
        .nodes
        .iter()
        .find(|n| n.name.as_deref() == Some("Username"))
        .unwrap();
    assert_eq!(pw_node.value.as_deref(), Some("[REDACTED]"));
    assert_eq!(user_node.value.as_deref(), Some("alice"));
}

#[tokio::test]
async fn password_get_properties_are_redacted() {
    let (mut daemon, r1, _) = filled_password_input().await;
    let IpcResponse::Zoom(z3) = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Zoom { region: r1 },
        })
        .await
    else {
        panic!("expected Zoom3");
    };
    let pw_node = z3
        .nodes
        .iter()
        .find(|n| n.name.as_deref() == Some("Password"))
        .unwrap();

    let IpcResponse::Json { value: gv } = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Get {
                prop: GetProp::Value,
                target: Some(pw_node.r#ref),
            },
        })
        .await
    else {
        panic!("expected Get Value");
    };
    assert_eq!(gv["value"], "[REDACTED]");

    let IpcResponse::Json { value: ga } = daemon
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("pw".into()),
                ..Default::default()
            },
            command: IpcCommand::Get {
                prop: GetProp::Attr {
                    name: "value".into(),
                },
                target: Some(pw_node.r#ref),
            },
        })
        .await
    else {
        panic!("expected Get Attr");
    };
    assert_eq!(ga["value"], "[REDACTED]");
    assert!(farsite_runtime::PRELOAD_SCRIPT.contains("isPasswordInput"));
}

fn failed_vault_fill_diff(target: SnapshotRef) -> IpcResponse {
    IpcResponse::Diff {
        diff: SemanticDiff {
            from_gen: 1,
            to_gen: 2,
            url_changed: None,
            added: vec![],
            removed: vec![],
            updated: vec![],
            dialogs_opened: vec![],
            errors_appeared: vec![],
            focused: None,
            popup_opened: None,
            expectations: vec![],
            no_effect: false,
        },
        diagnostic: Some(ActionDiagnostic {
            code: DiagnosticCode::BlockedByGuardrail,
            message: "--expect failed".into(),
            target: Some(target),
            blocking_ref: None,
            suggested_ref: None,
        }),
    }
}

#[test]
fn vault_fill_expect_failure_propagates_blocked_diagnostic() {
    assert!(matches!(
        finalize_vault_fill_response(
            failed_vault_fill_diff(SnapshotRef::new(1, 1)),
            serde_json::json!({"filled": true})
        ),
        IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::BlockedByGuardrail
    ));
}
