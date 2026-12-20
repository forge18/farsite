//! Shared browser-side JS runtime, multi-frame snapshot stitching, storage/checkpoint IR,
//! HAR serialization, emulation JS builders, multiplexed JSON-RPC WebSocket transport,
//! frame-ID packing, key dispatch metadata, and profile locks shared across
//! Chrome (`farsite-cdp`), Firefox (`farsite-bidi`), and WebKit (`farsite-webkit`).

pub mod install_support;
pub mod js_eval;
pub mod snapshot;
pub mod state;
#[cfg(feature = "ws")]
pub mod ws_rpc;

pub use js_eval::{
    DIAGNOSTICS_EVAL_JS, INLINE_SCRIPTS_JS, MEMORY_METRICS_EVAL_JS, ROUTE_HITS_EVAL_JS,
    STORAGE_SNAPSHOT_JS, VITALS_EVAL_JS, arm_file_chooser_js, build_browser_emulation_js,
    build_coverage_stop_js, check_toggle_js, html5_drag_js, inspect_node_js, locate_node_js,
    parse_margin_cm, parse_margin_inches, parse_margin_pt, prepare_action_js, sat_dec_atomic,
    select_option_js, select_options_js, set_checked_js, set_typed_value_js, set_value_js,
    url_origin, w3c_key_value,
};
pub use snapshot::{
    FrameSnapshotPayload, IframeRect, collect_snapshot_expr, decode_frame_snapshot,
    is_cross_origin, match_iframe_offset, stitch_page_snapshot,
};
pub use state::{BrowserCheckpoint, BrowserStorageState, HarNetEntry, build_har_json};
#[cfg(feature = "ws")]
pub use ws_rpc::{JsonRpcEvent, JsonRpcWsClient, JsonRpcWsError, RpcDialect};

use std::path::{Path, PathBuf};

/// Pure ES2020 helper shims injected into real browsers (Chrome/Firefox/WebKit).
pub const COMMON_SHIMS_JS: &str = include_str!("js/shims_common.js");

/// Full browser preload script combining shared ES2020 helpers and DOM/Shadow/Vitals/Network observers.
pub const PRELOAD_SCRIPT: &str = concat!(
    include_str!("js/shims_common.js"),
    "\n",
    include_str!("js/preload_dom.js")
);

/// Each attached child OOPIF frame uses a dedicated numeric ID namespace (`frame_idx * FRAME_ID_STRIDE`)
/// so all refs across every frame fit cleanly inside `SnapshotRef.node_id`.
pub const FRAME_ID_STRIDE: u64 = 1_000_000;

