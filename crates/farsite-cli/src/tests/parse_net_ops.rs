use super::*;

#[test]
fn parse_connect_profile_frame_and_selectors() {
    let conn = parse_req(&["--connect", "http://127.0.0.1:9222", "--profile-dir", "./profiles/work", "--frame", "2", "find", "--css", "button.primary"]);
    assert_eq!((conn.options.connect.as_deref(), conn.options.frame), (Some("http://127.0.0.1:9222"), Some(2)));
    assert!(conn.options.profile_dir.is_some());
    assert_eq!(conn.command, IpcCommand::FindSelector { selector: "button.primary".into(), xpath: false, limit: 8, pierce_shadow: true, });
    assert_eq!(
        parse_req(&["find", "--xpath", "//button[@id='ok']"]).command,
        IpcCommand::FindSelector { selector: "//button[@id='ok']".into(), xpath: true, limit: 8, pierce_shadow: true, }
    );
}

#[test]
fn parse_request_interception() {
    let inter = parse_req(&["net", "intercept", "*/api/*", "--action", "continue", "--set-header", "X-Test:1", "--delay-ms", "25"]);
    assert!(matches!(inter.command, IpcCommand::Net { op: NetOp::Intercept { action: InterceptAction::Continue, delay_ms: 25, .. } }));
}

#[test]
fn parse_install_and_session_detach() {
    assert_eq!(parse_req(&["install", "--list"]).command, IpcCommand::InstallList);
    assert_eq!(parse_req(&["session", "detach", "ext"]).command, IpcCommand::SessionDetach { name: Some("ext".into()) });
}

#[test]
fn parse_batch_input_and_embedded_skill() {
    let batch = parse_batch_input("open https://example.com\n# comment\nframes\nfind --css \"h1\"\n").unwrap();
    assert_eq!(batch.len(), 3);
    assert!(matches!(&batch[0], IpcCommand::BatchStep(step) if step.command["type"] == "open"));
    assert!(matches!(&batch[1], IpcCommand::BatchStep(step) if step.command["type"] == "frames"));
    assert!(AGENT_SKILL_MD.contains("name: farsite-web") && AGENT_SKILL_MD.contains("farsite-web batch") && !AGENT_SKILL_MD.contains("mcp_server"));
}

#[test]
fn parse_webkit_and_network_commands() {
    assert_eq!(parse_req(&["--engine", "webkit", "open", "https://example.com"]).options.engine, EngineKind::Webkit);
    assert!(matches!(parse_req(&["net", "route-list"]).command, IpcCommand::Net { op: NetOp::RouteList }));
    assert!(matches!(parse_req(&["net", "unroute", "*/api/*"]).command, IpcCommand::Net { op: NetOp::Unroute { url_pattern: Some(_) } }));
    assert!(matches!(parse_req(&["net", "inspect", "3"]).command, IpcCommand::Net { op: NetOp::Inspect { request_id: 3 } }));
}

#[test]
fn parse_storage_and_assertion_commands() {
    assert!(matches!(parse_req(&["storage", "cookies", "delete", "sid"]).command, IpcCommand::Storage { op: StorageOp::Delete { .. }, .. }));
    assert!(matches!(parse_req(&["assert", "--not", "title", "*Error*"]).command, IpcCommand::Assert { op: AssertOp::Not { .. }, .. }));
    assert!(matches!(parse_req(&["get", "title"]).command, IpcCommand::Get { prop: GetProp::Title, target: None }));
    assert!(matches!(parse_req(&["is", "visible", "@g1:e2"]).command, IpcCommand::Is { state: IsState::Visible, .. }));
}

