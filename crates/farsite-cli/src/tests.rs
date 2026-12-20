use super::*;
use clap::Parser;
use farsite_proto::*;
use farsite_proto::{RegionKind, RegionMap, RegionSummary};

struct MockTransport;

impl DaemonTransport for MockTransport {
    fn send(&self, _request: &IpcRequest) -> Result<IpcResponse, CliError> {
        Ok(IpcResponse::Map(RegionMap {
            url: "https://example.com".into(),
            title: "Example".into(),
            generation: 1, tab_id: 0, doc_epoch: 0,
            regions: vec![RegionSummary {
                id: RegionId(1),
                kind: RegionKind::Main,
                label: Some("Content".into()),
                interactive_count: 2,
                hint: None,
            }],
            page_health: None,
        }))
    }
}

fn parse_req(args: &[&str]) -> IpcRequest {
    let mut full = vec!["farsite"];
    full.extend_from_slice(args);
    Cli::try_parse_from(full)
        .unwrap()
        .to_ipc_request()
        .unwrap()
}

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
    assert!(AGENT_SKILL_MD.contains("name: farsite") && AGENT_SKILL_MD.contains("farsite batch") && !AGENT_SKILL_MD.contains("mcp_server"));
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

#[test]
fn parse_client_identity() {
    let req = parse_req(&[
        "req",
        "GET",
        "https://app.test/api",
        "--client-cert",
        "client.pem",
        "--client-key",
        "key.pem",
    ]);
    let identity = &req.options.client_certificates[0];
    assert!(identity.origin.starts_with("https://app.test"));
    assert!(
        identity
            .cert_path
            .as_deref()
            .unwrap()
            .ends_with("client.pem")
    );
    assert!(identity.key_path.as_deref().unwrap().ends_with("key.pem"));
}

#[test]
fn parse_locator_filters() {
    let req = parse_req(&["find", "--has-text", "Ready", "--has-not-text", "Error", "--visible", "--exact", "--strict", "--last", "--level", "2", "--checked=false", "--all-nodes"]);
    let IpcCommand::Find(query) = req.command else { panic!("find"); };
    assert_eq!(query.has_text.as_deref(), Some("Ready"));
    assert_eq!(query.has_not_text.as_deref(), Some("Error"));
    assert_eq!(query.visible_only, Some(true));
    assert!(query.exact && query.strict && query.include_non_interactive);
    assert_eq!((query.nth, query.level, query.checked), (Some(-1), Some(2), Some(false)));
}

#[test]
fn parse_assertion_deadline() {
    let req = parse_req(&["assert", "class", "@g1:e2", "active", "--exact", "--timeout", "900"]);
    assert_eq!(req.options.timeout_ms, Some(900));
    assert!(matches!(req.command, IpcCommand::Assert { op: AssertOp::Class { exact: true, .. }, timeout_ms: Some(900) }));
}

