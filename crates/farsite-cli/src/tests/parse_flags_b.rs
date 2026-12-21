use super::*;

#[test]
fn speech_and_crawl_flags_reach_converted_commands() {
    let speech = parse_req(&["speech", "hello", "--interim", "--confidence", "0.8", "--lang", "en-US", "--wav-out", "speech.wav"]);
    assert!(matches!(speech.command, IpcCommand::Speech { .. }));
    let crawl = parse_req(&["crawl", "https://example.test", "--allow-external", "--ignore-robots"]);
    assert!(matches!(crawl.command, IpcCommand::Crawl { .. }));
}

#[test]
fn pdf_and_probe_flags_keep_requested_values() {
    let pdf = parse_req(&["pdf", "report.pdf", "--landscape", "--no-background", "--header-template", "top", "--footer-template", "bottom", "--page-ranges", "1-2", "--scale", "0.8"]);
    assert!(matches!(pdf.command, IpcCommand::Pdf(PdfOptions { landscape: true, print_background: false, page_ranges: Some(ref r), scale: Some(s), .. }) if r == "1-2" && s == 0.8));
    let probe = parse_req(&["probe", "--box", "1,2,30,40"]);
    assert!(matches!(probe.command, IpcCommand::Probe { .. }));
}

#[test]
fn strict_wait_flags_require_a_valid_combination() {
    let valid = Cli::try_parse_from(["farsite", "handoff", "--until-url", "**/done", "--no-wait-ready", "--keep-headed"]).unwrap();
    assert!(valid.to_ipc_request().is_ok());
    let invalid = Cli::try_parse_from(["farsite", "handoff", "--no-wait-ready"]).unwrap().to_ipc_request();
    assert!(invalid.is_err());
}

#[test]
fn storage_session_and_assertion_variants_convert() {
    assert!(matches!(parse_req(&["storage-state", "save", "state.json"]).command, IpcCommand::StorageStateSave { .. }));
    assert!(matches!(parse_req(&["assert", "text-regex", "h.*o"]).command, IpcCommand::Assert { .. }));
}

#[test]
fn parser_rejects_malformed_numeric_and_enum_arguments() {
    assert!(Cli::try_parse_from(["farsite", "pdf", "x.pdf", "--scale", "many"]).is_err());
    let bad_anim = Cli::try_parse_from(["farsite", "shot", "--animations", "sometimes"]).unwrap();
    assert!(bad_anim.to_ipc_request().is_err());
}

#[test]
fn lifecycle_and_management_subcommands_parse() {
    for args in [
        vec!["farsite", "install", "--update"], vec!["farsite", "install", "--clean"], vec!["farsite", "doctor"], vec!["farsite", "daemon", "logs", "--lines", "5"],
        vec!["farsite", "env", "list"], vec!["farsite", "env", "get", "K"], vec!["farsite", "env", "set", "K", "V"], vec!["farsite", "env", "clear"], vec!["farsite", "env", "load", "f.json"], vec!["farsite", "scan-js"], vec!["farsite", "api", "list"], vec!["farsite", "api", "call", "1"],
        vec!["farsite", "clock", "set", "1"], vec!["farsite", "clock", "next"], vec!["farsite", "window", "minimize"], vec!["farsite", "window", "fullscreen"], vec!["farsite", "frame", "main"], vec!["farsite", "frame", "switch", "1"], vec!["farsite", "clipboard", "copy"], vec!["farsite", "download", "list"],
        vec!["farsite", "vault", "set-totp", "n", "JBSWY3DPEHPK3PXP"], vec!["farsite", "vault", "fill-totp", "n", "@g1:e1"], vec!["farsite", "vault", "list"], vec!["farsite", "vault", "delete", "n"],
    ] { assert!(Cli::try_parse_from(args).is_ok()); }
}

#[test]
fn remaining_flags_and_command_forms_parse() {
    for args in [
        vec!["farsite", "find", "x", "--visible=false", "--first"], vec!["farsite", "act", "@g1:e1", "--adaptive", "key", "--popup-timeout", "10", "click"],
        vec!["farsite", "pdf", "out.pdf", "--landscape"], vec!["farsite", "listen", "--duration", "10"], vec!["farsite", "speech", "x", "--wav-out", "x.wav"], vec!["farsite", "crawl", "https://example.test", "--allow-external", "--ignore-robots"],
        vec!["farsite", "keydown", "Enter"], vec!["farsite", "keyup", "Enter"], vec!["farsite", "export", "--recipe", "r.json", "--format", "json"], vec!["farsite", "daemon", "logs", "--lines", "10"],
    ] { assert!(Cli::try_parse_from(&args).is_ok(), "failed to parse {args:?}"); }
}

#[test]
fn install_update_clean_and_remaining_global_and_query_flags_convert() {
    assert!(matches!(parse_req(&["install", "chrome", "--update"]).command, IpcCommand::InstallUpdate { .. }));
    assert!(matches!(parse_req(&["install", "--clean"]).command, IpcCommand::InstallClean { .. }));
    let g = parse_req(&["--socket", "d.sock", "--clear-overlays", "--extension", "ext", "--transcribe-cmd", "stt {wav}", "shot", "--full-page"]);
    assert!(g.options.clear_overlays && g.options.extensions == ["ext"]);
    assert!(matches!(g.command, IpcCommand::Shot(s) if s.full_page));
    let f = parse_req(&["find", "--above", "@g1:e1", "--left-of", "@g1:e2", "--label", "L", "--testid", "T", "--title", "Ti", "--name", "N", "--nth", "1"]);
    assert!(matches!(f.command, IpcCommand::Find(q) if q.above.is_some() && q.left_of.is_some() && q.nth == Some(1)));
    let em = parse_req(&["emulate", "--color-scheme", "dark", "--throttle", "3g"]);
    assert!(matches!(em.command, IpcCommand::Emulate(e) if e.color_scheme.as_deref() == Some("dark")));
}

#[test]
fn remaining_tool_command_flags_convert() {
    assert!(matches!(parse_req(&["req", "POST", "https://a.test", "--data", "x", "--assert", "status=200"]).command, IpcCommand::Req { .. }));
    assert!(matches!(parse_req(&["tail", "--console", "--errors"]).command, IpcCommand::Tail { console: true, errors: true, .. }));
    assert!(matches!(parse_req(&["assert", "vitals", "--fcp-ms", "100", "--inp-ms", "50"]).command, IpcCommand::Assert { .. }));
    assert!(matches!(parse_req(&["wait", "--fn", "true"]).command, IpcCommand::Wait(w) if w.fn_expr.as_deref() == Some("true")));
    assert!(matches!(parse_req(&["collect", "r1", "--scroll-all", "--next-ref", "@g1:e1"]).command, IpcCommand::Collect { scroll_all: true, .. }));
    assert!(matches!(parse_req(&["coverage", "start", "--no-js", "--no-css"]).command, IpcCommand::Coverage { .. }));
    assert!(matches!(parse_req(&["storage", "cookies", "set", "k", "v", "--partition-key", "https://a.test"]).command, IpcCommand::Storage { .. }));
    assert!(matches!(parse_req(&["crawl", "https://a.test", "--rps", "2"]).command, IpcCommand::Crawl { rps: Some(r), .. } if r == 2.0));
    assert!(Cli::try_parse_from(["farsite", "batch", "--continue-on-error"]).is_ok());
    assert!(Cli::try_parse_from(["farsite", "daemon", "drain", "--timeout-ms", "100"]).is_ok());
}