#[test]
fn parse_input_frame_and_session_commands() {
    assert!(matches!(parse_req(&["mouse", "move", "10", "20"]).command, IpcCommand::Mouse { op: MouseOp::Move { .. } }));
    assert!(matches!(parse_req(&["scroll", "up", "250"]).command, IpcCommand::ScrollPage { dx: 0, dy: -250, target: None }));
    assert!(matches!(parse_req(&["frame", "switch", "1"]).command, IpcCommand::Frame { op: FrameOp::Switch { frame_id: 1 } }));
    assert!(matches!(parse_req(&["vault", "list"]).command, IpcCommand::Vault { op: VaultOp::List }));
    assert!(matches!(parse_req(&["coverage", "stop"]).command, IpcCommand::Coverage { op: CoverageOp::Stop }));
    assert_eq!(parse_req(&["session", "list"]).command, IpcCommand::SessionList { owner: None });
    assert_eq!(parse_req(&["session", "close-all"]).command, IpcCommand::SessionCloseAll);
}

#[test]
fn parse_pdf_emulation_shot_and_wait_commands() {
    assert!(matches!(parse_req(&["pdf", "out.pdf", "--format", "A4", "--landscape", "--margin", "12mm"]).command, IpcCommand::Pdf(p) if p.landscape && p.format.as_deref() == Some("A4")));
    assert!(matches!(parse_req(&["emulate", "--media", "print", "--cpu-throttle", "4", "--clear-permissions"]).command, IpcCommand::Emulate(e) if e.clear_permissions && e.media.as_deref() == Some("print") && e.cpu_throttle == Some(4.0)));
    assert!(matches!(parse_req(&["shot", "--mask", "@g1:e3", "--animations", "disabled"]).command, IpcCommand::Shot(s) if s.disable_animations && s.mask.len() == 1));
    assert!(matches!(parse_req(&["wait", "--request", "*/api/*", "--response", "*/api/*", "--status", "200"]).command, IpcCommand::Wait(w) if w.response_status == Some(200)));
}

#[test]
fn parse_vitals_reading_and_security_commands() {
    assert_eq!(parse_req(&["vitals"]).command, IpcCommand::Vitals);
    assert!(matches!(parse_req(&["assert", "vitals", "--lcp-ms", "2500", "--cls", "0.1", "--ttfb-ms", "500"]).command, IpcCommand::Assert { op: AssertOp::Vitals { lcp_ms: Some(2500.0), cls: Some(0.1), ttfb_ms: Some(500.0), .. }, .. }));
    assert!(matches!(parse_req(&["read", "--format", "json"]).command, IpcCommand::Read { format: ReadFormat::Json }));
    assert!(matches!(parse_req(&["links", "--same-origin", "--check-broken", "--sitemap"]).command, IpcCommand::Links { same_origin: true, check_broken: true, include_sitemap: true }));
    assert_eq!(parse_req(&["audit-security"]).command, IpcCommand::AuditSecurity);
}

#[test]
fn parse_interception_and_route_hit_commands() {
    assert!(matches!(parse_req(&["net", "intercept", "*/api/*", "--stage", "response", "--patch-json", "{\"ok\":true}", "--replace-body", "hi"]).command, IpcCommand::Net { op: NetOp::Intercept { stage: InterceptStage::Response, patch_json: Some(_), replace_body: Some(_), .. } }));
    assert!(matches!(parse_req(&["net", "route-hits", "*/api/*"]).command, IpcCommand::Net { op: NetOp::RouteHits { url_pattern: Some(_) } }));
    assert!(matches!(parse_req(&["assert", "route-hits", "*/api/*", "2"]).command, IpcCommand::Assert { op: AssertOp::RouteHits { expected: 2, .. }, .. }));
}

#[test]
fn parse_vault_totp_commands() {
    assert!(matches!(parse_req(&["vault", "set-totp", "2fa", "JBSWY3DPEHPK3PXP", "--digits", "6", "--period", "30"]).command, IpcCommand::Vault { op: VaultOp::SetTotp { digits: 6, period: 30, .. } }));
    assert!(matches!(parse_req(&["vault", "fill-totp", "2fa", "@g1:e2"]).command, IpcCommand::Vault { op: VaultOp::FillTotp { .. } }));
}

