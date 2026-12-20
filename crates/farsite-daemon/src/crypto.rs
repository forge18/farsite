//! Cryptographic and owner-only filesystem primitives re-exported from `farsite-core`.

pub use farsite_core::fs_private::{
    constant_time_eq, create_owner_only_dir, hex_encode, random_bytes, reject_symlink_path,
    write_owner_only_file,
};
pub use farsite_core::sha256::{sha256_bytes, sha256_hex};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_file_replacement_preserves_exclusive_keys() {
        let sandbox = farsite_testkit::TestSandbox::new("private-write");
        let directory = sandbox.path().join("private");
        create_owner_only_dir(&directory).unwrap();
        let path = directory.join("secret");
        write_owner_only_file(&path, b"original", true).unwrap();
        assert!(write_owner_only_file(&path, b"overwrite", true).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
        write_owner_only_file(&path, b"latest", false).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"latest");
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(std::fs::metadata(directory).unwrap().permissions().mode() & 0o777, 0o700);
        }
    }

    #[test]
    fn sha256_matches_nist_test_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn owner_only_writes_reject_symlinks_without_touching_targets() {
        let sandbox = farsite_testkit::TestSandbox::new("private-symlink");
        let target_file = sandbox.path().join("target-file");
        std::fs::write(&target_file, b"preserved").unwrap();
        let file_link = sandbox.path().join("file-link");
        let target_dir = sandbox.path().join("target-dir");
        std::fs::create_dir(&target_dir).unwrap();
        let dir_link = sandbox.path().join("dir-link");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&target_file, &file_link).unwrap();
            std::os::unix::fs::symlink(&target_dir, &dir_link).unwrap();
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(&target_file, &file_link).unwrap();
            std::os::windows::fs::symlink_dir(&target_dir, &dir_link).unwrap();
        }
        assert_eq!(
            write_owner_only_file(&file_link, b"changed", false)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            write_owner_only_file(&dir_link.join("escaped"), b"changed", false)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            create_owner_only_dir(&dir_link).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert_eq!(std::fs::read(&target_file).unwrap(), b"preserved");
        assert!(std::fs::read_dir(target_dir).unwrap().next().is_none());
    }
}
