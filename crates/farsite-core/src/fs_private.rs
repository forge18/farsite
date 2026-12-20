//! Private owner-only filesystem helpers, CSPRNG tokens, constant-time comparisons,
//! and daemon socket lock files shared across `farsite` daemons.

use std::fs::{File, OpenOptions};
use std::path::Path;

/// Fill a fixed-size buffer from the operating system's CSPRNG (`getrandom`).
pub fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf).map_err(|e| format!("OS CSPRNG error: {e}"))?;
    Ok(buf)
}

/// Encode bytes as lowercase hex.
pub fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Constant-time byte-slice comparison to avoid timing side channels on MAC/token checks.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Create private directories without widening or changing ancestor permissions.
pub fn create_owner_only_dir(path: &Path) -> std::io::Result<()> {
    reject_symlink_path(path)?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(path)
}

/// Stage sensitive output in a private sibling, then publish it atomically.
/// The exclusive variant also prevents replacement of an existing key.
pub fn write_owner_only_file(path: &Path, bytes: &[u8], create_new: bool) -> std::io::Result<()> {
    reject_symlink_path(path)?;
    use std::io::Write;
    let nonce = hex_encode(&random_bytes::<16>().map_err(std::io::Error::other)?);
    let staging = path.with_file_name(format!(".farsite-{nonce}.tmp"));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&staging)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if create_new {
            std::fs::hard_link(&staging, path)
        } else {
            std::fs::rename(&staging, path)
        }
    })();
    if create_new || result.is_err() {
        let _ = std::fs::remove_file(&staging);
    }
    result
}

pub fn reject_symlink_path(path: &Path) -> std::io::Result<()> {
    for component in path
        .ancestors()
        .filter(|component| !component.as_os_str().is_empty())
    {
        match std::fs::symlink_metadata(component) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                #[cfg(target_os = "macos")]
                if component == Path::new("/tmp") || component == Path::new("/var") {
                    continue;
                }
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "refusing to access symlinked path",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// Open a lockfile alongside a daemon socket after validating private parent permissions.
pub fn open_socket_lock(socket: &Path, suffix: &str) -> std::io::Result<File> {
    {
        let parent = socket
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        create_owner_only_dir(parent)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let metadata = std::fs::symlink_metadata(parent)?;
            if !metadata.is_dir() || metadata.permissions().mode() & 0o022 != 0 {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "socket parent must be a private directory",
                ));
            }
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    let mut path = socket.as_os_str().to_os_string();
    path.push(suffix);
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}