#[test]
fn parse_adaptive_find_and_action_commands() {
    assert!(matches!(parse_req(&["find", "Save", "--below", "@g1:e2", "--right-of", "@g1:e3", "--near", "@g1:e4", "--near-px", "80", "--adaptive", "save_btn"]).command, IpcCommand::Find(q) if q.below.is_some() && q.right_of.is_some() && q.near_px == Some(80) && q.adaptive_key.as_deref() == Some("save_btn")));
    assert!(matches!(parse_req(&["find", "--css", "my-card >>> button", "--no-pierce-shadow"]).command, IpcCommand::FindSelector { pierce_shadow: false, .. }));
    assert!(matches!(parse_req(&["act", "@g1:e2", "--adaptive", "submit_btn", "click"]).command, IpcCommand::Act { adaptive_key: Some(_), .. }));
}

#[test]
fn parse_memory_crawl_and_window_commands() {
    assert!(matches!(parse_req(&["memory", "--set-baseline", "--diff-baseline"]).command, IpcCommand::Memory { set_baseline: true, diff_baseline: true }));
    assert!(matches!(parse_req(&["crawl", "https://example.com", "--max-pages", "5", "--max-depth", "1"]).command, IpcCommand::Crawl { max_pages: 5, max_depth: 1, same_origin: true, respect_robots: true, .. }));
    assert!(matches!(parse_req(&["window", "maximize"]).command, IpcCommand::Window { op: WindowOp::Maximize }));
    assert!(matches!(parse_req(&["window", "rect", "--x", "10", "--y", "20", "--width", "1024", "--height", "768"]).command, IpcCommand::Window { op: WindowOp::SetRect { x: Some(10), y: Some(20), width: Some(1024), height: Some(768) } }));
}

#[test]
fn parse_reliability_and_probe_commands() {
    let act = parse_req(&["--expect", "url~/done", "--expect", "text~Saved", "act", "@g1:e2", "click"]);
    assert_eq!(act.options.expect, vec!["url~/done", "text~Saved"]);
    assert!(matches!(parse_req(&["vault", "set", "pw", "s3cr3t", "--origin", "https://app.example.com"]).command, IpcCommand::Vault { op: VaultOp::Set { origin: Some(ref o), .. } } if o == "https://app.example.com"));
    assert!(matches!(parse_req(&["vault", "set-totp", "2fa", "JBSWY3DPEHPK3PXP", "--origin", "https://app.example.com"]).command, IpcCommand::Vault { op: VaultOp::SetTotp { origin: Some(ref o), .. } } if o == "https://app.example.com"));
    assert!(matches!(parse_req(&["probe", "@g1:e2", "@g1:e5", "--padding", "12", "--base64"]).command, IpcCommand::Probe(ProbeOp::Refs { ref refs, padding: 12, base64: true, .. }) if refs.len() == 2));
    assert!(matches!(parse_req(&["probe", "--at", "120,240"]).command, IpcCommand::Probe(ProbeOp::Point { x, y }) if x == 120.0 && y == 240.0));
    assert!(matches!(parse_req(&["probe", "--box", "10,20,300,150"]).command, IpcCommand::Probe(ProbeOp::Box { x, y, width, height }) if x == 10.0 && y == 20.0 && width == 300.0 && height == 150.0));
    assert!(matches!(parse_req(&["query", "--include", "map,health"]).command, IpcCommand::Query { ref include } if include == &["map", "health"]));
}

#[test]
fn parse_target_attachment_and_scene_commands() {
    assert_eq!(parse_req(&["targets"]).command, IpcCommand::Targets);
    assert!(matches!(parse_req(&["attach-target", "TGT-1"]).command, IpcCommand::AttachTarget { target: Some(ref t), url_match: None } if t == "TGT-1"));
    assert!(matches!(parse_req(&["connect-target", "--url-match", "localhost:3000"]).command, IpcCommand::AttachTarget { target: None, url_match: Some(ref u) } if u == "localhost:3000"));
    assert!(matches!(parse_req(&["scene", "@g1:e2", "--limit", "40"]).command, IpcCommand::Scene { target: Some(_), limit: 40 }));
}

