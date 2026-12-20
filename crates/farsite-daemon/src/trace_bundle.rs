//! Structured JSON trace bundle recording and failure inspection (`farsite trace`).

use farsite_proto::{ActionDiagnostic, DiagnosticCode};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceStepEntry {
    pub index: usize,
    pub command: String,
    pub duration_ms: u64,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<TracePageEvidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<TracePageEvidence>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TracePageEvidence {
    pub url: String,
    pub dom: Value,
    pub thumbnail: Option<String>,
    pub console_errors: Vec<String>,
    pub network: Vec<Value>,
}

/// Self-contained post-mortem trace bundle written by `farsite trace stop <out.json>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TraceBundle {
    pub version: u32,
    pub session: String,
    pub steps: Vec<TraceStepEntry>,
    pub failed_requests: Vec<String>,
    pub js_errors: Vec<String>,
}

#[derive(Debug, Default)]
pub struct TraceRecorder {
    pub steps: Vec<TraceStepEntry>,
}

impl TraceRecorder {
    pub fn push(
        &mut self,
        command: String,
        duration_ms: u64,
        ok: bool,
        url: Option<String>,
        summary: Option<String>,
        error: Option<String>,
    ) {
        let index = self.steps.len() + 1;
        self.steps.push(TraceStepEntry {
            index,
            command,
            duration_ms,
            ok,
            url,
            summary,
            error,
            parameters: None,
            before: None,
            after: None,
        });
    }

    pub fn attach_evidence(
        &mut self,
        parameters: Value,
        before: Option<TracePageEvidence>,
        after: Option<TracePageEvidence>,
    ) {
        if let Some(step) = self.steps.last_mut() {
            step.parameters = Some(parameters);
            step.before = before;
            step.after = after;
        }
    }
}

/// Write the active recording, clearing it only after successful persistence.
pub fn save_trace_recording(
    recording: &mut Option<TraceRecorder>,
    session: &str,
    out: &Path,
    failed_requests: Vec<String>,
    js_errors: Vec<String>,
) -> Result<Value, ActionDiagnostic> {
    let error = |message: String| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message,
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    };
    let recorder = recording.take().ok_or_else(|| {
        error("trace recording is not active; run `farsite trace start` first".into())
    })?;
    let bundle = TraceBundle {
        version: 2,
        session: session.into(),
        steps: recorder.steps,
        failed_requests,
        js_errors,
    };
    let write = (|| -> Result<(), Box<dyn std::error::Error>> {
        if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
            crate::crypto::create_owner_only_dir(parent)?;
        }
        let mut scrubbed = serde_json::to_value(&bundle)?;
        crate::redact::scrub_json_value(&mut scrubbed, &crate::vault::known_secret_values());
        let bytes = serde_json::to_vec(&scrubbed)?;
        crate::crypto::write_owner_only_file(out, &bytes, false)?;
        Ok(())
    })();
    if let Err(e) = write {
        *recording = Some(TraceRecorder {
            steps: bundle.steps,
        });
        return Err(error(format!("failed to write trace bundle: {e}")));
    }
    Ok(
        json!({"tracing": false, "out": farsite_proto::format_display_path(out),
        "steps": bundle.steps.len(), "failed_requests": bundle.failed_requests.len(),
        "js_errors": bundle.js_errors.len()}),
    )
}

