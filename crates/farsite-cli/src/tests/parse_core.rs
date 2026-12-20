use super::*;

#[test]
fn parse_act_click_with_global_flags() {
    let req = parse_req(&[
        "--session", "s1", "--confirm-writes", "--mask-untrusted", "--read-only-http",
        "--allow-origin", "https://example.com", "act", "@g4:e12", "click",
    ]);
    assert_eq!(req.options.engine, EngineKind::Chrome);
    assert_eq!(req.options.session.as_deref(), Some("s1"));
    assert!(req.options.confirm_writes && req.options.mask_untrusted && req.options.http_policy.read_only_http);
    assert_eq!(req.options.http_policy.allow_origins, vec!["https://example.com".to_string()]);
    assert_eq!(req.command, IpcCommand::Act { target: SnapshotRef::new(4, 12), action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None }, adaptive_key: None, });
}

#[test]
fn only_real_browser_engines_are_accepted() {
    for (name, kind) in [("chrome", EngineKind::Chrome), ("firefox", EngineKind::Firefox), ("webkit", EngineKind::Webkit)] {
        assert_eq!(parse_req(&["--engine", name, "map"]).options.engine, kind);
    }
    for removed in ["native", "auto"] {
        assert!(Cli::try_parse_from(["farsite", "--engine", removed, "map"]).is_err());
    }
}

#[test]
fn parse_fill_fields_and_reject_invalid() {
    let cli = Cli::try_parse_from(["farsite", "fill", "r2", "email=a@b.com", "pw=secret"]).unwrap();
    assert!(cli.fields.is_empty(), "fill positional args must not collide with global --fields");
    let ok = cli.to_ipc_request().unwrap();
    assert_eq!(
        ok.command,
        IpcCommand::Fill {
            form: RegionId(2),
            fields: vec![("email".into(), "a@b.com".into()), ("pw".into(), "secret".into())],
        }
    );
    let bad = Cli::try_parse_from(["farsite", "fill", "r2", "missing_equals"])
        .unwrap()
        .to_ipc_request();
    assert!(bad.is_err());
}

#[test]
fn mock_transport_compact_json_and_field_projection() {
    let out_text = run_with_transport(&Cli::try_parse_from(["farsite", "map"]).unwrap(), &MockTransport).unwrap();
    assert!(out_text.contains("Example — https://example.com [g1]"));
    assert!(out_text.contains("r1 main \"Content\" (2 interactive)"));

    let out_json = run_with_transport(&Cli::try_parse_from(["farsite", "--json", "map"]).unwrap(), &MockTransport).unwrap();
    let parsed: IpcResponse = serde_json::from_str(&out_json).unwrap();
    assert!(matches!(parsed, IpcResponse::Map(_)));

    let out_fields = run_with_transport(&Cli::try_parse_from(["farsite", "--fields", "id,label", "map"]).unwrap(), &MockTransport).unwrap();
    let val: serde_json::Value = serde_json::from_str(&out_fields).unwrap();
    assert_eq!((&val["regions"][0]["id"], &val["regions"][0]["label"]), (&serde_json::json!("r1"), &serde_json::json!("Content")));
    assert!(val["regions"][0].get("kind").is_none());
}

#[test]
fn parse_find_and_query_commands() {
    let find = parse_req(&["find", "checkout", "--role", "button", "--limit", "4"]);
    assert_eq!(
        find.command,
        IpcCommand::Find(FindQuery { query: "checkout".into(), role: Some("button".into()), region: None, limit: 4, ..FindQuery::default() })
    );
    let query = parse_req(&["query", "--include", "map,net:failed,console:error"]);
    assert_eq!(
        query.command,
        IpcCommand::Query { include: vec!["map".into(), "net:failed".into(), "console:error".into()] }
    );
}

