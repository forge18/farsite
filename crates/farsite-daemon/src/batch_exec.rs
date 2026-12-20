use super::{DaemonState, Session, diag_err, run_with_request_deadline};
use farsite_proto::{ActionDiagnostic, DiagnosticCode, IpcCommand, IpcRequest, IpcResponse, TraceOp};
use std::collections::HashMap;

impl DaemonState {
    pub(super) async fn run_batch(
        &self,
        mut session: Option<&mut Session>,
        base_opts: farsite_proto::RequestOptions,
        commands: Vec<IpcCommand>,
        continue_on_error: bool,
        caller_cwd: Option<&str>,
    ) -> IpcResponse {
        let mut results = Vec::with_capacity(commands.len());
        let mut failed_at_step: Option<usize> = None;
        let mut error_detail: Option<serde_json::Value> = None;
        let mut last_ref = None;
        let mut last_url = None;
        let mut last_text = None;
        let mut step_values: Vec<Option<String>> = Vec::with_capacity(commands.len());
        let mut named_vars = HashMap::new();
        for (idx, cmd) in commands.into_iter().enumerate() {
            let cmd = match substitute_batch_variables(
                cmd,
                &last_ref,
                &last_url,
                &last_text,
                &step_values,
                &named_vars,
                &results,
            ) {
                Ok(command) => command,
                Err(diagnostic) => {
                    let val =
                        serde_json::to_value(IpcResponse::Error { diagnostic }).unwrap_or_default();
                    results.push(serde_json::json!({"step": idx, "ok": false, "failed": true, "response": val}));
                    step_values.push(None);
                    if failed_at_step.is_none() {
                        failed_at_step = Some(idx);
                        error_detail = Some(val);
                    }
                    if !continue_on_error {
                        break;
                    }
                    continue;
                }
            };
            let save_as = match &cmd {
                IpcCommand::BatchStep(step) => step.options.save_as.clone(),
                _ => None,
            };
            let sub_req = match crate::dispatch::prepare_batch_step(cmd, &base_opts)
                .and_then(|prepared| crate::dispatch::resolve_batch_step(prepared, &results))
            {
                Ok(req) => req,
                Err(diagnostic) => {
                    let resp = IpcResponse::Error { diagnostic };
                    let val = serde_json::to_value(&resp).unwrap_or_default();
                    results.push(serde_json::json!({
                        "step": idx,
                        "ok": false,
                        "failed": true,
                        "response": val,
                    }));
                    step_values.push(None);
                    if failed_at_step.is_none() {
                        failed_at_step = Some(idx);
                        error_detail = Some(val);
                    }
                    if !continue_on_error {
                        break;
                    }
                    continue;
                }
            };
            let mut sub_req = sub_req;
            resolve_request_paths(&mut sub_req, caller_cwd);
            let step_timeout = sub_req
                .options
                .timeout_ms
                .filter(|ms| *ms > 0)
                .filter(|_| !matches!(&sub_req.command, IpcCommand::Assert { .. }));
            let resp = if let Some(session) = session.as_deref_mut() {
                if let Some(ms) = step_timeout {
                    run_with_request_deadline(ms, self.handle_session_request(session, sub_req, caller_cwd))
                        .await
                        .unwrap_or_else(|_| IpcResponse::Error {
                            diagnostic: diag_err(
                                DiagnosticCode::SettleTimeout,
                                format!("request timed out after {ms}ms"),
                            ),
                        })
                } else {
                    Box::pin(self.handle_session_request(session, sub_req, caller_cwd)).await
                }
            } else {
                Box::pin(self.dispatch_resolved_request(sub_req, caller_cwd)).await
            };
            let is_err = resp.is_failure();
            let val = serde_json::to_value(&resp).unwrap_or_default();
            results.push(serde_json::json!({
                "step": idx,
                "ok": !is_err,
                "failed": is_err,
                "response": val,
            }));
            let extracted_ref = extract_batch_ref(&val);
            let extracted_url = find_batch_string(&val, &["url"]);
            let extracted_text = if let IpcResponse::Text { content } = &resp {
                Some(content.clone())
            } else {
                find_batch_string(&val, &["value", "text", "content"])
            };
            let primary = extracted_ref
                .clone()
                .or_else(|| extracted_text.clone())
                .or_else(|| extracted_url.clone());
            step_values.push(primary.clone());
            if extracted_ref.is_some() {
                last_ref = extracted_ref;
            }
            if extracted_url.is_some() {
                last_url = extracted_url;
            }
            if extracted_text.is_some() {
                last_text = extracted_text;
            }
            if let (Some(name), Some(value)) = (save_as, primary) {
                named_vars.insert(name, value);
            }
            if is_err {
                if failed_at_step.is_none() {
                    failed_at_step = Some(idx);
                    error_detail = Some(val);
                }
                if !continue_on_error {
                    break;
                }
            }
        }
        let failed_count = results
            .iter()
            .filter(|result| result["failed"] == true)
            .count();
        IpcResponse::Json {
            value: serde_json::json!({
                "ok": failed_count == 0,
                "completed_steps": results.len(),
                "failed_count": failed_count,
                "failed_at_step": failed_at_step,
                "error": error_detail,
                "results": results,
            }),
        }
    }
}

