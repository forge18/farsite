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
}
