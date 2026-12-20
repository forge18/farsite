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

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), CdpError> {
    if expected.len() != 64 || !expected.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CdpError::Install(
            "invalid expected SHA-256 checksum".into(),
        ));
    }
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(CdpError::Install(format!(
            "Chrome archive SHA-256 mismatch: expected {expected}, got {actual}"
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
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            [a, b, c, d, e, f, g, hh] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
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

    let download = stable["downloads"]["chrome"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|entry| entry["platform"].as_str() == Some(platform))
                .and_then(|entry| {
                    entry["url"]
                        .as_str()
                        .map(|url| (url, entry["sha256"].as_str()))
                })
        })
        .ok_or_else(|| {
            CdpError::Install(format!(
                "no Chrome for Testing download found for platform '{platform}'"
            ))
        })?;
    let download_url = download.0.to_string();
    let manifest_sha256 = download.1;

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
    if !force_download && let Some(existing) = locate_chrome_binary_in(&target_dir) {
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
    if let Some(expected) = manifest_sha256 {
        verify_sha256(&bytes, expected)?;
    }
    if let Ok(expected) = std::env::var("FARSITE_CHROME_SHA256") {
        verify_sha256(&bytes, &expected)?;
    }
    std::fs::write(&zip_path, &bytes).map_err(|e| CdpError::Install(format!("write zip: {e}")))?;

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
    Ok(installed)
}

/// Remove cached Chrome for Testing version directories and return their paths.
pub fn clean_chrome_cache() -> Result<Vec<String>, CdpError> {
    let root = chrome_cache_root();
    let paths = cached_browser_dirs(&root)?;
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
