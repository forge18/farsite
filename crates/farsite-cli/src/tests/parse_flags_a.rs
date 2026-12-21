use super::*;

#[test]
fn audio_flags_convert_into_request_options() {
    let req = parse_req(&["--fake-audio", "voice.wav", "listen", "--transcribe"]);
    assert_eq!(req.options.fake_audio.as_deref(), Some("voice.wav"));
    assert!(matches!(req.command, IpcCommand::Listen(ListenOptions { transcribe: true, .. })));
    assert!(Cli::try_parse_from(["farsite", "--confidence", "bad", "listen"]).is_err());
}

#[test]
fn mobile_user_agent_and_geo_flags_convert() {
    let req = parse_req(&["emulate", "--mobile", "true", "--ua", "Agent/1", "--geo", "1,2"]);
    assert!(matches!(req.command, IpcCommand::Emulate(e) if e.is_mobile == Some(true) && e.user_agent.as_deref() == Some("Agent/1") && e.geolocation.is_some()));
}

#[test]
fn screenshot_pdf_flags_parse_and_reject_bad_ranges() {
    let shot = parse_req(&["shot", "--quality", "70", "--animations", "disabled", "--stdout"]);
    assert!(matches!(shot.command, IpcCommand::Shot(ShotOptions { quality: 70, disable_animations: true, stdout: true, .. })));
    let pdf = parse_req(&["pdf", "out.pdf", "--landscape", "--page-ranges", "1-3", "--scale", "0.75"]);
    assert!(matches!(pdf.command, IpcCommand::Pdf(PdfOptions { landscape: true, scale: Some(v), .. }) if v == 0.75));
    assert!(Cli::try_parse_from(["farsite", "shot", "--quality", "bad"]).is_err());
}

#[test]
fn inline_capture_and_listen_options_are_preserved() {
    let req = parse_req(&["--shot", "--shot-start", "before", "--shot-out", "a.png", "--listen", "--listen-duration", "1000", "--listen-out", "a.wav", "eval", "true"]);
    assert_eq!(req.options.capture.unwrap().out.as_deref(), Some("a.png"));
    let listen = req.options.listen.unwrap();
    assert_eq!(listen.duration_ms, Some(1000));
    assert_eq!(listen.out.as_deref(), Some("a.wav"));
}

#[test]
fn find_text_and_visibility_flags_convert() {
    let req = parse_req(&["find", "Save", "--has-text", "Save", "--has-not-text", "Cancel", "--visible", "--exact", "--first", "--level", "2", "--checked", "--selected"]);
    assert!(matches!(req.command, IpcCommand::Find(q) if q.query == "Save" && q.exact && q.visible_only == Some(true)));
    let near = parse_req(&["find", "Save", "--near", "@g1:e2", "--near-px", "40", "--adaptive", "save"]);
    assert!(matches!(near.command, IpcCommand::Find(q) if q.near_px == Some(40) && q.adaptive_key.as_deref() == Some("save")));
}

#[test]
fn environment_and_emulation_flags_convert() {
    let req = parse_req(&["emulate", "--touch", "true", "--reduced-motion", "true", "--locale", "fr-FR", "--tz", "Europe/Paris", "--offline", "true", "--contrast", "more", "--forced-colors", "active", "--cpu-throttle", "2"]);
    assert!(matches!(req.command, IpcCommand::Emulate(e) if e.has_touch == Some(true) && e.locale.as_deref() == Some("fr-FR") && e.offline == Some(true)));
}

#[test]
fn print_and_network_wait_flags_convert() {
    let req = parse_req(&["pdf", "out.pdf", "--header-template", "H", "--footer-template", "F"]);
    assert!(matches!(req.command, IpcCommand::Pdf(p) if p.header_template.as_deref() == Some("H") && p.footer_template.as_deref() == Some("F")));
    let wait = parse_req(&["wait", "--network-idle"]);
    assert!(matches!(wait.command, IpcCommand::Wait(w) if w.network_idle));
    let net = parse_req(&["net", "intercept", "**/api", "--status-override", "202", "--strict-abort-unmatched"]);
    assert!(matches!(net.command, IpcCommand::Net { op: NetOp::Intercept { status_override: Some(202), strict_abort_unmatched: true, .. } }));
}

#[test]
fn remaining_option_families_parse() {
    for args in [
        vec!["farsite", "find", "x", "--placeholder", "p", "--alt", "a", "--include-non-interactive", "--pressed", "--expanded", "--disabled", "--no-pierce-shadow"],
        vec!["farsite", "emulate", "--mobile", "true", "--ua", "u", "--touch", "true", "--reduced-motion", "true", "--locale", "en", "--tz", "UTC", "--offline", "true", "--contrast", "more", "--forced-colors", "active", "--cpu-throttle", "2", "--geo", "1,2"],
        vec!["farsite", "act", "@g1:e1", "drag", "--to-x", "2", "--to-y", "3"],
        vec!["farsite", "act", "@g1:e1", "tap"], vec!["farsite", "act", "@g1:e1", "swipe", "--dx", "1", "--dy", "2"],
        vec!["farsite", "act", "@g1:e1", "click", "--x", "1", "--y", "2"],
        vec!["farsite", "mouse", "dblclick", "1", "2"],
        vec!["farsite", "assert", "visible", "@g1:e1"], vec!["farsite", "assert", "focused", "@g1:e1"], vec!["farsite", "assert", "editable", "@g1:e1"], vec!["farsite", "assert", "class", "@g1:e1", "x"], vec!["farsite", "assert", "route-hits", "**/*", "1"],
    ] { assert!(Cli::try_parse_from(&args).is_ok(), "failed to parse {args:?}"); }
}

#[test]
fn media_video_and_storage_parser_variants_parse() {
    for args in [
        vec!["farsite", "media", "list"], vec!["farsite", "media", "play", "@g1:e1"], vec!["farsite", "media", "pause", "@g1:e1"], vec!["farsite", "media", "seek", "@g1:e1", "1"], vec!["farsite", "media", "mute", "@g1:e1", "false"], vec!["farsite", "media", "volume", "@g1:e1", "0.5"], vec!["farsite", "media", "rate", "@g1:e1", "1"],
        vec!["farsite", "video", "start", "v.webm"], vec!["farsite", "video", "stop"], vec!["farsite", "video", "status"],
        vec!["farsite", "storage", "session", "list"], vec!["farsite", "storage", "indexeddb", "inspect", "db"], vec!["farsite", "storage", "indexeddb", "get", "k"], vec!["farsite", "storage", "indexeddb", "put", "db", "s", "k", "v"], vec!["farsite", "storage", "indexeddb", "delete-key", "db", "s", "k"], vec!["farsite", "storage", "cache", "inspect", "c"],
    ] { assert!(Cli::try_parse_from(args).is_ok()); }
}
