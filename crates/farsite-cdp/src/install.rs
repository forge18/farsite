//! Official Chrome for Testing installer (`farsite install chrome`) and cache discovery.

use crate::launcher::find_chrome_binary;
use crate::transport::CdpError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const CFT_VERSIONS_URL: &str =
    "https://googlechromelabs.github.io/chrome-for-testing/last-known-good-versions-with-downloads.json";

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
        .bytes()
        .await
        .map_err(|e| CdpError::Install(format!("read download stream: {e}")))?;
    std::fs::write(&zip_path, &bytes)
        .map_err(|e| CdpError::Install(format!("write zip: {e}")))?;

    // Extract with system unzip / tar so we keep zero extra C zip dependencies.
    let status = if cfg!(target_os = "windows") {
        let zip_ps = farsite_proto::format_display_path(&zip_path).replace('\'', "''");
        let dst_ps = farsite_proto::format_display_path(&target_dir).replace('\'', "''");
        std::process::Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                &format!("Expand-Archive -Path '{zip_ps}' -DestinationPath '{dst_ps}' -Force"),
            ])
            .status()
    } else {
        std::process::Command::new("unzip")
            .args([
                "-q",
                "-o",
                &zip_path.display().to_string(),
                "-d",
                &target_dir.display().to_string(),
            ])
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