/// Decode a stitched global node ID into `(frame_id, frame_local_id)`.
pub const fn split_frame_node_id(node_id: u64) -> (u64, u64) {
    (node_id / FRAME_ID_STRIDE, node_id % FRAME_ID_STRIDE)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyDispatchMode {
    Press,
    Down,
    Up,
}

pub fn reject_symlink_ancestors(path: &Path) -> Result<(), String> {
    for component in path.ancestors().filter(|c| !c.as_os_str().is_empty()) {
        match std::fs::symlink_metadata(component) {
            Ok(meta) if meta.file_type().is_symlink() => {
                #[cfg(target_os = "macos")]
                if component == Path::new("/tmp") || component == Path::new("/var") {
                    continue;
                }
                return Err(format!(
                    "refusing symlinked path '{}'",
                    component.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("inspect path '{}': {e}", component.display())),
        }
    }
    Ok(())
}

/// Create an unpredictable owner-only directory inside `parent` without following symlinks.
pub fn create_private_staging_dir(parent: &Path, prefix: &str) -> Result<PathBuf, String> {
    reject_symlink_ancestors(parent)?;
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("create staging parent '{}': {e}", parent.display()))?;
    for _ in 0..4 {
        let nonce = farsite_core::fs_private::random_bytes::<16>()?;
        let candidate = parent.join(format!("{prefix}-{}", farsite_core::fs_private::hex_encode(&nonce)));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(&candidate) {
            Ok(()) => {
                #[cfg(windows)]
                if let Err(error) = restrict_profile_owner_acl(&candidate) {
                    let _ = std::fs::remove_dir_all(&candidate);
                    return Err(format!("secure private dir: {error}"));
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create private dir '{}': {e}", candidate.display())),
        }
    }
    Err(format!("failed to allocate unique private directory for '{prefix}'"))
}

/// Create an unpredictable owner-only ephemeral directory in the system temporary directory.
pub fn create_private_temp_dir(prefix: &str) -> Result<PathBuf, String> {
    let base = std::env::temp_dir();
    for _ in 0..4 {
        let nonce = farsite_core::fs_private::random_bytes::<16>()?;
        let candidate = base.join(format!("{prefix}-{}", farsite_core::fs_private::hex_encode(&nonce)));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt as _;
            builder.mode(0o700);
        }
        match builder.create(&candidate) {
            Ok(()) => {
                #[cfg(windows)]
                if let Err(error) = restrict_profile_owner_acl(&candidate) {
                    let _ = std::fs::remove_dir_all(&candidate);
                    return Err(format!("secure ephemeral profile dir: {error}"));
                }
                return Ok(candidate);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("create ephemeral profile dir '{}': {e}", candidate.display())),
        }
    }
    Err(format!("failed to allocate unique ephemeral directory for '{prefix}'"))
}

/// Acquire an exclusive advisory lock file inside a persistent browser profile directory.
pub fn acquire_profile_lock(dir: &Path) -> Result<PathBuf, String> {
    reject_symlink_ancestors(dir)?;
    std::fs::create_dir_all(dir)
        .map_err(|e| format!("create persistent profile dir: {e}"))?;
    #[cfg(windows)]
    restrict_profile_owner_acl(dir).map_err(|e| format!("secure persistent profile dir: {e}"))?;
    let lock_path = dir.join(".farsite-profile.lock");
    reject_symlink_ancestors(&lock_path)?;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    match opts.open(&lock_path) {
        Ok(mut f) => {
            #[cfg(windows)]
            if let Err(error) = restrict_profile_owner_acl(&lock_path) {
                let _ = std::fs::remove_file(&lock_path);
                return Err(format!("secure profile lock: {error}"));
            }
            use std::io::Write as _;
            let _ = writeln!(f, "{}", std::process::id());
            Ok(lock_path)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Err(format!(
            "profile directory '{}' is locked by another farsite session ({})",
            dir.display(),
            lock_path.display()
        )),
        Err(e) => Err(format!("lock profile dir: {e}")),
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn restrict_profile_owner_acl(path: &Path) -> std::io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    type Bool = i32;
    type Dword = u32;
    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(text: *const u16, revision: Dword, descriptor: *mut *mut c_void, size: *mut Dword) -> Bool;
        fn GetSecurityDescriptorDacl(descriptor: *mut c_void, present: *mut Bool, dacl: *mut *mut c_void, defaulted: *mut Bool) -> Bool;
        fn SetNamedSecurityInfoW(name: *mut u16, object_type: Dword, information: Dword, owner: *mut c_void, group: *mut c_void, dacl: *mut c_void, sacl: *mut c_void) -> Dword;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" { fn LocalFree(memory: *mut c_void) -> *mut c_void; }
    let sddl = if std::fs::metadata(path)?.is_dir() { "D:P(A;OICI;FA;;;OW)" } else { "D:P(A;;FA;;;OW)" };
    let wide: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
    let mut descriptor = std::ptr::null_mut();
    if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(wide.as_ptr(), 1, &mut descriptor, std::ptr::null_mut()) } == 0 { return Err(std::io::Error::last_os_error()); }
    let mut present = 0;
    let mut defaulted = 0;
    let mut dacl = std::ptr::null_mut();
    if unsafe { GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted) } == 0 || present == 0 {
        unsafe { LocalFree(descriptor); }
        return Err(std::io::Error::last_os_error());
    }
    let mut name: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let status = unsafe { SetNamedSecurityInfoW(name.as_mut_ptr(), 1, 0x0000_0004 | 0x8000_0000, std::ptr::null_mut(), std::ptr::null_mut(), dacl, std::ptr::null_mut()) };
    unsafe { LocalFree(descriptor); }
    if status == 0 { Ok(()) } else { Err(std::io::Error::from_raw_os_error(status as i32)) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_proto::{EmulateConfig, EngineKind};

    #[test]
    fn frame_id_stride_and_snapshot_stitching_tag_cross_origin_untrusted() {
        assert_eq!(split_frame_node_id(42), (0, 42));
        assert_eq!(split_frame_node_id(2 * FRAME_ID_STRIDE + 17), (2, 17));
        let main = decode_frame_snapshot(
            r#"{"url":"https://app.example/","title":"App","viewport":[1280,800],"nodes":[],"iframe_rects":[{"src":"https://cdn.other/embed","x":40,"y":80,"width":300,"height":200}]}"#,
        ).unwrap();
        let child: FrameSnapshotPayload = decode_frame_snapshot(
            r#"{"url":"https://cdn.other/embed","title":"E","viewport":[300,200],"nodes":[{"id":1000001,"frame_id":1,"tag":"button","role":"button","text":"Pay","opacity":1.0,"offscreen":false,"untrusted_content":false}]}"#,
        )
        .unwrap();
        let snap = stitch_page_snapshot(
            EngineKind::Chrome,
            main,
            vec![(1, 40.0, 80.0, child)],
            3,
            None,
        );
        assert_eq!(snap.frames.len(), 2);
        assert!(snap.nodes[0].untrusted_content);
    }

    #[test]
    fn emulation_js_and_har_builder_are_engine_agnostic() {
        let js = build_browser_emulation_js(&EmulateConfig {
            color_scheme: Some("dark".into()),
            grant_permissions: vec!["geolocation".into()],
            ..EmulateConfig::default()
        });
        assert!(js.contains("prefers-color-scheme") && js.contains("navigator.permissions"));
        let har = build_har_json("farsite-test", &[HarNetEntry {
            method: "GET".into(),
            url: "https://example.test/api".into(),
            status: 200,
            http_version: "HTTP/2".into(),
            mime_type: Some("application/json".into()),
            request_headers: vec![],
            response_headers: vec![],
            body_text: Some("{}".into()),
            body_base64: None,
            duration_ms: Some(12),
            ..HarNetEntry::default()
        }]);
        assert_eq!(har["log"]["entries"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn shared_keys_margins_and_preload_call_builders() {
        assert_eq!(w3c_key_value("Enter"), "\u{E007}");
        assert_eq!(w3c_key_value("a"), "a");
        assert!((parse_margin_inches("1in") - 1.0).abs() < 1e-6);
        assert!((parse_margin_cm("2.54cm") - 2.54).abs() < 1e-6);
        assert!((parse_margin_pt("1in") - 72.0).abs() < 1e-3);
        assert!(locate_node_js(7).contains("__farsiteLocate(7)"));
        assert!(select_option_js(3, "us").contains("\"us\""));
    }

    #[test]
    fn acquire_profile_lock_rejects_symlink_profile_dir() {
        let sandbox = farsite_testkit::TestSandbox::new("profile-lock-sym");
        let real = sandbox.path().join("real");
        let link = sandbox.path().join("link");
        std::fs::create_dir_all(&real).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real, &link).unwrap();
        #[cfg(windows)]
        if std::os::windows::fs::symlink_dir(&real, &link).is_err() {
            // Unprivileged Windows without Developer Mode cannot create symlinks; verify normal lock instead.
            let lock = acquire_profile_lock(&real).unwrap();
            assert!(lock.is_file());
            return;
        }
        let err = acquire_profile_lock(&link).unwrap_err();
        assert!(err.contains("symlink"), "unexpected error: {err}");
    }
}