#[test]
fn parse_clock_and_scoped_storage_commands() {
    assert!(matches!(parse_req(&["clock", "step", "5", "--fps", "30"]).command, IpcCommand::Clock { op: ClockOp::Step { frames: 5, fps: 30 } }));
    assert!(matches!(parse_req(&["scroll", "down", "180", "--ref", "@g1:e4"]).command, IpcCommand::ScrollPage { dx: 0, dy: 180, target: Some(_) }));
    assert!(matches!(parse_req(&["storage", "indexeddb", "list"]).command, IpcCommand::Storage { scope: StorageScope::IndexedDb, op: StorageOp::List }));
    assert!(matches!(parse_req(&["storage", "cache", "clear"]).command, IpcCommand::Storage { scope: StorageScope::CacheStorage, op: StorageOp::Clear }));
}

#[test]
fn parse_touch_gestures() {
    assert_eq!(
        parse_req(&["touch", "tap", "20", "30"]).command,
        IpcCommand::Touch { op: TouchOp::Tap { x: 20.0, y: 30.0 } }
    );
    assert_eq!(
        parse_req(&["touch", "pinch", "100", "200", "--start-distance", "80",
            "--end-distance", "160", "--steps", "12", "--angle", "-30"]).command,
        IpcCommand::Touch { op: TouchOp::Pinch { x: 100.0, y: 200.0, start_distance: 80.0,
            end_distance: 160.0, steps: 12, angle_deg: -30.0 } }
    );
}

#[test]
fn parse_file_chooser_commands() {
    let paths = ["alpha.txt", "beta.txt"];
    assert_eq!(
        parse_req(&["file-chooser", "set", paths[0], paths[1]]).command,
        IpcCommand::FileChooser { op: FileChooserOp::Set {
            paths: paths.iter().map(|p| crate::batch::norm_path(p)).collect(),
        } }
    );
    assert_eq!(parse_req(&["file-chooser", "clear"]).command, IpcCommand::FileChooser { op: FileChooserOp::Clear });
    assert_eq!(parse_req(&["file-chooser", "status"]).command, IpcCommand::FileChooser { op: FileChooserOp::Status });
}

#[test]
fn parse_mouse_click_options() {
    assert_eq!(
        parse_req(&["mouse", "click", "10", "20", "--button", "right", "--count", "2", "--modifiers", "Shift,Meta"]).command,
        IpcCommand::Mouse { op: MouseOp::Click { x: 10.0, y: 20.0, button: "right".into(),
            click_count: 2, modifiers: vec!["Shift".into(), "Meta".into()] } }
    );
    assert_eq!(
        parse_req(&["mouse", "dblclick", "15", "25"]).command,
        IpcCommand::Mouse { op: MouseOp::DoubleClick { x: 15.0, y: 25.0, button: "left".into() } }
    );
}

#[test]
fn parse_click_action_options() {
    let target = SnapshotRef::new(4, 12);
    assert_eq!(parse_req(&["act", "@g4:e12", "click", "--force", "--trial", "--modifiers", "Shift,Meta", "--button", "middle", "--click-count", "3"]).command,
        IpcCommand::Act { target, adaptive_key: None, action: ActionOp::Click { modifiers: vec!["Shift".into(), "Meta".into()], force: true, trial: true, button: Some("middle".into()), click_count: Some(3) } });
}

#[test]
fn parse_coordinate_click_options() {
    let target = SnapshotRef::new(4, 12);
    assert_eq!(parse_req(&["act", "@g4:e12", "click", "--x", "3", "--y", "4", "--trial"]).command,
        IpcCommand::Act { target, adaptive_key: None, action: ActionOp::ClickAt { x: 3.0, y: 4.0, modifiers: vec![], force: false, trial: true, button: None, click_count: None } });
}