/// Produce a compact (`<400`-token) agent-readable post-mortem digest from a saved [`TraceBundle`].
pub fn inspect_trace_file(path: &Path, failures_only: bool) -> Result<Value, ActionDiagnostic> {
    let raw = std::fs::read_to_string(path).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("failed to read trace '{}': {e}", path.display()),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;
    let bundle: TraceBundle = serde_json::from_str(&raw).map_err(|e| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message: format!("invalid trace JSON '{}': {e}", path.display()),
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })?;

    let total_steps = bundle.steps.len();
    let failed_steps: Vec<&TraceStepEntry> = bundle.steps.iter().filter(|s| !s.ok).collect();
    let shown: Vec<&TraceStepEntry> = if failures_only {
        failed_steps.clone()
    } else {
        bundle.steps.iter().take(15).collect()
    };

    let mut lines = Vec::new();
    lines.push(format!(
        "trace session={} steps={} failed_steps={} failed_http={} js_errors={}",
        bundle.session,
        total_steps,
        failed_steps.len(),
        bundle.failed_requests.len(),
        bundle.js_errors.len()
    ));
    for st in &shown {
        let tag = if st.ok { "OK" } else { "FAIL" };
        let detail = st
            .error
            .as_deref()
            .or(st.summary.as_deref())
            .unwrap_or("");
        lines.push(format!(
            "  #{} [{} {}ms] {} {}",
            st.index,
            tag,
            st.duration_ms,
            st.command,
            truncate_compact(detail, 110)
        ));
    }
    if !bundle.failed_requests.is_empty() {
        lines.push(format!(
            "  failed_http: {}",
            bundle
                .failed_requests
                .iter()
                .take(5)
                .cloned()
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }
    if !bundle.js_errors.is_empty() {
        lines.push(format!(
            "  js_errors: {}",
            bundle
                .js_errors
                .iter()
                .take(3)
                .map(|e| truncate_compact(e, 90))
                .collect::<Vec<_>>()
                .join(" | ")
        ));
    }

    let digest = lines.join("\n");
    Ok(json!({
        "session": bundle.session,
        "total_steps": total_steps,
        "failed_steps": failed_steps.len(),
        "failed_http": bundle.failed_requests.len(),
        "js_errors": bundle.js_errors.len(),
        "digest": digest,
        "steps": shown,
    }))
}

/// Render a self-contained HTML report for a saved trace bundle.
pub fn render_trace_viewer_html(bundle: &TraceBundle) -> String {
    let failed_steps = bundle.steps.iter().filter(|step| !step.ok).count();
    let mut html = String::from("<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width,initial-scale=1\"><title>Farsite trace report</title><style>body{margin:0;background:#f4f6f8;color:#18212b;font:15px/1.5 system-ui,sans-serif}main{max-width:960px;margin:32px auto;padding:0 20px}.metrics{display:flex;flex-wrap:wrap;gap:12px;margin:22px 0}.metric,.step,.issues{background:white;border:1px solid #dbe1e7;border-radius:10px;padding:14px 18px}.metric{min-width:130px}.metric strong{display:block;font-size:22px}.step{margin:14px 0}header{display:flex;align-items:center;gap:12px;color:#586575}.badge{border-radius:999px;padding:2px 9px;font-size:12px;font-weight:700}.passed{color:#17683a;background:#e7f6ed}.failed,.error{color:#a32828;background:#fdeaea}.url,.summary{overflow-wrap:anywhere;color:#586575}details{margin-top:12px}pre{white-space:pre-wrap;overflow-wrap:anywhere;background:#f4f6f8;padding:10px;border-radius:6px}.evidence{border-top:1px solid #e5e9ed;margin-top:12px;padding-top:8px}img{display:block;max-width:100%;max-height:360px;margin:8px 0;border:1px solid #dbe1e7}[hidden]{display:none}</style></head><body><main><h1>Trace report</h1><p>Session: ");
    html.push_str(&escape_html(&bundle.session));
    html.push_str(&format!(
        "</p><section class=\"metrics\"><div class=\"metric\">Total steps<strong>{}</strong></div><div class=\"metric\">Failed steps<strong>{}</strong></div><div class=\"metric\">Failed requests<strong>{}</strong></div><div class=\"metric\">JavaScript errors<strong>{}</strong></div></section><label for=\"filter\">Show steps </label><select id=\"filter\"><option value=\"all\">All</option><option value=\"failed\">Failed only</option></select><section id=\"steps\">",
        bundle.steps.len(), failed_steps, bundle.failed_requests.len(), bundle.js_errors.len()
    ));
    for step in &bundle.steps {
        let status = if step.ok { "Passed" } else { "Failed" };
        let status_class = if step.ok { "passed" } else { "failed" };
        let mut details = String::new();
        if let Some(summary) = &step.summary {
            details.push_str(&format!("<p class=\"summary\">{}</p>", escape_html(summary)));
        }
        if let Some(parameters) = &step.parameters {
            details.push_str(&format!("<h4>Parameters</h4><pre>{}</pre>", escape_html(&parameters.to_string())));
        }
        if let Some(error) = &step.error {
            details.push_str(&format!("<p class=\"error\">{}</p>", escape_html(error)));
        }
        if let Some(before) = &step.before { details.push_str(&render_trace_evidence("Before", before)); }
        if let Some(after) = &step.after { details.push_str(&render_trace_evidence("After", after)); }
        html.push_str(&format!(
            "<article class=\"step {status_class}\" data-ok=\"{}\"><header><span class=\"badge {status_class}\">{status}</span><strong>Step {}</strong><span>{} ms</span></header><h3>{}</h3><p class=\"url\">{}</p><details><summary>Details</summary>{details}</details></article>",
            step.ok, step.index, step.duration_ms, escape_html(&step.command),
            escape_html(step.url.as_deref().unwrap_or(""))
        ));
    }
    html.push_str(&render_string_list("Failed requests", &bundle.failed_requests));
    html.push_str(&render_string_list("JavaScript errors", &bundle.js_errors));
    html.push_str("</main><script>const filter=document.getElementById('filter');filter.addEventListener('change',()=>{const failed=filter.value==='failed';document.querySelectorAll('.step').forEach(card=>{card.hidden=failed&&card.dataset.ok==='true';});});</script></body></html>");
    html
}

/// Read a trace bundle and write its offline HTML report with owner-only permissions.
pub fn write_trace_viewer_file(trace_path: &Path, out_path: &Path) -> Result<Value, ActionDiagnostic> {
    let error = |message: String| ActionDiagnostic {
        code: DiagnosticCode::Detached,
        message,
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    };
    let raw = std::fs::read_to_string(trace_path)
        .map_err(|e| error(format!("failed to read trace '{}': {e}", trace_path.display())))?;
    let bundle: TraceBundle = serde_json::from_str(&raw)
        .map_err(|e| error(format!("invalid trace JSON '{}': {e}", trace_path.display())))?;
    let html = render_trace_viewer_html(&bundle);
    if let Some(parent) = out_path.parent().filter(|path| !path.as_os_str().is_empty()) {
        crate::crypto::create_owner_only_dir(parent)
            .map_err(|e| error(format!("failed to create trace report directory: {e}")))?;
    }
    crate::crypto::write_owner_only_file(out_path, html.as_bytes(), false)
        .map_err(|e| error(format!("failed to write trace report: {e}")))?;
    let failed_steps = bundle.steps.iter().filter(|step| !step.ok).count();
    Ok(json!({
        "path": farsite_proto::format_display_path(out_path),
        "session": bundle.session,
        "steps": bundle.steps.len(),
        "failed_steps": failed_steps,
        "bytes": html.len(),
    }))
}

fn render_trace_evidence(label: &str, evidence: &TracePageEvidence) -> String {
    let mut html = format!("<section class=\"evidence\"><h4>{label} evidence</h4><p class=\"url\">{}</p>", escape_html(&evidence.url));
    if let Some(thumbnail) = evidence.thumbnail.as_deref().filter(|value| value.starts_with("data:image/")) {
        html.push_str(&format!("<img src=\"{}\" alt=\"{label} page preview\" loading=\"lazy\">", escape_html(thumbnail)));
    }
    html.push_str(&format!(
        "<h4>DOM</h4><pre>{}</pre><h4>Console errors</h4>{}<h4>Network</h4><pre>{}</pre></section>",
        escape_html(&evidence.dom.to_string()), render_string_list("", &evidence.console_errors),
        escape_html(&Value::Array(evidence.network.clone()).to_string())
    ));
    html
}

fn render_string_list(title: &str, values: &[String]) -> String {
    if values.is_empty() { return String::new(); }
    let items = values.iter().map(|value| format!("<li>{}</li>", escape_html(value))).collect::<String>();
    format!("<section class=\"issues\"><h2>{}</h2><ul>{items}</ul></section>", escape_html(title))
}

fn escape_html(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            _ => escaped.push(ch),
        }
    }
    escaped
}

