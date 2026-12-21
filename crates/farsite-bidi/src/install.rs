//! Official Mozilla Firefox installer (`farsite install firefox`) and cache discovery.

use crate::launcher::find_firefox_binary;
use crate::transport::BidiError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FIREFOX_VERSIONS_URL: &str = "https://product-details.mozilla.org/1.0/firefox_versions.json";

use farsite_runtime::install_support::{validate_release_version, verify_sha256_hex};
#[cfg(test)]
use farsite_runtime::install_support::safe_archive_entry;

fn validate_archive_listing(output: std::process::Output) -> Result<(), BidiError> {
    farsite_runtime::install_support::validate_archive_listing(output).map_err(BidiError::Install)
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), BidiError> {
    verify_sha256_hex("Firefox", bytes, expected).map_err(BidiError::Install)
}

fn parse_sha256sums(contents: &str, artifact_path: &str) -> Option<String> {
    contents.lines().find_map(|line| {
        let (hash, path) = line.trim().split_once(char::is_whitespace)?;
        let path = path.trim().trim_start_matches('*').replace("%20", " ");
        (path == artifact_path.replace("%20", " ")
            && hash.len() == 64
            && hash.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .then(|| hash.to_string())
    })
}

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
        .error_for_status()
        .map_err(|e| BidiError::Install(format!("manifest HTTP status: {e}")))?
        .text()
        .await
        .map_err(|e| BidiError::Install(format!("read Firefox versions: {e}")))?;
    let meta: serde_json::Value = serde_json::from_str(&raw)
        .map_err(|e| BidiError::Install(format!("parse Firefox versions: {e}")))?;
    let version = meta["LATEST_FIREFOX_VERSION"]
        .as_str()
        .ok_or_else(|| BidiError::Install("missing LATEST_FIREFOX_VERSION".into()))?
        .to_string();
    if !validate_release_version(&version) {
        return Err(BidiError::Install("invalid release version".into()));
    }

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
    if !force_download && let Some(existing) = locate_firefox_binary_in(&target_dir) {
        return Ok(InstalledFirefox {
            version,
            executable_path: existing.display().to_string(),
            source: "cache".to_string(),
        });
    }

    std::fs::create_dir_all(&target_dir)
        .map_err(|e| BidiError::Install(format!("create cache dir: {e}")))?;

    let client = reqwest::Client::new();
    let response = client
        .get(&url)
        .send()
        .await
        .map_err(|e| BidiError::Install(format!("download Firefox {version}: {e}")))?
        .error_for_status()
        .map_err(|e| BidiError::Install(format!("download HTTP status: {e}")))?;
    let artifact_path = response
        .url()
        .path()
        .split_once(&format!("/releases/{version}/"))
        .map(|(_, path)| path.to_string());
    let bytes = response
        .bytes()
        .await
        .map_err(|e| BidiError::Install(format!("read Firefox download: {e}")))?;
    let expected = if let Ok(override_hash) = std::env::var("FARSITE_FIREFOX_SHA256") {
        override_hash
    } else {
        let sums_url =
            format!("https://archive.mozilla.org/pub/firefox/releases/{version}/SHA256SUMS");
        let sums = client
            .get(sums_url)
            .send()
            .await
            .map_err(|e| BidiError::Install(format!("fetch Firefox SHA256SUMS: {e}")))?
            .error_for_status()
            .map_err(|e| BidiError::Install(format!("SHA256SUMS HTTP status: {e}")))?
            .text()
            .await
            .map_err(|e| BidiError::Install(format!("read Firefox SHA256SUMS: {e}")))?;
        let artifact = artifact_path.ok_or_else(|| {
            BidiError::Install("cannot identify Firefox archive in Mozilla release URL".into())
        })?;
        parse_sha256sums(&sums, &artifact).ok_or_else(|| {
            BidiError::Install(format!("Firefox SHA256SUMS has no checksum for {artifact}"))
        })?
    };
    verify_sha256(&bytes, &expected)?;
    if force_download && target_dir.exists() {
        std::fs::remove_dir_all(&target_dir)
            .map_err(|e| BidiError::Install(format!("remove old Firefox version: {e}")))?;
        std::fs::create_dir_all(&target_dir)
            .map_err(|e| BidiError::Install(format!("recreate Firefox cache dir: {e}")))?;
    }

    if cfg!(target_os = "linux") {
        let tar_path = target_dir.join("firefox.tar.xz");
        std::fs::write(&tar_path, &bytes)
            .map_err(|e| BidiError::Install(format!("write tarball: {e}")))?;
        let listing = std::process::Command::new("tar")
            .args(["-P", "-tf"])
            .arg(&tar_path)
            .output()
            .map_err(|e| BidiError::Install(format!("list tarball: {e}")))?;
        validate_archive_listing(listing)?;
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
        let ini_path = target_dir.join("install.ini");
        std::fs::write(&ini_path, windows_firefox_install_ini(&target_dir))
            .map_err(|e| BidiError::Install(format!("write installer ini: {e}")))?;
        let mut cmd = std::process::Command::new(&installer_path);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.raw_arg(format!("/INI=\"{}\"", ini_path.display()));
        }
        #[cfg(not(windows))]
        cmd.arg(format!("/INI={}", ini_path.display()));
        let status = cmd
            .status()
            .map_err(|e| BidiError::Install(format!("failed to run Firefox installer: {e}")))?;
        let _ = std::fs::remove_file(&ini_path);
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

/// Force a fresh latest Firefox install, then remove older cached versions.
pub async fn update_firefox() -> Result<InstalledFirefox, BidiError> {
    let installed = ensure_firefox(true).await?;
    let root = firefox_cache_root();
    let keep = Path::new(&installed.executable_path)
        .ancestors()
        .find(|path| path.parent().is_some_and(|parent| parent == root))
        .map(Path::to_path_buf);
    for path in cached_browser_dirs(&root)? {
        if Some(&path) != keep.as_ref() {
            std::fs::remove_dir_all(&path).map_err(|e| {
                BidiError::Install(format!("remove old Firefox cache {}: {e}", path.display()))
            })?;
        }
    }
    Ok(installed)
}

/// Remove cached Firefox version directories and return their paths.
pub fn clean_firefox_cache() -> Result<Vec<String>, BidiError> {
    let root = firefox_cache_root();
    let paths = cached_browser_dirs(&root)?;
    for path in &paths {
        std::fs::remove_dir_all(path).map_err(|e| {
            BidiError::Install(format!("remove Firefox cache {}: {e}", path.display()))
        })?;
    }
    Ok(paths
        .iter()
        .map(|path| path.display().to_string())
        .collect())
}

fn cached_browser_dirs(root: &Path) -> Result<Vec<PathBuf>, BidiError> {
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(BidiError::Install(format!("read Firefox cache: {error}"))),
    };
    entries
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| BidiError::Install(format!("read Firefox cache entry: {error}")))
        })
        .filter_map(|entry| match entry {
            Ok(path) if path.is_dir() => Some(Ok(path)),
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

fn windows_firefox_install_ini(target_dir: &Path) -> String {
    format!(
        "[Install]\r\nInstallDirectoryPath={}\r\nDesktopShortcut=false\r\nStartMenuShortcuts=false\r\nTaskbarShortcut=false\r\nMaintenanceService=false\r\nRegisterDefaultAgent=false\r\nPreventRebootRequired=true\r\n",
        target_dir.display()
    )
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
    fn parses_mozilla_sha256sums_by_archive_path() {
        let _sandbox = farsite_testkit::TestSandbox::new("firefox-sha256sums");
        let sums = format!("{}  linux-x86_64/en-US/firefox.tar.xz\n", "a".repeat(64));
        assert_eq!(
            parse_sha256sums(&sums, "linux-x86_64/en-US/firefox.tar.xz"),
            Some("a".repeat(64))
        );
        assert_eq!(parse_sha256sums(&sums, "win64/en-US/firefox.exe"), None);
        assert!(
            verify_sha256(
                b"abc",
                "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
            )
            .is_ok()
        );
    }

    #[test]
    fn windows_install_ini_preserves_spaces_and_disables_shortcuts() {
        let ini = windows_firefox_install_ini(Path::new(r"C:\Users\me space\farsite\162.0.2"));
        assert!(ini.contains("InstallDirectoryPath=C:\\Users\\me space\\farsite\\162.0.2\r\n"));
        assert!(ini.contains("DesktopShortcut=false\r\n"));
        assert!(ini.contains("MaintenanceService=false\r\n"));
    }
}
