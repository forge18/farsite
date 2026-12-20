//! Official Chrome for Testing installer (`farsite install chrome`) and cache discovery.

use crate::launcher::find_chrome_binary;
use crate::transport::CdpError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const CFT_VERSIONS_URL: &str = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";

fn validate_release_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && !v.starts_with('.')
        && !v.ends_with('.')
        && !v.contains("..")
        && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn allowed_download_url(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|url| {
        url.scheme() == "https"
            && matches!(
                url.host_str(),
                Some("storage.googleapis.com" | "edgedl.me.gvt1.com")
            )
            && url.username().is_empty()
            && url.password().is_none()
            && url.port_or_known_default() == Some(443)
    })
}

fn safe_archive_entry(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name
            .split('/')
            .any(|part| part.trim_end_matches(' ') == ".." || part.contains(':'))
}

fn validate_archive_listing(output: std::process::Output) -> Result<(), CdpError> {
    let listing = std::str::from_utf8(&output.stdout)
        .map_err(|_| CdpError::Install("non-UTF-8 archive listing".into()))?;
    if !output.status.success() || listing.is_empty() || !listing.lines().all(safe_archive_entry) {
        return Err(CdpError::Install(
            "unsafe or unreadable archive entries".into(),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledChrome {
    pub version: String,
    pub executable_path: String,
    pub source: String,
}

pub fn chrome_cache_root() -> PathBuf {
    farsite_proto::farsite_cache_dir()
        .join("browsers")
        .join("chrome")
}

/// Find a previously installed Chrome for Testing binary inside `~/.cache/farsite/browsers/chrome`.
pub fn find_installed_chrome() -> Option<PathBuf> {
    let root = chrome_cache_root();
    let entries = std::fs::read_dir(&root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.reverse();
    for d in dirs {
        if let Some(bin) = locate_chrome_binary_in(&d) {
            return Some(bin);
        }
    }
    None
}

fn current_cft_platform() -> Option<&'static str> {
    match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => Some("mac-arm64"),
        ("macos", "x86_64") => Some("mac-x64"),
        ("linux", "x86_64") => Some("linux64"),
        ("windows", "x86_64" | "aarch64") => Some("win64"),
        ("windows", "x86") => Some("win32"),
        _ => None,
    }
}

fn locate_chrome_binary_in(dir: &Path) -> Option<PathBuf> {
    let rels = [
        "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "chrome-linux64/chrome",
        "chrome-win64/chrome.exe",
        "chrome-win32/chrome.exe",
    ];
    for r in rels {
        let p = dir.join(r);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Ensure a Chrome binary is available; downloads official Chrome for Testing if `force_download`
/// is true or no Chrome binary is already present.
pub async fn ensure_chrome(force_download: bool) -> Result<InstalledChrome, CdpError> {
    if !force_download && let Some(existing) = find_chrome_binary() {
        return Ok(InstalledChrome {
            version: "detected".to_string(),
            executable_path: existing.display().to_string(),
            source: "system_or_cache".to_string(),
        });
    }

    let platform = current_cft_platform().ok_or_else(|| {
        CdpError::Install(format!(
            "unsupported platform {}/{} for Chrome for Testing",
            std::env::consts::OS,
            std::env::consts::ARCH
        ))
    })?;

    let client = reqwest::Client::new();
    let raw = client
        .get(CFT_VERSIONS_URL)
        .send()
        .await
        .map_err(|e| CdpError::Install(format!("fetch CfT manifest: {e}")))?
        .error_for_status()
        .map_err(|e| CdpError::Install(format!("manifest HTTP status: {e}")))?
        .text()
        .await
        .map_err(|e| CdpError::Install(format!("read CfT manifest: {e}")))?;
    let meta: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| CdpError::Install(format!("parse CfT manifest: {e}")))?;

    let stable = &meta["channels"]["Stable"];
    let version = stable["version"]
        .as_str()
        .ok_or_else(|| CdpError::Install("missing Stable version in CfT manifest".into()))?
        .to_string();
    if !validate_release_version(&version) {
        return Err(CdpError::Install("invalid release version".into()));
    }

    let download_url = stable["downloads"]["chrome"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|entry| entry["platform"].as_str() == Some(platform))
                .and_then(|entry| entry["url"].as_str())
        })
        .ok_or_else(|| {
            CdpError::Install(format!(
                "no Chrome for Testing download found for platform '{platform}'"
            ))
        })?
        .to_string();

    if !allowed_download_url(&download_url) {
        return Err(CdpError::Install("untrusted Chrome download URL".into()));
    }
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if allowed_download_url(attempt.url().as_str()) && attempt.previous().len() < 10 {
                attempt.follow()
            } else {
                attempt.error("untrusted Chrome download redirect")
            }
        }))
        .build()
        .map_err(|e| CdpError::Install(format!("create download client: {e}")))?;
    let target_dir = chrome_cache_root().join(&version);
    if let Some(existing) = locate_chrome_binary_in(&target_dir) {
        return Ok(InstalledChrome {
            version,
            executable_path: existing.display().to_string(),
            source: "cache".to_string(),
        });
    }

    std::fs::create_dir_all(&target_dir)
        .map_err(|e| CdpError::Install(format!("create cache dir: {e}")))?;

    let zip_path = target_dir.join("chrome.zip");
    let bytes = client
        .get(&download_url)
        .send()
        .await
        .map_err(|e| CdpError::Install(format!("download Chrome for Testing: {e}")))?
        .error_for_status()
        .map_err(|e| CdpError::Install(format!("download HTTP status: {e}")))?
        .bytes()
        .await
        .map_err(|e| CdpError::Install(format!("read download stream: {e}")))?;
    std::fs::write(&zip_path, &bytes)
        .map_err(|e| CdpError::Install(format!("write zip: {e}")))?;

    let listing = if cfg!(target_os = "windows") {
        std::process::Command::new("powershell")
            .env("FARSITE_ZIP", &zip_path)
            .args(["-NoProfile", "-Command",
                "$ErrorActionPreference = 'Stop'; [Console]::OutputEncoding = [Text.Encoding]::UTF8; Add-Type -AssemblyName System.IO.Compression.FileSystem; $zip = [IO.Compression.ZipFile]::OpenRead($env:FARSITE_ZIP); try { $zip.Entries | ForEach-Object { $_.FullName } } finally { $zip.Dispose() }"])
            .output()
    } else {
        std::process::Command::new("unzip").arg("-Z1").arg(&zip_path).output()
    }.map_err(|e| CdpError::Install(format!("list Chrome zip: {e}")))?;
    validate_archive_listing(listing)?;

    let status = if cfg!(target_os = "windows") {
        std::process::Command::new("powershell")
            .env("FARSITE_ZIP", &zip_path)
            .env("FARSITE_DST", &target_dir)
            .args(["-NoProfile", "-Command",
                "$ErrorActionPreference = 'Stop'; Expand-Archive -LiteralPath $env:FARSITE_ZIP -DestinationPath $env:FARSITE_DST -Force"])
            .status()
    } else {
        std::process::Command::new("unzip")
            .args(["-q", "-o"]).arg(&zip_path).arg("-d").arg(&target_dir)
            .status()
    }
    .map_err(|e| CdpError::Install(format!("extract Chrome zip: {e}")))?;

    let _ = std::fs::remove_file(&zip_path);
    if !status.success() {
        return Err(CdpError::Install("archive extraction failed".into()));
    }

    let bin = locate_chrome_binary_in(&target_dir).ok_or_else(|| {
        CdpError::Install(format!(
            "Chrome binary not found after extraction in {}",
            target_dir.display()
        ))
    })?;

    Ok(InstalledChrome {
        version,
        executable_path: bin.display().to_string(),
        source: "chrome_for_testing".to_string(),
    })
}