#[test]
fn reject_half_coordinate_click() {
    for flag in ["--x", "--y"] {
        let error = Cli::try_parse_from(["farsite", "act", "@g4:e12", "click", flag, "10"])
            .unwrap().to_ipc_request().unwrap_err();
        assert!(error.to_string().contains("--x and --y must be supplied together"));
    }
}

#[test]
fn parse_single_and_multiple_select_values() {
    let target = SnapshotRef::new(4, 12);
    assert_eq!(
        parse_req(&["act", "@g4:e12", "select", "a"]).command,
        IpcCommand::Act { target, adaptive_key: None, action: ActionOp::Select { value: "a".into() } }
    );
    assert_eq!(
        parse_req(&["act", "@g4:e12", "select", "a", "b"]).command,
        IpcCommand::Act { target, adaptive_key: None, action: ActionOp::SelectMultiple { values: vec!["a".into(), "b".into()] } }
    );
}

#[test]
fn parse_emulate_grants() {
    let request = parse_req(&["emulate", "--grant", "geolocation", "--grant", "notifications"]);
    let IpcCommand::Emulate(config) = request.command else { panic!("expected emulate"); };
    assert_eq!(config.grant_permissions, ["geolocation", "notifications"]);
}

#[test]
fn reject_invalid_scroll_direction_and_scope_find() {
    let error = Cli::try_parse_from(["farsite", "scroll", "sideways"]).unwrap().to_ipc_request().unwrap_err();
    assert!(error.to_string().contains("invalid scroll direction"));
    let request = parse_req(&["--frame", "7", "find", "checkout"]);
    assert!(matches!(request.command, IpcCommand::Find(FindQuery { frame_id: Some(7), .. })));
}

// Ensure raw protocol methods and typed storage operations reach IPC unchanged.
#[test]
fn parse_raw_protocol_commands() {
    let cdp = parse_req(&["cdp", "Network.enable", "{}"]);
    assert_eq!(
        cdp.command,
        IpcCommand::Cdp {
            method: "Network.enable".into(),
            params: serde_json::json!({})
        }
    );
    let bidi = parse_req(&["bidi", "script.getRealms"]);
    assert_eq!(bidi.options.engine, EngineKind::Firefox);
    assert_eq!(
        bidi.command,
        IpcCommand::Bidi {
            method: "script.getRealms".into(),
            params: serde_json::json!({})
        }
    );
    assert_eq!(parse_req(&["workers"]).command, IpcCommand::Workers);
    assert!(matches!(
        parse_req(&["worker-eval", "realm-1", "self.name"]).command,
        IpcCommand::WorkerEval { .. }
    ));
}

#[test]
fn parse_storage_commands() {
    assert!(
        matches!(parse_req(&["storage", "indexeddb", "get", "db", "store", "42"]).command,
        IpcCommand::Storage { op: StorageOp::IndexedDb { operation: IndexedDbOp::Get { key, .. } }, .. }
        if key == serde_json::json!(42))
    );
    assert!(matches!(
        parse_req(&["storage", "cache", "inspect", "cache-v1"]).command,
        IpcCommand::Storage {
            op: StorageOp::CacheStorage {
                operation: CacheStorageOp::Inspect { .. }
            },
            ..
        }
    ));
}

#[test]
fn parse_route_options() {
    let route = parse_req(&[
        "route",
        "*/api/*",
        "--times",
        "2",
        "--method",
        "POST",
        "--body-contains",
        "needle",
        "--body-file",
        "body.json",
        "--rewrite-url",
        "/other",
        "--rewrite-method",
        "PUT",
        "--rewrite-post-data",
        "data",
        "--fallback",
    ]);
    assert!(matches!(
        route.command,
        IpcCommand::Net {
            op: NetOp::Intercept {
                times: Some(2),
                method: Some(_),
                body_contains: Some(_),
                body_file: Some(_),
                rewrite_url: Some(_),
                rewrite_method: Some(_),
                rewrite_post_data: Some(_),
                fallback: true,
                ..
            }
        }
    ));
}
