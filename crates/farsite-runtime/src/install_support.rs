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

/// Validate a ZIP archive's central directory before extraction:
/// - checks every filename with `safe_archive_entry` and verifies local header name agreement,
/// - rejects Unix special files (FIFO, char/block device, socket),
/// - rejects archives where any entry writes through a symlink entry prefix.
pub fn validate_zip_archive_bytes(bytes: &[u8]) -> Result<(), String> {
    let tail_start = bytes.len().saturating_sub(22 + u16::MAX as usize);
    let eocd = (tail_start..bytes.len().saturating_sub(21))
        .rev()
        .find(|offset| {
            bytes.get(*offset..*offset + 4) == Some(&[0x50, 0x4b, 0x05, 0x06])
                && bytes
                    .get(*offset + 20..*offset + 22)
                    .and_then(|v| v.try_into().ok())
                    .map(u16::from_le_bytes)
                    .is_some_and(|comment| *offset + 22 + usize::from(comment) == bytes.len())
        })
        .ok_or_else(|| "invalid ZIP central directory".to_owned())?;
    let entries = zip_u16(bytes, eocd + 10)?;
    let central_size = zip_u32(bytes, eocd + 12)? as usize;
    let central_start = zip_u32(bytes, eocd + 16)? as usize;
    if zip_u16(bytes, eocd + 4)? != 0
        || zip_u16(bytes, eocd + 6)? != 0
        || zip_u16(bytes, eocd + 8)? != entries
    {
        return Err("multi-disk ZIP archives are unsupported".to_owned());
    }
    if entries == u16::MAX || central_size == u32::MAX as usize || central_start == u32::MAX as usize
    {
        return Err("ZIP64 archives are unsupported".to_owned());
    }
    let central_end = central_start
        .checked_add(central_size)
        .filter(|end| *end <= eocd)
        .ok_or_else(|| "invalid ZIP central directory bounds".to_owned())?;
    let mut cursor = central_start;
    let mut names = Vec::with_capacity(usize::from(entries));
    let mut symlinks = Vec::new();
    for _ in 0..entries {
        if bytes.get(cursor..cursor + 4) != Some(&[0x50, 0x4b, 0x01, 0x02]) {
            return Err("invalid ZIP central directory entry".to_owned());
        }
        let version_made_by = zip_u16(bytes, cursor + 4)?;
        let name_len = usize::from(zip_u16(bytes, cursor + 28)?);
        let extra_len = usize::from(zip_u16(bytes, cursor + 30)?);
        let comment_len = usize::from(zip_u16(bytes, cursor + 32)?);
        let external_attr = zip_u32(bytes, cursor + 38)?;
        let local = zip_u32(bytes, cursor + 42)? as usize;
        let name_start = cursor
            .checked_add(46)
            .ok_or_else(|| "invalid ZIP entry".to_owned())?;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|end| *end <= central_end)
            .ok_or_else(|| "invalid ZIP filename bounds".to_owned())?;
        let name_bytes = &bytes[name_start..name_end];
        let name = std::str::from_utf8(name_bytes)
            .map_err(|_| "non-UTF-8 ZIP entry filename".to_owned())?;
        if name.contains('\0') || !safe_archive_entry(name) {
            return Err(format!("unsafe ZIP entry: {name}"));
        }
        if bytes.get(local..local + 4) != Some(&[0x50, 0x4b, 0x03, 0x04]) {
            return Err("invalid ZIP local header".to_owned());
        }
        let local_name_start = local
            .checked_add(30)
            .ok_or_else(|| "invalid ZIP local header".to_owned())?;
        let local_name_len = usize::from(zip_u16(bytes, local + 26)?);
        let local_name_end = local_name_start
            .checked_add(local_name_len)
            .filter(|end| *end <= central_start)
            .ok_or_else(|| "invalid ZIP local filename bounds".to_owned())?;
        if &bytes[local_name_start..local_name_end] != name_bytes {
            return Err(format!("mismatched ZIP local filename for {name}"));
        }
        if (version_made_by >> 8) == 3 {
            let mode = (external_attr >> 16) & 0o170_000;
            if matches!(mode, 0o010_000 | 0o020_000 | 0o060_000 | 0o140_000) {
                return Err(format!("special file disallowed in ZIP archive: {name}"));
            }
            if mode == 0o120_000 {
                symlinks.push(name.trim_end_matches('/').to_string());
            }
        }
        names.push(name.to_string());
        cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|next| *next <= central_end)
            .ok_or_else(|| "invalid ZIP entry bounds".to_owned())?;
    }
    if cursor != central_end {
        return Err("invalid ZIP central directory length".to_owned());
    }
    for link in &symlinks {
        let prefix = format!("{link}/");
        if names.iter().any(|entry| entry.starts_with(&prefix)) {
            return Err(format!("ZIP archive traverses through symlink '{link}'"));
        }
    }
    Ok(())
}