#[test]
fn parse_shot_capture_options() {
    let shot = parse_req(&["shot", "--base64", "--format", "webp", "--quality", "70", "--max-width", "800", "--filmstrip"]);
    assert_eq!(shot.command, IpcCommand::Shot(ShotOptions { filmstrip: true, base64: true, format: ShotFormat::Webp, quality: 70, max_width: Some(800), ..ShotOptions::default() }));
}

#[test]
fn parse_inline_filmstrip_options() {
    let inline = parse_req(&["act", "@g1:e4", "click", "--filmstrip", "--shot-start", "before", "--shot-duration", "1200", "--shot-interval", "300", "--shot-out", "anim.jpg"]);
    let cap = inline.options.capture.expect("inline capture");
    assert!(cap.filmstrip && cap.start == FilmstripStart::Before);
    assert_eq!((cap.duration_ms, cap.interval_ms, cap.out.as_deref()), (Some(1200), Some(300), Some("anim.jpg")));
}

#[test]
fn parse_listen_and_inline_listen_options() {
    let listen = parse_req(&["listen", "--duration", "3000", "--out", "reply.wav", "--transcribe"]);
    assert_eq!(
        listen.command,
        IpcCommand::Listen(ListenOptions {
            duration_ms: Some(3000), out: Some("reply.wav".into()), base64: false, transcribe: true, transcribe_cmd: None,
        })
    );
    let inline = parse_req(&[
        "act", "@g1:e4", "click", "--listen", "--listen-duration", "2500", "--listen-out", "click.wav", "--transcribe",
    ]);
    let lo = inline.options.listen.expect("inline listen");
    assert_eq!((lo.duration_ms, lo.out.as_deref(), lo.transcribe), (Some(2500), Some("click.wav"), true));
}

#[test]
fn parse_diff_shot_emulate_and_os_path_normalization() {
    let mixed = parse_req(&["shot", "--out", r"artifacts\shots/../final.png"]);
    let expected = format!("artifacts{}final.png", std::path::MAIN_SEPARATOR);
    assert!(matches!(mixed.command, IpcCommand::Shot(ref so) if so.out.as_deref() == Some(expected.as_str())));

    let diff = parse_req(&["diff-shot", "base.png", "--threshold", "0.05", "--base64"]);
    assert_eq!(diff.command, IpcCommand::DiffShot { baseline: "base.png".into(), threshold: 0.05, out: None, base64: true, mask: vec![] });

    let emu = parse_req(&["--profile", "firefox", "--device", "iphone-15", "emulate", "--viewport", "393x852", "--dpr", "3"]);
    assert_eq!((emu.options.profile, emu.options.device.as_deref()), (Some(BrowserProfile::Firefox), Some("iphone-15")));
    assert!(matches!(emu.command, IpcCommand::Emulate(_)));
}

#[test]
fn parse_named_device_emulation_and_overrides() {
    let request = parse_req(&[
        "emulate", "--device", "iPhone 15", "--landscape", "true", "--dpr", "2.5", "--touch", "true",
    ]);
    let IpcCommand::Emulate(config) = request.command else { panic!("expected emulate"); };
    assert_eq!(config.device.as_deref(), Some("iPhone 15"));
    assert_eq!((config.landscape, config.dpr, config.has_touch), (Some(true), Some(2.5), Some(true)));
}

#[test]
fn parse_har_replay_options() {
    let request = parse_req(&[
        "har-replay", "trace.har", "--ignore-params", "ts,utm_*", "--scrub-pii", "--strict",
    ]);
    assert!(matches!(request.command, IpcCommand::Net { op: NetOp::ReplayHar { path, ignore_params, scrub_pii: true, strict: true } }
        if path.ends_with("trace.har") && ignore_params == ["ts", "utm_*"]));
}

#[test]
fn parse_extension_commands() {
    assert_eq!(parse_req(&["extension", "list"]).command,
        IpcCommand::Extension { op: ExtensionOp::List });
    assert_eq!(parse_req(&["extension", "eval", "1 + 1", "--target", "abc"]).command,
        IpcCommand::Extension { op: ExtensionOp::Eval { target: Some("abc".into()), expr: "1 + 1".into() } });
    assert_eq!(parse_req(&["extension", "open-popup", "abc123", "--path", "pages/popup.html"]).command,
        IpcCommand::Extension { op: ExtensionOp::OpenPopup { extension_id: "abc123".into(), path: Some("pages/popup.html".into()) } });
}