#[test]
fn declarative_batch_preserves_step_flags_and_ref_variables() {
    let commands = parse_batch_input("find Save
act $last_ref click --engine firefox --dry-run --confirm-writes --expect text~Saved --frame 2 --timeout 400
").unwrap();
    let IpcCommand::BatchStep(step) = &commands[1] else { panic!("declarative step"); };
    assert_eq!(step.command["target"], "$last_ref");
    assert_eq!(step.options.engine, Some(EngineKind::Firefox));
    assert!(step.options.dry_run && step.options.confirm_writes);
    assert_eq!(step.options.expect, vec!["text~Saved"]);
    assert_eq!(step.options.frame, Some(2));
    assert_eq!(step.options.timeout_ms, Some(400));
}

#[test]
fn projection_preserves_capture_wrapped_failure() {
    let response = IpcResponse::Json { value: serde_json::json!({
        "result": {"passed": false, "detail": "assertion failed"},
        "diagnostic": {"code": "invalid_query", "message": "invalid ref"},
        "capture": {"path": "shot.png"},
    }) };
    assert_eq!(format_response(&response, false), format_response(&response, true));
    let rendered = format_response_with_fields(&response, true, &["ref".into()]);
    let projected: serde_json::Value = serde_json::from_str(&rendered).unwrap();
    assert_eq!(projected["status"], "json");
    assert_eq!(projected["value"]["result"]["passed"], false);
    assert_eq!(projected["value"]["diagnostic"]["code"], "invalid_query");
    assert_eq!(projected["value"]["diagnostic"]["message"], "invalid ref");
    assert!(projected["value"].get("capture").is_none());
}


#[test]
fn inline_capture_errors_keep_json_envelope_with_projected_fields() {
    let cli = Cli::try_parse_from(["farsite", "--shot", "--fields", "ref", "map"]).unwrap();
    let response = IpcResponse::Error {
        diagnostic: ActionDiagnostic {
            code: DiagnosticCode::InvalidQuery,
            message: "invalid target".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        },
    };
    let out: serde_json::Value = serde_json::from_str(&cli.format_response(&response)).unwrap();
    assert_eq!(out["status"], "error");
    assert_eq!(out["diagnostic"]["code"], "INVALID_QUERY");
    assert_eq!(out["diagnostic"]["message"], "invalid target");
    let response = IpcResponse::Json { value: serde_json::json!({"count": 12}) };
    let out: serde_json::Value = serde_json::from_str(&cli.format_response(&response)).unwrap();
    assert_eq!(out, serde_json::json!({"status": "json", "value": {}}));
}

#[test]
fn field_projection_keeps_outcomes_and_drops_unmatched_scalar_arrays() {
    let response = IpcResponse::Json { value: serde_json::json!({
        "ok": true, "status": "complete", "noise": [1, "secret"],
        "hits": [{"ref": "@g1:e2", "text": "noise"}, "unrelated", {"text": "noise"}]
    }) };
    let output = format_response_with_fields(&response, false, &["ref".into()]);
    let value: serde_json::Value = serde_json::from_str(&output).unwrap();
    assert_eq!(value["status"], "json");
    assert_eq!(value["value"]["ok"], true);
    assert_eq!(value["value"]["status"], "complete");
    assert_eq!(value["value"]["hits"], serde_json::json!([{"ref": "@g1:e2"}]));
    assert!(value["value"].get("noise").is_none());
}

#[test]
fn selector_flags_cannot_silently_drop_semantic_filters() {
    for args in [
        vec!["find", "--css", "button", "--role", "button"],
        vec!["find", "--xpath", "//button", "--strict"],
        vec!["find", "--css", "button", "--xpath", "//button"],
        vec!["find", "--css", "button", "--selected=false"],
    ] {
        let cli = Cli::try_parse_from(std::iter::once("farsite").chain(args)).unwrap();
        assert!(matches!(cli.to_ipc_request(), Err(CliError::InvalidArgument(_))));
    }
}

#[test]
fn timestamps_validate_calendar_and_scale_fractional_seconds() {
    use crate::batch::parse_timestamp_ms;
    for (raw, ms) in [("1970-01-01T00:00:00.1Z", 100), ("1970-01-01T00:00:00.05Z", 50),
        ("1970-01-01T00:00:00.1234Z", 123)] {
        assert_eq!(parse_timestamp_ms(raw).unwrap(), ms);
    }
    assert!(parse_timestamp_ms("2000-02-29").is_ok());
    for raw in ["1900-02-29", "2024-04-31", "2024-00-01", "2024-01-00",
        "2024-01-01T24:00:00", "2024-01-01T00:60:00", "2024-01-01T00:00:60",
        "2024-01-01T00:00:abc", "2024-01-01T00:00:00."] {
        assert!(parse_timestamp_ms(raw).is_err(), "{raw}");
    }
}

#[test]
fn batch_preserves_empty_quoted_values_and_step_options() {
    let commands = parse_batch_input(r#"--session demo --proxy http://localhost:8080 --mask-untrusted --allow-origin https://app.test --block-origin blocked.test --read-only-http --storage-state "C:\Users\me\auth.json" act @g1:e2 type """#).unwrap();
    let IpcCommand::BatchStep(step) = &commands[0] else { panic!("batch step") };
    assert_eq!(step.options.session.as_deref(), Some("demo"));
    assert_eq!(step.options.proxy.as_deref(), Some("http://localhost:8080"));
    assert!(step.options.mask_untrusted && step.options.http_policy.read_only_http);
    assert_eq!(step.options.http_policy.allow_origins, ["https://app.test"]);
    assert_eq!(step.options.http_policy.block_origins, ["blocked.test"]);
    assert_eq!(step.options.state_path.as_deref(), Some(&*crate::batch::norm_path(r"C:\Users\me\auth.json")));
    assert_eq!(step.command["action"]["text"], "");
    assert!(parse_batch_input("find \"unfinished").is_err());
    let open = parse_batch_input(r#"open https://app.test --state "C:\Users\me\auth.json""#).unwrap();
    let IpcCommand::BatchStep(step) = &open[0] else { panic!("open step") };
    assert_eq!(step.options.state_path.as_deref(), Some(&*crate::batch::norm_path(r"C:\Users\me\auth.json")));
}

#[test]
fn accessible_assertions_parse_to_typed_operations() {
    let name = parse_req(&["assert", "accessible-name", "@g1:e2", "Save draft"]);
    assert!(matches!(name.command, IpcCommand::Assert {
        op: AssertOp::AccessibleName { expected, .. }, ..
    } if expected == "Save draft"));
    let description = parse_req(&["assert", "accessible-description", "@g1:e2", "Saved locally"]);
    assert!(matches!(description.command, IpcCommand::Assert {
        op: AssertOp::AccessibleDescription { expected, .. }, ..
    } if expected == "Saved locally"));
}

#[test]
fn batch_global_engine_flags_keep_commands_and_output_paths() {
    let list = parse_batch_input("session list --engine chrome").unwrap();
    let IpcCommand::BatchStep(step) = &list[0] else { panic!("batch step") };
    assert_eq!(step.options.engine, Some(EngineKind::Chrome));
    assert_eq!(step.command["type"], "session_list");
    let shot = parse_batch_input("shot --out b.png --engine chrome").unwrap();
    let IpcCommand::BatchStep(step) = &shot[0] else { panic!("batch step") };
    assert_eq!(step.options.engine, Some(EngineKind::Chrome));
    assert_eq!(step.command["out"], "b.png");
}

#[test]
fn parse_handoff_wait_and_collect_commands() {
    assert!(matches!(parse_req(&["handoff", "--until-url", "**/home", "--keep-headed", "--save-state", "s.json"]).command, IpcCommand::Handoff { until_url: Some(_), wait_ready: true, return_headless: false, save_state: Some(_), .. }));
    assert!(matches!(parse_req(&["wait", "--region", "r3", "--changed", "--settle", "500"]).command, IpcCommand::Wait(w) if w.region == Some(RegionId(3)) && w.changed && w.settle_ms == 500));
    assert!(matches!(parse_req(&["collect", "r2", "--out", "rows.csv", "--format", "csv"]).command, IpcCommand::Collect { list: RegionId(2), out: Some(_), format: Some(farsite_proto::ExportFormat::Csv), .. }));
}

#[test]
fn parse_popup_and_agent_workflow_options() {
    let pop = parse_req(&["act", "@g1:e2", "--wait-popup", "--popup-timeout", "8000", "click"]);
    assert!(pop.options.wait_popup && pop.options.popup_timeout_ms == Some(8000));
    assert!(matches!(parse_req(&["audit-ui", "--no-contrast"]).command, IpcCommand::AuditUi { check_contrast: false }));
    assert!(matches!(parse_req(&["diff-shot", "base.png", "--mask", "@g1:e5"]).command, IpcCommand::DiffShot { mask, .. } if mask.len() == 1));
    assert!(matches!(parse_req(&["cassette", "replay", "api.json", "--passthrough"]).command, IpcCommand::Cassette { op: farsite_proto::CassetteOp::Replay { strict: false, .. } }));
}

#[test]
fn download_wait_and_recipe_export_parse_their_contracts() {
    assert!(matches!(parse_req(&["download", "wait", "--out", "file.bin", "--timeout", "4000"]).command,
        IpcCommand::Download { op: DownloadOp::Wait { timeout_ms: 4000, out: Some(path) } } if path.ends_with("file.bin")));
    for (format, expected) in [("playwright", RecipeExportFormat::Playwright), ("shell", RecipeExportFormat::Shell)] {
        assert_eq!(parse_req(&["export", "--recipe", "flow.ts", "--format", format]).command,
            IpcCommand::ExportRecipe { path: "flow.ts".into(), format: expected });
    }
}

fn response_exit_code(cli: &Cli, response: IpcResponse) -> i32 {
    struct Respond(IpcResponse);
    impl DaemonTransport for Respond {
        fn send(&self, _: &IpcRequest) -> Result<IpcResponse, CliError> { Ok(self.0.clone()) }
    }
    run_with_transport_status(cli, &Respond(response)).unwrap().exit_code
}

#[test]
fn open_and_expectation_failures_have_distinct_exit_codes() {
    let open = Cli::try_parse_from(["farsite", "open", "https://example.test"]).unwrap();
    let expect = Cli::try_parse_from(["farsite", "--expect", "text~missing", "open", "https://example.test"]).unwrap();
    assert_eq!(response_exit_code(&open, IpcResponse::Json { value: serde_json::json!({"ok": true}) }), 0);
    assert_eq!(response_exit_code(&expect, IpcResponse::Json { value: serde_json::json!({"expectations": [{"passed": false}]}) }), 1);
}

#[test]
fn assertion_failures_keep_distinct_exit_codes() {
    let open = Cli::try_parse_from(["farsite", "open", "https://example.test"]).unwrap();
    let assert = Cli::try_parse_from(["farsite", "assert", "text", "ready"]).unwrap();
    let error = || IpcResponse::Error { diagnostic: ActionDiagnostic { code: DiagnosticCode::Detached, message: "failed".into(), target: None, blocking_ref: None, suggested_ref: None } };
    assert_eq!(response_exit_code(&open, error()), 1);
    assert_eq!(response_exit_code(&assert, error()), 2);
    assert_eq!(response_exit_code(&assert, IpcResponse::Json { value: serde_json::json!({"passed": false}) }), 1);
}


#[test]
fn eval_file_is_read_and_missing_source_is_rejected() {
    let sandbox = farsite_testkit::TestSandbox::new("cli-eval");
    let path = sandbox.file("source.js");
    std::fs::write(&path, "document.title").unwrap();
    let cli = Cli::try_parse_from(["farsite", "eval", "--file", path.to_str().unwrap()]).unwrap();
    assert_eq!(cli.to_ipc_request().unwrap().command, IpcCommand::Eval { expression: "document.title".into() });
    let missing = Cli::try_parse_from(["farsite", "eval"]).unwrap();
    assert!(matches!(missing.to_ipc_request(), Err(CliError::InvalidArgument(_))));
    let absent_file = Cli::try_parse_from(["farsite", "eval", "--file", sandbox.file("missing.js").to_str().unwrap()]).unwrap();
    assert!(matches!(absent_file.to_ipc_request(), Err(CliError::InvalidArgument(_))));
    assert!(matches!(Cli::try_parse_from(["farsite", "eval", "-"]).unwrap().command,
        Commands::Eval { expression: Some(ref source), file: None } if source == "-"));
}

#[test]
fn fields_output_keeps_json_budget_envelope() {
    let cli = Cli::try_parse_from(["farsite", "--fields", "status", "--max-bytes", "1", "map"]).unwrap();
    let output = cli.format_response(&IpcResponse::Text { content: "ready".into() });
    assert_eq!(serde_json::from_str::<serde_json::Value>(&output).unwrap()["truncated"], true);
}