/// Verify an extracted directory tree contains no special files and no symlinks escaping `root`.
pub fn verify_extracted_tree_confined(root: &std::path::Path) -> Result<(), String> {
    let canonical_root = root
        .canonicalize()
        .map_err(|e| format!("canonicalize extracted dir: {e}"))?;
    let mut stack = vec![canonical_root.clone()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir)
            .map_err(|e| format!("read extracted dir '{}': {e}", dir.display()))?;
        for entry in entries {
            let entry = entry.map_err(|e| format!("read extracted entry: {e}"))?;
            let path = entry.path();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|e| format!("stat extracted '{}': {e}", path.display()))?;
            let ft = meta.file_type();
            #[cfg(unix)]
            {
                use std::os::unix::fs::FileTypeExt as _;
                if ft.is_fifo() || ft.is_char_device() || ft.is_block_device() || ft.is_socket() {
                    return Err(format!("special file disallowed in archive: {}", path.display()));
                }
            }
            if ft.is_symlink() {
                let target = std::fs::read_link(&path)
                    .map_err(|e| format!("read symlink '{}': {e}", path.display()))?;
                if target.is_absolute() {
                    return Err(format!("absolute symlink disallowed in archive: {}", path.display()));
                }
                let parent = path.parent().unwrap_or(&canonical_root);
                let lexical = normalize_lexical(&parent.join(&target));
                if !lexical.starts_with(&canonical_root) {
                    return Err(format!("escaping symlink disallowed in archive: {}", path.display()));
                }
                if let Ok(resolved) = path.canonicalize()
                    && !resolved.starts_with(&canonical_root)
                {
                    return Err(format!("symlink resolves outside archive root: {}", path.display()));
                }
            } else if ft.is_dir() {
                stack.push(path);
            }
        }
    }
    Ok(())
}

fn normalize_lexical(path: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn zip_u16(bytes: &[u8], offset: usize) -> Result<u16, String> {
    bytes
        .get(offset..offset + 2)
        .and_then(|v| v.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| "invalid ZIP metadata".to_owned())
}

fn zip_u32(bytes: &[u8], offset: usize) -> Result<u32, String> {
    bytes
        .get(offset..offset + 4)
        .and_then(|v| v.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| "invalid ZIP metadata".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_zip(entries: &[(&str, &[u8], u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for (name, data, mode) in entries {
            let offset = out.len() as u32;
            let nb = name.as_bytes();
            out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(data.len() as u32).to_le_bytes());
            out.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes());
            out.extend_from_slice(nb);
            out.extend_from_slice(data);
            central.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02, 20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(data.len() as u32).to_le_bytes());
            central.extend_from_slice(&(nb.len() as u16).to_le_bytes());
            central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            central.extend_from_slice(&(mode << 16).to_le_bytes());
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(nb);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);
        out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06, 0, 0, 0, 0]);
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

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

    #[test]
    fn zip_validator_blocks_symlink_traversal_and_special_files_while_allowing_bundle_links() {
        let valid = build_zip(&[
            ("App.app/Versions/A/bin", b"ok", 0o100_755),
            ("App.app/Versions/Current", b"A", 0o120_777),
        ]);
        assert!(validate_zip_archive_bytes(&valid).is_ok());

        let traversal = build_zip(&[
            ("dir", b"/tmp", 0o120_777),
            ("dir/pwned", b"x", 0o100_644),
        ]);
        assert!(validate_zip_archive_bytes(&traversal).unwrap_err().contains("traverses through symlink"));

        let fifo = build_zip(&[("pipe", b"", 0o010_600)]);
        assert!(validate_zip_archive_bytes(&fifo).unwrap_err().contains("special file"));
    }

    #[test]
    fn extracted_tree_confinement_rejects_escaping_symlinks() {
        let sandbox = farsite_testkit::TestSandbox::new("extract-confine");
        let root = sandbox.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/file"), b"ok").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("file", root.join("sub/good")).unwrap();
            assert!(verify_extracted_tree_confined(&root).is_ok());
            std::os::unix::fs::symlink("../../outside", root.join("sub/bad")).unwrap();
            assert!(verify_extracted_tree_confined(&root).unwrap_err().contains("escaping symlink"));
        }
    }
}
