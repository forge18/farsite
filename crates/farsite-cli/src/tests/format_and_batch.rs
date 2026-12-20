use super::*;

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
