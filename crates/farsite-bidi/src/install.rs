//! Official Mozilla Firefox installer (`farsite install firefox`) and cache discovery.

use crate::launcher::find_firefox_binary;
use crate::transport::BidiError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FIREFOX_VERSIONS_URL: &str =
    "https://product-details.mozilla.org/1.0/firefox_versions.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledFirefox {
    pub version: String,
    pub executable_path: String,
    pub source: String,
}

pub fn firefox_cache_root() -> PathBuf {
    farsite_proto::farsite_cache_dir()
        .join("browsers")
        .join("firefox")
}

pub fn find_installed_firefox() -> Option<PathBuf> {
    let root = firefox_cache_root();
    let entries = std::fs::read_dir(&root).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.reverse();
    for d in dirs {
        if let Some(bin) = locate_firefox_binary_in(&d) {
            return Some(bin);
        }
    }
    None
}

fn locate_firefox_binary_in(dir: &Path) -> Option<PathBuf> {
    let rels = [
        "Firefox.app/Contents/MacOS/firefox",
        "firefox/firefox",
        "firefox/firefox.exe",
        "firefox.exe",
    ];
    for r in rels {
        let p = dir.join(r);
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

/// Resolve the latest stable Firefox release version and official Mozilla download URL.
pub async fn resolve_firefox_download() -> Result<(String, String), BidiError> {
    let client = reqwest::Client::new();
    let raw = client
        .get(FIREFOX_VERSIONS_URL)
        .send()
        .await
        .map_err(|e| BidiError::Install(format!("fetch Firefox versions: {e}")))?
        .text()
        .await
        .map_err(|e| BidiError::Install(format!("read Firefox versions: {e}")))?;
    let meta: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| BidiError::Install(format!("parse Firefox versions: {e}")))?;
    let version = meta["LATEST_FIREFOX_VERSION"]
        .as_str()
        .ok_or_else(|| BidiError::Install("missing LATEST_FIREFOX_VERSION".into()))?
        .to_string();

    let url = match std::env::consts::OS {
        "macos" => format!(
            "https://download.mozilla.org/?product=firefox-{version}-SSL&os=osx&lang=en-US"
        ),
        "linux" => format!(
            "https://download.mozilla.org/?product=firefox-{version}-SSL&os=linux64&lang=en-US"
        ),
        "windows" => format!(
            "https://download.mozilla.org/?product=firefox-{version}-SSL&os=win64&lang=en-US"
        ),
        other => {
            return Err(BidiError::Install(format!(
                "unsupported OS '{other}' for automatic Firefox install"
            )));
        }
    };

    Ok((version, url))
}

/// Ensure Firefox is available; detects system/cached installs unless `force_download` is set.
pub async fn ensure_firefox(force_download: bool) -> Result<InstalledFirefox, BidiError> {
    if !force_download && let Some(existing) = find_firefox_binary() {
        return Ok(InstalledFirefox {
            version: "detected".to_string(),
            executable_path: existing.display().to_string(),
            source: "system_or_cache".to_string(),
        });
    }

    let (version, url) = resolve_firefox_download().await?;
    let target_dir = firefox_cache_root().join(&version);
    if let Some(existing) = locate_firefox_binary_in(&target_dir) {
        return Ok(InstalledFirefox {
            version,
            executable_path: existing.display().to_string(),
            source: "cache".to_string(),
        });
    }

    std::fs::create_dir_all(&target_dir)
        .map_err(|e| BidiError::Install(format!("create cache dir: {e}")))?;

    let client = reqwest::Client::new();
    let bytes = client
        .get(&url)
        .send()
        .await
        .map_err(|e| BidiError::Install(format!("download Firefox {version}: {e}")))?
        .bytes()
        .await
        .map_err(|e| BidiError::Install(format!("read Firefox download: {e}")))?;

    if cfg!(target_os = "linux") {
        let tar_path = target_dir.join("firefox.tar.xz");
        std::fs::write(&tar_path, &bytes)
            .map_err(|e| BidiError::Install(format!("write tarball: {e}")))?;
        let status = std::process::Command::new("tar")
            .args([
                "-xf",
                &tar_path.display().to_string(),
                "-C",
                &target_dir.display().to_string(),
            ])
            .status()
            .map_err(|e| BidiError::Install(format!("extract tarball: {e}")))?;
        let _ = std::fs::remove_file(&tar_path);
        if !status.success() {
            return Err(BidiError::Install("Firefox tarball extraction failed".into()));
        }
    } else if cfg!(target_os = "macos") {
        let dmg_path = target_dir.join("firefox.dmg");
        std::fs::write(&dmg_path, &bytes)
            .map_err(|e| BidiError::Install(format!("write dmg: {e}")))?;
        let mount_dir = target_dir.join("mnt");
        let _ = std::fs::create_dir_all(&mount_dir);
        let attach = std::process::Command::new("hdiutil")
            .args([
                "attach",
                "-nobrowse",
                "-quiet",
                "-mountpoint",
                &mount_dir.display().to_string(),
                &dmg_path.display().to_string(),
            ])
            .status()
            .map_err(|e| BidiError::Install(format!("hdiutil attach: {e}")))?;
        if !attach.success() {
            let _ = std::fs::remove_file(&dmg_path);
            return Err(BidiError::Install("failed to mount Firefox DMG".into()));
        }
        let cp = std::process::Command::new("cp")
            .args([
                "-R",
                &mount_dir.join("Firefox.app").display().to_string(),
                &target_dir.display().to_string(),
            ])
            .status();
        let _ = std::process::Command::new("hdiutil")
            .args(["detach", "-quiet", &mount_dir.display().to_string()])
            .status();
        let _ = std::fs::remove_dir_all(&mount_dir);
        let _ = std::fs::remove_file(&dmg_path);
        if !cp.is_ok_and(|s| s.success()) {
            return Err(BidiError::Install("failed to copy Firefox.app from DMG".into()));
        }
    } else if cfg!(target_os = "windows") {
        let installer_path = target_dir.join("firefox-setup.exe");
        std::fs::write(&installer_path, &bytes)
            .map_err(|e| BidiError::Install(format!("write installer: {e}")))?;
        let install_arg = format!(
            "/InstallDirectoryPath={}",
            farsite_proto::format_display_path(&target_dir)
        );
        let status = std::process::Command::new(&installer_path)
            .args(["/S", &install_arg])
            .status()
            .map_err(|e| BidiError::Install(format!("failed to run Firefox installer: {e}")))?;
        let _ = std::fs::remove_file(&installer_path);
        if !status.success() {
            return Err(BidiError::Install(format!(
                "silent Firefox installer failed with status {status}; set FARSITE_FIREFOX_PATH if already installed"
            )));
        }
    } else {
        return Err(BidiError::Install(format!(
            "downloaded Firefox {version} from {url}; install Firefox and set FARSITE_FIREFOX_PATH"
        )));
    }

    let bin = locate_firefox_binary_in(&target_dir).ok_or_else(|| {
        BidiError::Install(format!(
            "Firefox binary not found after install in {}",
            target_dir.display()
        ))
    })?;

    Ok(InstalledFirefox {
        version,
        executable_path: bin.display().to_string(),
        source: "mozilla_release".to_string(),
    })
}
