//! Human-in-the-loop handoff conditions and argument validation.

use farsite_proto::{ActionDiagnostic, DiagnosticCode, PageHealthReport, PageHealthStatus};

pub fn handoff_satisfied(
    url: &str,
    health: &PageHealthReport,
    until_url: Option<&str>,
    wait_ready: bool,
) -> bool {
    match until_url {
        Some(pattern) => {
            crate::wait::url_matches_glob(url, pattern)
                && (!wait_ready || health.status == PageHealthStatus::Ready)
        }
        None => health.status == PageHealthStatus::Ready,
    }
}

pub fn validate_handoff_args(
    until_url: Option<&str>,
    wait_ready: bool,
    timeout_ms: u64,
) -> Result<(), ActionDiagnostic> {
    if timeout_ms == 0 || (!wait_ready && until_url.is_none()) {
        return Err(ActionDiagnostic {
            code: DiagnosticCode::InvalidQuery,
            message: "handoff requires a positive timeout and either wait_ready or until_url".into(),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        });
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn health(status: PageHealthStatus) -> PageHealthReport {
        PageHealthReport { status, confidence: 1.0, evidence: Vec::new(), handoff_recommended: false }
    }

    #[test]
    fn handoff_matches_health_and_optional_url() {
        let ready = health(PageHealthStatus::Ready);
        let login = health(PageHealthStatus::LoginWall);
        let challenge = health(PageHealthStatus::ChallengeGate);
        assert!(handoff_satisfied("https://app.test/home", &ready, None, true));
        assert!(!handoff_satisfied("https://app.test/login", &login, None, true));
        assert!(!handoff_satisfied("https://app.test/check", &challenge, None, true));
        assert!(handoff_satisfied("https://app.test/home", &ready, Some("**/home"), true));
        assert!(!handoff_satisfied("https://app.test/login", &login, Some("**/login"), true));
        assert!(handoff_satisfied("https://app.test/login", &login, Some("**/login"), false));
    }

    #[test]
    fn handoff_rejects_missing_condition_and_zero_timeout() {
        assert_eq!(validate_handoff_args(None, false, 1).unwrap_err().code, DiagnosticCode::InvalidQuery);
        assert_eq!(validate_handoff_args(Some("/home"), false, 0).unwrap_err().code, DiagnosticCode::InvalidQuery);
        assert!(validate_handoff_args(None, true, 1).is_ok());
    }
}