#[test]
fn parse_pointer_keyboard_and_wait_commands() {
    assert!(matches!(parse_req(&["act", "@g1:e2", "hover"]).command, IpcCommand::Act { action: ActionOp::Hover, .. }));
    assert!(matches!(parse_req(&["act", "@g1:e2", "drag-to", "@g1:e9"]).command, IpcCommand::Act { action: ActionOp::DragTo { .. }, .. }));
    assert_eq!(parse_req(&["press", "Control+a"]).command, IpcCommand::Press { key: "Control+a".into() });
    let w = parse_req(&["wait", "--any", "--url", "**/done", "--text", "Error", "--timeout", "1500"]);
    assert!(matches!(w.command, IpcCommand::Wait(ref s) if s.any && s.url.as_deref() == Some("**/done") && s.text.as_deref() == Some("Error") && s.timeout_ms == 1500));
}

#[test]
fn parse_tabs_downloads_and_clipboard() {
    assert_eq!(parse_req(&["tab", "switch", "2"]).command, IpcCommand::Tab { op: TabOp::Switch { tab: 2 } });
    assert!(matches!(parse_req(&["download", "get", "@g1:e3", "--out", "r.csv"]).command, IpcCommand::Download { op: DownloadOp::Trigger { .. } }));
    assert_eq!(parse_req(&["clipboard", "write", "abc"]).command, IpcCommand::Clipboard { op: ClipboardOp::Write { text: "abc".into() } });
}

#[test]
fn parse_devtools_commands() {
    let dom = parse_req(&["dom", "@g2:e7", "--styles", "--listeners"]);
    assert_eq!(dom.command, IpcCommand::DomInspect { target: SnapshotRef::new(2, 7), styles: true, html: false, listeners: true });
    assert_eq!(parse_req(&["eval", "document.title"]).command, IpcCommand::Eval { expression: "document.title".into() });
    assert_eq!(
        parse_req(&["storage", "local", "set", "theme", "dark"]).command,
        IpcCommand::Storage { scope: StorageScope::Local, op: StorageOp::Set { key: "theme".into(), value: "dark".into() } }
    );
    assert_eq!(parse_req(&["perf"]).command, IpcCommand::Perf);
}

#[test]
fn parse_clock_har_and_ws_commands() {
    assert_eq!(
        parse_req(&["clock", "set", "2026-01-01T00:00:00Z"]).command,
        IpcCommand::Clock { op: ClockOp::Set { timestamp_ms: 1_767_225_600_000 } }
    );
    let har = parse_req(&["net", "replay-har", "trace.har", "--ignore-params", "ts,utm_*", "--scrub-pii", "--strict"]);
    assert!(matches!(har.command, IpcCommand::Net { op: NetOp::ReplayHar { scrub_pii: true, strict: true, .. } }));
    assert_eq!(
        parse_req(&["ws", "wait", "--match", "order_ready", "--timeout", "3000"]).command,
        IpcCommand::Ws { op: WsOp::Wait { pattern: "order_ready".into(), timeout_ms: 3000 } }
    );
}

#[test]
fn parse_enterprise_flags_and_sw_block() {
    let ent = parse_req(&[
        "--proxy", "http://proxy:8080", "--proxy-bypass", "localhost,127.0.0.1",
        "--http-auth", "alice:secret", "--ignore-https-errors", "--grant", "geolocation", "sw", "block",
    ]);
    assert_eq!(ent.options.proxy.as_deref(), Some("http://proxy:8080"));
    assert_eq!(ent.options.proxy_bypass, vec!["localhost", "127.0.0.1"]);
    assert_eq!(ent.options.http_auth.as_deref(), Some("alice:secret"));
    assert!(ent.options.ignore_https_errors);
    assert_eq!(ent.options.grant_permissions, vec!["geolocation"]);
    assert_eq!(ent.command, IpcCommand::Sw { op: SwOp::Block { enabled: true } });
}

