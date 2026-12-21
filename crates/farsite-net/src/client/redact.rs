//! Redaction of credentials and sensitive headers.

use url::Url;

/// Scrub embedded `user:pass@` credentials from any URL before logging or export.
pub fn redact_url_credentials(raw_url: &str) -> String {
    let Ok(mut parsed) = Url::parse(raw_url) else {
        return raw_url.to_string();
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let _ = parsed.set_username("REDACTED");
        let _ = parsed.set_password(Some("REDACTED"));
    }
    parsed.to_string()
}

/// Redact sensitive authentication/session headers before storing in history or HAR.
pub fn redact_headers(headers: &[(String, String)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|(k, v)| {
            let low = k.to_ascii_lowercase();
            if matches!(
                low.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie" | "x-api-key"
            ) {
                (k.clone(), "[REDACTED]".to_string())
            } else {
                (k.clone(), v.clone())
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_credentials_and_keeps_public_headers() {
        let input = vec![("aUtHoRiZaTiOn".into(), "Bearer secret".into()), ("Cookie".into(), "sid=x".into()), ("X-API-Key".into(), "key".into()), ("Accept".into(), "json".into())];
        let got = redact_headers(&input);
        assert_eq!(&got[..3].iter().map(|(_, v)| v.as_str()).collect::<Vec<_>>(), &["[REDACTED]"; 3]);
        assert_eq!(got[3].1, "json");
        assert!(redact_url_credentials("https://alice:secret@example.test/").contains("REDACTED"));
    }
}