pub(super) fn batch_has_global_command(command: &IpcCommand, options: &farsite_proto::RequestOptions) -> bool {
    let Ok(prepared) = crate::dispatch::prepare_batch_step(command.clone(), options) else {
        return false;
    };
    let command = &prepared.command;
    match command {
        IpcCommand::Batch { commands, .. } => commands.iter()
            .any(|command| batch_has_global_command(command, &prepared.options)),
        IpcCommand::DaemonStatus
        | IpcCommand::DaemonStop
        | IpcCommand::DaemonLogs { .. }
        | IpcCommand::DaemonDrain { .. }
        | IpcCommand::Doctor
        | IpcCommand::SessionList { .. }
        | IpcCommand::SessionClose { .. }
        | IpcCommand::SessionCloseAll
        | IpcCommand::SessionDetach { .. }
        | IpcCommand::Install { .. }
        | IpcCommand::InstallUpdate { .. }
        | IpcCommand::InstallClean { .. }
        | IpcCommand::InstallList => true,
        _ => false,
    }
}


pub(super) fn resolve_request_paths(req: &mut IpcRequest, caller_cwd: Option<&str>) {
    let Some(caller_cwd) = caller_cwd else { return };
    let cwd = farsite_proto::normalize_os_path(caller_cwd);
    if !cwd.is_absolute() {
        return;
    }
    let resolve = |value: &mut String| {
        let mut path = farsite_proto::normalize_os_path(value);
        if !path.is_absolute() {
            path = farsite_proto::normalize_os_path(&farsite_proto::format_display_path(
                &cwd.join(path),
            ));
        }
        *value = farsite_proto::format_display_path(&path);
    };
    let optional = |path: &mut Option<String>| {
        if let Some(path) = path {
            resolve(path);
        }
    };
    optional(&mut req.options.profile_dir);
    optional(&mut req.options.state_path);
    optional(&mut req.options.fake_audio);
    optional(&mut req.options.fake_video);
    req.options.extensions.iter_mut().for_each(resolve);
    for cert in &mut req.options.client_certificates {
        optional(&mut cert.cert_path);
        optional(&mut cert.key_path);
        optional(&mut cert.pfx_path);
    }
    if let Some(capture) = &mut req.options.capture {
        optional(&mut capture.out);
    }
    if let Some(listen) = &mut req.options.listen {
        optional(&mut listen.out);
    }
    resolve_command_paths(&mut req.command, &resolve);
}

