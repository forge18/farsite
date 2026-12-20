//! Official Mozilla Firefox installer (`farsite install firefox`) and cache discovery.

use crate::launcher::find_firefox_binary;
use crate::transport::BidiError;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const FIREFOX_VERSIONS_URL: &str = "https://product-details.mozilla.org/1.0/firefox_versions.json";

fn validate_release_version(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 64
        && !v.starts_with('.')
        && !v.ends_with('.')
        && !v.contains("..")
        && v.bytes().all(|b| b.is_ascii_digit() || b == b'.')
}

fn safe_archive_entry(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.contains('\\')
        && !name
            .split('/')
            .any(|part| part.trim_end_matches(' ') == ".." || part.contains(':'))
}

fn validate_archive_listing(output: std::process::Output) -> Result<(), BidiError> {
    let listing = std::str::from_utf8(&output.stdout)
        .map_err(|_| BidiError::Install("non-UTF-8 archive listing".into()))?;
    if !output.status.success() || listing.is_empty() || !listing.lines().all(safe_archive_entry) {
        return Err(BidiError::Install(
            "unsafe or unreadable archive entries".into(),
        ));
    }
    Ok(())
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), BidiError> {
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BidiError::Install(
            "invalid expected Firefox SHA-256 checksum".into(),
        ));
    }
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(BidiError::Install(format!(
            "Firefox archive SHA-256 mismatch: expected {expected}, got {actual}"
        )));
    }
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = data.to_vec();
    let bit_len = (padded.len() as u64).wrapping_mul(8);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, bytes) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(bytes.try_into().expect("four-byte word"));
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut z] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = z
                .wrapping_add(s1)
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            [a, b, c, d, e, f, g, z] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, z]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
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
}