fn truncate_compact(s: &str, max_chars: usize) -> String {
    let single = s.replace('\n', " ");
    if single.chars().count() <= max_chars {
        single
    } else {
        let head: String = single.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trace_index_advances_beyond_250() {
        let mut recorder = TraceRecorder::default();
        for _ in 0..300 {
            recorder.push("Act".into(), 1, true, None, None, None);
        }
        assert_eq!(recorder.steps.len(), 300);
        assert!(
            recorder
                .steps
                .iter()
                .enumerate()
                .all(|(i, step)| step.index == i + 1)
        );
    }

    #[test]
    fn failed_trace_save_keeps_recording_for_retry() {
        let sandbox = farsite_testkit::TestSandbox::new("trace-save");
        let mut rec = TraceRecorder::default();
        rec.push("Act".into(), 1, false, None, None, Some("failure".into()));
        let mut recording = Some(rec);
        let directory = sandbox.dir("trace");
        assert!(save_trace_recording(&mut recording, "s", &directory, vec![], vec![]).is_err());
        assert_eq!(recording.as_ref().unwrap().steps.len(), 1);
        assert!(
            save_trace_recording(
                &mut recording,
                "s",
                &directory.join("trace.json"),
                vec![],
                vec![]
            )
            .is_ok()
        );
        assert!(recording.is_none());
    }

    #[test]
    fn trace_viewer_escapes_fields_and_shows_timeline_and_data_images() {
        let payload = "<script>alert(\"x\")</script>&'";
        let bundle = TraceBundle {
            version: 2, session: payload.into(),
            steps: vec![TraceStepEntry {
                index: 1, command: payload.into(), duration_ms: 120, ok: false,
                url: Some(payload.into()), summary: Some(payload.into()), error: Some(payload.into()),
                parameters: Some(json!({ "value": payload })),
                before: Some(TracePageEvidence {
                    url: payload.into(), dom: json!({ "text": payload }),
                    thumbnail: Some("data:image/png;base64,abc\"onerror=\"evil".into()),
                    console_errors: vec![payload.into()], network: vec![json!({ "url": payload })],
                }),
                after: None,
            }],
            failed_requests: vec![payload.into()], js_errors: vec![payload.into()],
        };
        let html = render_trace_viewer_html(&bundle);
        assert!(html.contains("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;&amp;&#39;"));
        assert!(!html.contains("<script>alert"));
        assert!(html.contains("Step 1") && html.contains("Failed") && html.contains("120 ms"));
        assert!(html.contains("<img src=\"data:image/png;base64,abc&quot;onerror=&quot;evil\""));
    }
}