fn resolve_command_paths(command: &mut IpcCommand, resolve: &impl Fn(&mut String)) {
    use farsite_proto::{ActionOp, AssertOp, DownloadOp, EnvOp, FileChooserOp, NetOp, ProbeOp};
    let optional = |path: &mut Option<String>| {
        if let Some(path) = path {
            resolve(path);
        }
    };
    match command {
        IpcCommand::Assert { op, .. } => {
            let mut op = op;
            while let AssertOp::Not { inner } = op {
                op = inner;
            }
            if let AssertOp::Snapshot { baseline, .. } = op {
                resolve(baseline);
            }
        }
        IpcCommand::Shot(opts) => optional(&mut opts.out),
        IpcCommand::Listen(opts) => optional(&mut opts.out),
        IpcCommand::Pdf(opts) => resolve(&mut opts.path),
        IpcCommand::DiffShot { baseline, out, .. } => {
            resolve(baseline);
            optional(out);
        }
        IpcCommand::StorageStateSave { path, .. }
        | IpcCommand::StorageStateLoad { path }
        | IpcCommand::Har { path, .. }
        | IpcCommand::ExportRecipe { path, .. }
        | IpcCommand::Replay { path }
        | IpcCommand::Env {
            op: EnvOp::Load { path },
        }
        | IpcCommand::Net {
            op: NetOp::ReplayHar { path, .. },
        }
        | IpcCommand::Trace {
            op: TraceOp::Inspect { path, .. },
        }
        | IpcCommand::Trace {
            op: TraceOp::Stop { out: path },
        }
        | IpcCommand::Act {
            action: ActionOp::Upload { path },
            ..
        }
        | IpcCommand::Video {
            op: farsite_proto::VideoOp::Start { path, .. },
        } => resolve(path),
        IpcCommand::Trace {
            op: TraceOp::View { path, out },
        } => {
            resolve(path);
            resolve(out);
        }
        IpcCommand::Act {
            action: ActionOp::UploadFiles { paths },
            ..
        }
        | IpcCommand::FileChooser {
            op: FileChooserOp::Set { paths },
        } => paths.iter_mut().for_each(resolve),
        IpcCommand::Download {
            op: DownloadOp::Trigger { out, .. } | DownloadOp::Wait { out, .. },
        }
        | IpcCommand::Probe(ProbeOp::Refs { out, .. })
        | IpcCommand::Speech { wav_out: out, .. }
        | IpcCommand::AddStyleTag { path: out, .. }
        | IpcCommand::AddScriptTag { path: out, .. }
        | IpcCommand::Extract { out, .. }
        | IpcCommand::Collect { out, .. }
        | IpcCommand::Handoff { save_state: out, .. }
        | IpcCommand::Net {
            op: NetOp::Intercept { body_file: out, .. },
        } => optional(out),
        IpcCommand::Cassette {
            op: farsite_proto::CassetteOp::Record { path } | farsite_proto::CassetteOp::Replay { path, .. },
        } => resolve(path),
        _ => {}
    }
}