#[test]
fn parse_accessibility_and_count_assertion() {
    assert_eq!(parse_req(&["a11y", "--wcag", "aaa", "--check-pixels", "--diff"]).command, IpcCommand::A11y(A11yOptions { wcag: WcagLevel::Aaa, check_pixels: true, diff: true, check_keyboard: false }));
    assert_eq!(parse_req(&["a11y", "--check-keyboard"]).command, IpcCommand::A11y(A11yOptions { wcag: WcagLevel::Aa, check_pixels: false, diff: false, check_keyboard: true }));
    assert_eq!(parse_req(&["assert", "count", "Add to cart", "3"]).command, IpcCommand::Assert { op: AssertOp::Count { query: "Add to cart".into(), expected: 3 }, timeout_ms: None });
}

#[test]
fn parse_webauthn_command() {
    let wa = parse_req(&["--engine", "chrome", "webauthn", "add-credential", "--rp-id", "example.test", "--user-handle", "alice"]);
    assert!(matches!(wa.command, IpcCommand::WebAuthn { op: WebAuthnOp::AddCredential { ref rp_id, ref user_handle, .. } } if rp_id == "example.test" && user_handle == "alice"));
}

#[test]
fn parse_extract_schema_and_trace_commands() {
    let ext = parse_req(&["extract", "r0", "--schema", r#"{"properties":{"title":{"type":"string"}}}"#]);
    assert!(matches!(ext.command, IpcCommand::Extract { region: RegionId(0), schema: Some(_), .. }));
    let tr = parse_req(&["trace", "inspect", "run.json", "--failures"]);
    assert!(matches!(tr.command, IpcCommand::Trace { op: TraceOp::Inspect { failures_only: true, .. } }));
    let tv = parse_req(&["trace", "view", "run.json", "--out", "report.html"]);
    assert!(matches!(tv.command, IpcCommand::Trace { op: TraceOp::View { .. } }));
    let sh = parse_req(&["--fake-video", "cam.y4m", "shot", "--clip", "10,20,300,200", "--omit-background"]);
    assert!(sh.options.fake_video.is_some());
    assert_eq!(sh.command, IpcCommand::Shot(ShotOptions { clip: Some((10, 20, 300, 200)), omit_background: true, ..ShotOptions::default() }));
    let pdf = parse_req(&["pdf", "out.pdf", "--page-ranges", "1-2", "--scale", "0.75"]);
    assert_eq!(pdf.command, IpcCommand::Pdf(PdfOptions { page_ranges: Some("1-2".into()), scale: Some(0.75), ..PdfOptions::from_path("out.pdf") }));
}

#[test]
fn cli_boolean_false_overrides_true_project_config() {
    let sandbox = farsite_testkit::TestSandbox::new("cli-bool-config");
    std::fs::write(
        sandbox.file(".farsite.toml"),
        "[farsite]\nignore_https_errors = true\nmask_untrusted = true\n",
    )
    .unwrap();
    let mut cli = parse_cli(&[
        "--ignore-https-errors=false",
        "--mask-untrusted=false",
        "open",
        "https://example.com",
    ]);
    crate::config::apply_project_config_from_dir(&mut cli, sandbox.path()).unwrap();
    let request = cli.to_ipc_request().unwrap();
    assert!(!request.options.ignore_https_errors);
    assert!(!request.options.mask_untrusted);
}

#[test]
fn bare_ignore_https_errors_does_not_consume_open() {
    let request = parse_req(&["--ignore-https-errors", "open", "https://example.com"]);
    assert!(request.options.ignore_https_errors);
    assert!(matches!(request.command, IpcCommand::Open { .. }));
}
