//! Official Chrome for Testing installer (`farsite install chrome`) and cache discovery.

use crate::launcher::find_chrome_binary;
use crate::transport::CdpError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const CFT_VERSIONS_URL: &str = "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";
const MAX_MANIFEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_ARCHIVE_BYTES: usize = 512 * 1024 * 1024;

use farsite_runtime::install_support::{
    allowed_https_download_url, validate_release_version, validate_zip_archive_bytes,
    verify_extracted_tree_confined, verify_sha256_hex,
};
#[cfg(test)]
use farsite_runtime::install_support::{safe_archive_entry, sha256_hex};

fn allowed_manifest_url(url: &str) -> bool {
    allowed_https_download_url(url, &["googlechromelabs.github.io"])
}

fn allowed_download_url(url: &str) -> bool {
    allowed_https_download_url(url, &["storage.googleapis.com", "edgedl.me.gvt1.com"])
}

async fn read_bounded_response(
    mut response: reqwest::Response,
    max_bytes: usize,
    label: &str,
) -> Result<Vec<u8>, CdpError> {
    if let Some(len) = response.content_length()
        && len as usize > max_bytes
    {
        return Err(CdpError::Install(format!(
            "{label} exceeds {max_bytes}-byte limit ({len} bytes)"
        )));
    }
    let mut out = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| CdpError::Install(format!("read {label}: {e}")))?
    {
        if out.len().saturating_add(chunk.len()) > max_bytes {
            return Err(CdpError::Install(format!(
                "{label} exceeds {max_bytes}-byte limit"
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), CdpError> {
    verify_sha256_hex("Chrome", bytes, expected).map_err(CdpError::Install)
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

pub fn chrome_headless_shell_cache_root() -> PathBuf {
    farsite_proto::farsite_cache_dir()
        .join("browsers")
        .join("chrome-headless-shell")
}

/// Find a previously installed Chrome for Testing binary inside `~/.cache/farsite/browsers/chrome`.
pub fn find_installed_chrome() -> Option<PathBuf> {
    find_newest_cached_binary(&chrome_cache_root(), locate_chrome_binary_in)
}

/// Find a previously installed `chrome-headless-shell` binary inside `~/.cache/farsite/browsers/chrome-headless-shell`.
pub fn find_installed_chrome_headless_shell() -> Option<PathBuf> {
    find_newest_cached_binary(
        &chrome_headless_shell_cache_root(),
        locate_chrome_headless_shell_in,
    )
}

fn find_newest_cached_binary(
    root: &Path,
    locate: fn(&Path) -> Option<PathBuf>,
) -> Option<PathBuf> {
    let entries = std::fs::read_dir(root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.reverse();
    for d in dirs {
        if let Some(bin) = locate(&d) {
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

pub(crate) fn locate_chrome_headless_shell_in(dir: &Path) -> Option<PathBuf> {
    let rels = [
        "chrome-headless-shell-mac-arm64/chrome-headless-shell",
        "chrome-headless-shell-mac-x64/chrome-headless-shell",
        "chrome-headless-shell-linux64/chrome-headless-shell",
        "chrome-headless-shell-win64/chrome-headless-shell.exe",
        "chrome-headless-shell-win32/chrome-headless-shell.exe",
        "chrome-linux/headless_shell",
        "chrome-mac/headless_shell",
        "chrome-win/headless_shell.exe",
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

    let manifest_client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if allowed_manifest_url(attempt.url().as_str()) && attempt.previous().len() < 5 {
                attempt.follow()
            } else {
                attempt.error("untrusted Chrome manifest redirect")
            }
        }))
        .build()
        .map_err(|e| CdpError::Install(format!("create manifest client: {e}")))?;
    let manifest_resp = manifest_client
        .get(CFT_VERSIONS_URL)
        .send()
        .await
        .map_err(|e| CdpError::Install(format!("fetch CfT manifest: {e}")))?
        .error_for_status()
        .map_err(|e| CdpError::Install(format!("manifest HTTP status: {e}")))?;
    let raw_bytes = read_bounded_response(manifest_resp, MAX_MANIFEST_BYTES, "CfT manifest").await?;
    let raw = String::from_utf8(raw_bytes)
        .map_err(|e| CdpError::Install(format!("decode CfT manifest: {e}")))?;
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

    let download = cft_download_entry(stable, "chrome", platform).ok_or_else(|| {
        CdpError::Install(format!(
            "no Chrome for Testing download found for platform '{platform}'"
        ))
    })?;
    let download_url = download.0;
    let manifest_sha256 = download.1;
    let headless_download = cft_download_entry(stable, "chrome-headless-shell", platform);

    if !allowed_download_url(&download_url) {
        return Err(CdpError::Install("untrusted Chrome download URL".into()));
    }
    let client = reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(300))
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
    if !force_download && let Some(existing) = locate_chrome_binary_in(&target_dir) {
        let _ = ensure_cft_headless_shell(&client, &version, headless_download, false).await;
        return Ok(InstalledChrome {
            version,
            executable_path: existing.display().to_string(),
            source: "cache".to_string(),
        });
    }

    download_and_extract_cft_zip(
        &client,
        &download_url,
        manifest_sha256.as_deref(),
        Some("FARSITE_CHROME_SHA256"),
        &target_dir,
        "chrome.zip",
    )
    .await?;

    let bin = locate_chrome_binary_in(&target_dir).ok_or_else(|| {
        CdpError::Install(format!(
            "Chrome binary not found after extraction in {}",
            target_dir.display()
        ))
    })?;
    let _ = ensure_cft_headless_shell(&client, &version, headless_download, force_download).await;

    Ok(InstalledChrome {
        version,
        executable_path: bin.display().to_string(),
        source: "chrome_for_testing".to_string(),
    })
}

fn cft_download_entry(
    stable: &serde_json::Value,
    artifact: &str,
    platform: &str,
) -> Option<(String, Option<String>)> {
    stable["downloads"][artifact].as_array().and_then(|arr| {
        arr.iter()
            .find(|entry| entry["platform"].as_str() == Some(platform))
            .and_then(|entry| {
                entry["url"].as_str().map(|url| {
                    (
                        url.to_string(),
                        entry["sha256"].as_str().map(ToString::to_string),
                    )
                })
            })
    })
}

async fn ensure_cft_headless_shell(
    client: &reqwest::Client,
    version: &str,
    download: Option<(String, Option<String>)>,
    force_download: bool,
) -> Result<(), CdpError> {
    let Some((url, sha256)) = download else {
        return Ok(());
    };
    if !allowed_download_url(&url) {
        return Err(CdpError::Install(
            "untrusted Chrome headless-shell download URL".into(),
        ));
    }
    let target_dir = chrome_headless_shell_cache_root().join(version);
    if !force_download && locate_chrome_headless_shell_in(&target_dir).is_some() {
        return Ok(());
    }
    download_and_extract_cft_zip(
        client,
        &url,
        sha256.as_deref(),
        Some("FARSITE_CHROME_HEADLESS_SHELL_SHA256"),
        &target_dir,
        "chrome-headless-shell.zip",
    )
    .await
}

async fn download_and_extract_cft_zip(
    client: &reqwest::Client,
    download_url: &str,
    manifest_sha256: Option<&str>,
    env_sha256_key: Option<&str>,
    target_dir: &Path,
    zip_name: &str,
) -> Result<(), CdpError> {
    farsite_runtime::reject_symlink_ancestors(target_dir).map_err(CdpError::Install)?;
    let parent = target_dir
        .parent()
        .ok_or_else(|| CdpError::Install("invalid target cache directory".into()))?;
    let staging = farsite_runtime::create_private_staging_dir(parent, ".cft-stage")
        .map_err(CdpError::Install)?;
    let result = async {
        let resp = client
            .get(download_url)
            .send()
            .await
            .map_err(|e| CdpError::Install(format!("download Chrome for Testing: {e}")))?
            .error_for_status()
            .map_err(|e| CdpError::Install(format!("download HTTP status: {e}")))?;
        let bytes = read_bounded_response(resp, MAX_ARCHIVE_BYTES, "Chrome archive").await?;
        if let Some(expected) = manifest_sha256 {
            verify_sha256(&bytes, expected)?;
        }
        if let Some(key) = env_sha256_key
            && let Ok(expected) = std::env::var(key)
        {
            verify_sha256(&bytes, &expected)?;
        }
        validate_zip_archive_bytes(&bytes).map_err(CdpError::Install)?;

        let zip_path = staging.join(zip_name);
        let extracted = staging.join("extracted");
        std::fs::create_dir(&extracted)
            .map_err(|e| CdpError::Install(format!("create extract dir: {e}")))?;
        std::fs::write(&zip_path, &bytes)
            .map_err(|e| CdpError::Install(format!("write zip: {e}")))?;

        let status = if cfg!(target_os = "windows") {
            std::process::Command::new("powershell")
                .env("FARSITE_ZIP", &zip_path)
                .env("FARSITE_DST", &extracted)
                .args(["-NoProfile", "-Command",
                    "$ErrorActionPreference = 'Stop'; Expand-Archive -LiteralPath $env:FARSITE_ZIP -DestinationPath $env:FARSITE_DST -Force"])
                .status()
        } else {
            std::process::Command::new("unzip")
                .args(["-q", "-o"]).arg(&zip_path).arg("-d").arg(&extracted)
                .status()
        }
        .map_err(|e| CdpError::Install(format!("extract Chrome zip: {e}")))?;

        let _ = std::fs::remove_file(&zip_path);
        if !status.success() {
            return Err(CdpError::Install("archive extraction failed".into()));
        }
        verify_extracted_tree_confined(&extracted).map_err(CdpError::Install)?;
        if let Ok(meta) = std::fs::symlink_metadata(target_dir) {
            if meta.file_type().is_symlink() {
                return Err(CdpError::Install("refusing symlinked cache target".into()));
            }
            std::fs::remove_dir_all(target_dir)
                .map_err(|e| CdpError::Install(format!("remove existing cache dir: {e}")))?;
        }
        std::fs::rename(&extracted, target_dir)
            .map_err(|e| CdpError::Install(format!("install extracted Chrome dir: {e}")))?;
        Ok(())
    }
    .await;
    let _ = std::fs::remove_dir_all(&staging);
    result
}

/// Force a fresh CfT install, then remove older cached versions.
pub async fn update_chrome() -> Result<InstalledChrome, CdpError> {
    let installed = ensure_chrome(true).await?;
    let root = chrome_cache_root();
    let keep = Path::new(&installed.executable_path)
        .ancestors()
        .find(|path| path.parent() == Some(root.as_path()))
        .map(Path::to_path_buf);
    for path in cached_browser_dirs(&root)? {
        if Some(&path) != keep.as_ref() {
            std::fs::remove_dir_all(&path).map_err(|e| {
                CdpError::Install(format!("remove old Chrome cache {}: {e}", path.display()))
            })?;
        }
    }
    let hs_root = chrome_headless_shell_cache_root();
    let hs_keep = hs_root.join(&installed.version);
    for path in cached_browser_dirs(&hs_root)? {
        if path != hs_keep {
            std::fs::remove_dir_all(&path).map_err(|e| {
                CdpError::Install(format!("remove old Chrome cache {}: {e}", path.display()))
            })?;
        }
    }
    Ok(installed)
}

/// Remove cached Chrome for Testing version directories and return their paths.
pub fn clean_chrome_cache() -> Result<Vec<String>, CdpError> {
    let mut paths = cached_browser_dirs(&chrome_cache_root())?;
    paths.extend(cached_browser_dirs(&chrome_headless_shell_cache_root())?);
    for path in &paths {
        std::fs::remove_dir_all(path).map_err(|e| {
            CdpError::Install(format!("remove Chrome cache {}: {e}", path.display()))
        })?;
    }
    Ok(paths
        .iter()
        .map(|path| path.display().to_string())
        .collect())
}

fn cached_browser_dirs(root: &Path) -> Result<Vec<PathBuf>, CdpError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(CdpError::Install(format!("read Chrome cache: {error}"))),
    };
    entries
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| CdpError::Install(format!("read Chrome cache entry: {error}")))
        })
        .filter_map(|entry| match entry {
            Ok(path) if path.is_dir() => Some(Ok(path)),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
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
    fn verify_sha256_accepts_match_and_rejects_mismatch() {
        let _sandbox = farsite_testkit::TestSandbox::new("chrome-sha256");
        let hash = sha256_hex(b"abc");
        assert_eq!(
            hash,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(verify_sha256(b"abc", &hash).is_ok());
        assert!(verify_sha256(b"abc", &"0".repeat(64)).is_err());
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