fn substitute_batch_variables(
    command: IpcCommand,
    last_ref: &Option<String>,
    last_url: &Option<String>,
    last_text: &Option<String>,
    step_values: &[Option<String>],
    named_vars: &HashMap<String, String>,
    results: &[serde_json::Value],
) -> Result<IpcCommand, ActionDiagnostic> {
    let IpcCommand::BatchStep(mut step) = command else {
        return Ok(command);
    };
    fn replace(
        value: &mut serde_json::Value,
        last_ref: &Option<String>,
        last_url: &Option<String>,
        last_text: &Option<String>,
        step_values: &[Option<String>],
        named_vars: &HashMap<String, String>,
        results: &[serde_json::Value],
    ) -> Result<(), ActionDiagnostic> {
        match value {
            serde_json::Value::String(raw) => {
                let bytes = raw.as_bytes();
                let mut output = String::new();
                let mut cursor = 0;
                let mut index = 0;
                while index < bytes.len() {
                    if bytes[index] != b'$' {
                        index += 1;
                        continue;
                    }
                    let start = index;
                    index += 1;
                    while index < bytes.len()
                        && (bytes[index].is_ascii_alphanumeric() || bytes[index] == b'_')
                    {
                        index += 1;
                    }
                    if index == start + 1 {
                        continue;
                    }
                    let name = &raw[start + 1..index];
                    if name.strip_prefix("step").is_some_and(|tail| {
                        !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
                    }) && raw[index..].starts_with(".ref")
                    {
                        index += 4;
                    }
                    output.push_str(&raw[cursor..start]);
                    let variable = &raw[start..index];
                    let value = match name {
                        "last_ref" => last_ref.clone(),
                        "last_url" => last_url.clone(),
                        "last_text" => last_text.clone(),
                        _ if variable.ends_with(".ref") && name.strip_prefix("step").is_some_and(|tail| {
                            !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
                        }) => name.strip_prefix("step")
                            .and_then(|number| number.parse::<usize>().ok())
                            .and_then(|number| number.checked_sub(1))
                            .and_then(|number| results.get(number))
                                .and_then(extract_batch_ref),
                        _ if name.strip_prefix("step").is_some_and(|tail| {
                            !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit())
                        }) =>
                        {
                            name.strip_prefix("step")
                                .and_then(|number| number.parse::<usize>().ok())
                                .and_then(|number| number.checked_sub(1))
                                .and_then(|number| step_values.get(number))
                                .and_then(Clone::clone)
                        }
                        _ => named_vars.get(name).cloned(),
                    }
                    .ok_or_else(|| {
                        diag_err(
                            DiagnosticCode::InvalidQuery,
                            format!("unresolved batch variable {variable}"),
                        )
                    })?;
                    output.push_str(&value);
                    cursor = index;
                }
                output.push_str(&raw[cursor..]);
                *raw = output;
            }
            serde_json::Value::Array(values) => {
                for value in values {
                    replace(
                        value,
                        last_ref,
                        last_url,
                        last_text,
                        step_values,
                        named_vars,
                        results,
                    )?;
                }
            }
            serde_json::Value::Object(values) => {
                for value in values.values_mut() {
                    replace(
                        value,
                        last_ref,
                        last_url,
                        last_text,
                        step_values,
                        named_vars,
                        results,
                    )?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    replace(
        &mut step.command,
        last_ref,
        last_url,
        last_text,
        step_values,
        named_vars,
        results,
    )?;
    Ok(IpcCommand::BatchStep(step))
}

fn extract_batch_ref(value: &serde_json::Value) -> Option<String> {
    match value {
        serde_json::Value::Object(fields) => fields
            .get("ref")
            .or_else(|| fields.get("target"))
            .and_then(serde_json::Value::as_str)
            .and_then(|raw| raw.parse::<farsite_proto::SnapshotRef>().ok())
            .map(|reference| reference.to_string())
            .or_else(|| fields.values().find_map(extract_batch_ref)),
        serde_json::Value::Array(values) => values.iter().find_map(extract_batch_ref),
        _ => None,
    }
}

fn find_batch_string(value: &serde_json::Value, keys: &[&str]) -> Option<String> {
    match value {
        serde_json::Value::Object(fields) => keys
            .iter()
            .find_map(|key| {
                fields
                    .get(*key)
                    .and_then(serde_json::Value::as_str)
                    .map(ToString::to_string)
            })
            .or_else(|| {
                fields
                    .values()
                    .find_map(|value| find_batch_string(value, keys))
            }),
        serde_json::Value::Array(values) => values
            .iter()
            .find_map(|value| find_batch_string(value, keys)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{BatchStep, BatchStepOptions, ClientCertificate, InlineCaptureOptions, ListenOptions};

    fn resolved_step(
        command: serde_json::Value,
        options: farsite_proto::RequestOptions,
        step_options: BatchStepOptions,
        caller_cwd: &str,
        last_ref: Option<&str>,
    ) -> IpcRequest {
        let command = IpcCommand::BatchStep(BatchStep { command, options: step_options });
        let command = substitute_batch_variables(command, &last_ref.map(str::to_owned), &None, &None, &[], &HashMap::new(), &[]).unwrap();
        let prepared = crate::dispatch::prepare_batch_step(command, &options).unwrap();
        let mut request = crate::dispatch::resolve_batch_step(prepared, &[]).unwrap();
        resolve_request_paths(&mut request, Some(caller_cwd));
        request
    }

    #[test]
    fn declarative_trace_view_resolves_input_and_output_paths() {
        let sandbox = farsite_testkit::TestSandbox::new("batch-trace-paths");
        let cwd = farsite_proto::format_display_path(sandbox.path());
        let request = resolved_step(serde_json::json!({"type":"trace","op":{"op":"view","path":"run.json","out":"report.html"}}), Default::default(), Default::default(), &cwd, None);
        let IpcCommand::Trace { op: TraceOp::View { path, out } } = request.command else { panic!("expected trace view") };
        assert_eq!(path, farsite_proto::format_display_path(&sandbox.path().join("run.json")));
        assert_eq!(out, farsite_proto::format_display_path(&sandbox.path().join("report.html")));
    }

    #[test]
    fn declarative_upload_files_resolve_after_reference_substitution() {
        let sandbox = farsite_testkit::TestSandbox::new("batch-upload-paths");
        let cwd = farsite_proto::format_display_path(sandbox.path());
        let request = resolved_step(serde_json::json!({"type":"act","target":"$last_ref","action":{"op":"upload_files","paths":["a.txt","b.txt"]}}), Default::default(), Default::default(), &cwd, Some("@g2:e9"));
        let IpcCommand::Act { target, action: farsite_proto::ActionOp::UploadFiles { paths }, .. } = request.command else { panic!("expected upload files") };
        assert_eq!(target, "@g2:e9".parse().unwrap());
        assert_eq!(paths, ["a.txt", "b.txt"].map(|path| farsite_proto::format_display_path(&sandbox.path().join(path))));
    }

    #[test]
    fn declarative_step_request_options_resolve_against_caller_cwd() {
        let sandbox = farsite_testkit::TestSandbox::new("batch-option-paths");
        let cwd = farsite_proto::format_display_path(sandbox.path());
        let options = farsite_proto::RequestOptions {
            fake_video: Some("video.webm".into()),
            profile_dir: Some("profile".into()),
            capture: Some(InlineCaptureOptions { out: Some("capture.zip".into()), ..Default::default() }),
            listen: Some(ListenOptions { out: Some("listen.wav".into()), ..Default::default() }),
            client_certificates: vec![ClientCertificate { origin: "https://example.test".into(), cert_path: Some("client.pem".into()), key_path: Some("client.key".into()), pfx_path: Some("client.pfx".into()), ..Default::default() }],
            ..Default::default()
        };
        let request = resolved_step(serde_json::json!({"type":"tabs"}), options, BatchStepOptions { state_path: Some("state.json".into()), ..Default::default() }, &cwd, None);
        let resolved = |path: &str| farsite_proto::format_display_path(&sandbox.path().join(path));
        assert_eq!(request.options.fake_video.as_deref(), Some(resolved("video.webm").as_str()));
        assert_eq!(request.options.profile_dir.as_deref(), Some(resolved("profile").as_str()));
        assert_eq!(request.options.capture.as_ref().unwrap().out.as_deref(), Some(resolved("capture.zip").as_str()));
        assert_eq!(request.options.listen.as_ref().unwrap().out.as_deref(), Some(resolved("listen.wav").as_str()));
        assert_eq!(request.options.client_certificates[0].cert_path.as_deref(), Some(resolved("client.pem").as_str()));
        assert_eq!(request.options.client_certificates[0].key_path.as_deref(), Some(resolved("client.key").as_str()));
        assert_eq!(request.options.client_certificates[0].pfx_path.as_deref(), Some(resolved("client.pfx").as_str()));
        assert_eq!(request.options.state_path.as_deref(), Some(resolved("state.json").as_str()));
    }
}
