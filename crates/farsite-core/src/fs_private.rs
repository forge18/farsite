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
    builder.create(path)?;
    #[cfg(windows)]
    restrict_windows_owner_acl(path)?;
    Ok(())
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
        #[cfg(windows)]
        restrict_windows_owner_acl(&staging)?;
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
    #[cfg(windows)]
    if result.is_ok() {
        restrict_windows_owner_acl(path)?;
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
    let lock_path = Path::new(&path);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock_path)?;
    #[cfg(windows)]
    restrict_windows_owner_acl(lock_path)?;
    Ok(file)
}

#[cfg(windows)]
pub fn restrict_windows_owner_acl(path: &Path) -> std::io::Result<()> {
    windows_acl::restrict(path)
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_acl {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    type Handle = *mut c_void;
    type Sid = *mut c_void;
    type Bool = i32;
    type Dword = u32;
    #[repr(C)]
    struct SidAndAttributes { sid: Sid, attributes: Dword }

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn OpenProcessToken(process: Handle, access: Dword, token: *mut Handle) -> Bool;
        fn GetTokenInformation(token: Handle, class: Dword, buffer: *mut c_void, length: Dword, needed: *mut Dword) -> Bool;
        fn ConvertSidToStringSidW(sid: Sid, text: *mut *mut u16) -> Bool;
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(text: *const u16, revision: Dword, descriptor: *mut *mut c_void, size: *mut Dword) -> Bool;
        fn GetSecurityDescriptorDacl(descriptor: *mut c_void, present: *mut Bool, dacl: *mut *mut c_void, defaulted: *mut Bool) -> Bool;
        fn SetNamedSecurityInfoW(name: *mut u16, object_type: Dword, information: Dword, owner: Sid, group: Sid, dacl: *mut c_void, sacl: *mut c_void) -> Dword;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> Handle;
        fn CloseHandle(handle: Handle) -> Bool;
        fn LocalFree(memory: Handle) -> Handle;
    }

    pub(super) fn restrict(path: &Path) -> std::io::Result<()> {
        const TOKEN_QUERY: Dword = 0x0008;
        const TOKEN_USER: Dword = 1;
        const SE_FILE_OBJECT: Dword = 1;
        const ACL_INFO: Dword = 0x0000_0004 | 0x8000_0000;
        let directory = std::fs::metadata(path)?.is_dir();
        let fail = || std::io::Error::last_os_error();
        let mut token = std::ptr::null_mut();
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 { return Err(fail()); }
        let result = (|| {
            let mut needed = 0;
            unsafe { GetTokenInformation(token, TOKEN_USER, std::ptr::null_mut(), 0, &mut needed); }
            if needed == 0 { return Err(fail()); }
            let words = (needed as usize).div_ceil(std::mem::size_of::<usize>());
            let mut buffer = vec![0usize; words];
            if unsafe { GetTokenInformation(token, TOKEN_USER, buffer.as_mut_ptr().cast(), needed, &mut needed) } == 0 { return Err(fail()); }
            let user = buffer.as_ptr().cast::<SidAndAttributes>();
            let mut sid_text = std::ptr::null_mut();
            if unsafe { ConvertSidToStringSidW((*user).sid, &mut sid_text) } == 0 { return Err(fail()); }
            let sid = unsafe {
                let mut len = 0;
                while *sid_text.add(len) != 0 { len += 1; }
                std::string::String::from_utf16(std::slice::from_raw_parts(sid_text, len)).map_err(|_| fail())?
            };
            unsafe { LocalFree(sid_text.cast()); }
            let acl = if directory { "D:P(A;OICI;FA;;;" } else { "D:P(A;;FA;;;" };
            let sddl: Vec<u16> = format!("{acl}{sid})").encode_utf16().chain(Some(0)).collect();
            let mut descriptor = std::ptr::null_mut();
            if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) } == 0 { return Err(fail()); }
            let mut present = 0;
            let mut defaulted = 0;
            let mut dacl = std::ptr::null_mut();
            let got_dacl = unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) };
            let status = if got_dacl == 0 || present == 0 { 1 } else {
                let mut name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
                unsafe { SetNamedSecurityInfoW(name.as_mut_ptr(), SE_FILE_OBJECT, ACL_INFO, std::ptr::null_mut(), std::ptr::null_mut(), dacl, std::ptr::null_mut()) }
            };
            unsafe { LocalFree(descriptor); }
            if status == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(status as i32)) }
        })();
        unsafe { CloseHandle(token); }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/core-fs-tests")
                .join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
    }

    #[test]
    fn random_bytes_and_hex_encode() {
        let bytes = random_bytes::<32>().unwrap();
        assert!(bytes.iter().any(|byte| *byte != 0));
        assert_eq!(hex_encode(&[0, 1, 0xab, 0xff]), "0001abff");
        assert_eq!(hex_encode(&[]), "");
    }

    #[test]
    fn owner_only_file_writes_bytes_and_private_mode() {
        let dir = TestDir::new();
        let path = dir.0.join("secret");
        write_owner_only_file(&path, b"credential", false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"credential");
        #[cfg(unix)] {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
        }
    }

    #[test]
    fn owner_only_file_rejects_symlink_and_invalid_targets() {
        let dir = TestDir::new();
        let target = dir.0.join("target");
        std::fs::write(&target, b"keep").unwrap();
        #[cfg(unix)] {
            let link = dir.0.join("link");
            std::os::unix::fs::symlink(&target, &link).unwrap();
            assert_eq!(write_owner_only_file(&link, b"replace", false).unwrap_err().kind(), std::io::ErrorKind::PermissionDenied);
            assert_eq!(std::fs::read(&target).unwrap(), b"keep");
        }
        assert!(write_owner_only_file(&dir.0.join("absent").join("child"), b"x", false).is_err());
        assert!(write_owner_only_file(&dir.0, b"x", false).is_err());
    }
}
