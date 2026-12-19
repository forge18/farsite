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
        if self.steps.len() >= 250 {
            self.steps.remove(0);
        }
        self.steps.push(TraceStepEntry {
            index,
            command,
            duration_ms,
            ok,
            url,
            summary,
            error,
        });
    }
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