// Reject remote metadata and archive paths that could escape the browser cache.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_version_validation() {
        for valid in ["1", "123.0.4", &"1".repeat(64)] {
            assert!(validate_release_version(valid));
        }
        for invalid in [
            "",
            ".1",
            "1.",
            "1..2",
            "../1",
            "1/2",
            "1;whoami",
            "１",
            &"1".repeat(65),
        ] {
            assert!(!validate_release_version(invalid));
        }
    }

    #[test]
    fn archive_entry_validation() {
        for valid in ["chrome/", "./firefox/file", "dir/file..txt"] {
            assert!(safe_archive_entry(valid));
        }
        for invalid in [
            "../x",
            "a/../x",
            "a/.. /x",
            "/etc/passwd",
            "\\root",
            "C:/x",
            "a/C:x",
            "a\\..\\x",
        ] {
            assert!(!safe_archive_entry(invalid));
        }
    }

    #[test]
    fn chrome_download_hosts() {
        for valid in [
            "https://storage.googleapis.com/file",
            "https://edgedl.me.gvt1.com/file",
        ] {
            assert!(allowed_download_url(valid));
        }
        for invalid in [
            "http://storage.googleapis.com/file",
            "https://storage.googleapis.com.evil.test/file",
            "https://storage.googleapis.com@evil.test/file",
            "https://evil.test/file",
            "file:///tmp",
        ] {
            assert!(!allowed_download_url(invalid));
        }
    }
}
