//! Shared browser-installer validation helpers (release versions, HTTPS allowlists,
//! archive entry safety, and SHA-256 verification) used by Chrome, Firefox, and WebKit installers.

pub use farsite_proto::sha256_hex;

pub fn validate_release_version(version: &str) -> bool {
    !version.is_empty()
        && version.len() <= 64
        && !version.starts_with('.')
        && !version.ends_with('.')
        && !version.contains("..")
        && version.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

pub fn allowed_https_download_url(raw_url: &str, allowed_hosts: &[&str]) -> bool {
    url::Url::parse(raw_url).is_ok_and(|parsed| {
        parsed.scheme() == "https"
            && parsed
                .host_str()
                .is_some_and(|host| allowed_hosts.contains(&host))
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.port_or_known_default() == Some(443)
    })
}

pub fn safe_archive_entry(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name
            .split('/')
            .any(|part| part.trim_end_matches(' ') == ".." || part.contains(':'))
}

pub fn validate_archive_listing(output: std::process::Output) -> Result<(), String> {
    let listing = std::str::from_utf8(&output.stdout)
        .map_err(|_| "non-UTF-8 archive listing".to_owned())?;
    if !output.status.success() || listing.is_empty() || !listing.lines().all(safe_archive_entry) {
        return Err("unsafe or unreadable archive entries".to_owned());
    }
    Ok(())
}

pub fn verify_sha256_hex(label: &str, bytes: &[u8], expected: &str) -> Result<(), String> {
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("invalid expected {label} SHA-256 checksum"));
    }
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(format!(
            "{label} archive SHA-256 mismatch: expected {expected}, got {actual}"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_versions_hosts_entries_and_checksums() {
        assert!(validate_release_version("138.0.7204.49"));
        assert!(!validate_release_version("../138.0"));
        assert!(allowed_https_download_url(
            "https://cdn.playwright.dev/builds/webkit.zip",
            &["cdn.playwright.dev"]
        ));
        assert!(!allowed_https_download_url(
            "http://cdn.playwright.dev/builds/webkit.zip",
            &["cdn.playwright.dev"]
        ));
        assert!(safe_archive_entry("firefox/firefox.exe"));
        assert!(!safe_archive_entry("../escape"));
        let digest = sha256_hex(b"farsite");
        assert!(verify_sha256_hex("test", b"farsite", &digest).is_ok());
        assert!(verify_sha256_hex("test", b"tampered", &digest).is_err());
    }
}
