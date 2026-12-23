//! Zero-injection `.NET Diagnostics IPC` (`DOTNET_IPC_V1`) client for .NET CoreCLR processes
//! (MonoGame, Raylib-cs, SDL3-CS, Godot .NET, Unity, and standalone .NET apps).
//!
//! Connects to the runtime's built-in diagnostic socket (`$TMPDIR/dotnet-diagnostic-<pid>-*-socket`
//! on Unix, `\\.\pipe\dotnet-diagnostic-<pid>` on Windows) and queries `ProcessInfo2` (`0x04, 0x04`)
//! with fallback to `ProcessInfo` (`0x04, 0x00`).

use crate::{MAX_RUNTIME_STRING_CHARS, RuntimeInspector, RuntimeProcessInfo, sanitize_runtime_string};
use farsite_game_proto::GameLanguageKind;
use std::collections::BTreeMap;
use std::io::{Read, Write};
#[cfg(any(unix, test))]
use std::path::PathBuf;
#[cfg(any(unix, test))]
use std::time::Duration;

const IPC_MAGIC: &[u8; 14] = b"DOTNET_IPC_V1\0";
const IPC_HEADER_LEN: usize = 20;
const CMD_SET_PROCESS: u8 = 0x04;
const CMD_PROCESS_INFO: u8 = 0x00;
const CMD_PROCESS_INFO_2: u8 = 0x04;
const CMD_SET_SERVER: u8 = 0xFF;
const CMD_SERVER_OK: u8 = 0x00;
const MAX_IPC_STRING_CHARS: usize = MAX_RUNTIME_STRING_CHARS;

/// Metadata returned by a live .NET runtime over its built-in Diagnostics IPC port.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DotnetProcessInfo {
    pub pid: u32,
    pub command_line: String,
    pub os: String,
    pub arch: String,
    pub entrypoint_assembly: Option<String>,
    pub clr_version: Option<String>,
}

impl DotnetProcessInfo {
    pub fn into_runtime_info(self) -> RuntimeProcessInfo {
        RuntimeProcessInfo {
            runtime: "dotnet".into(),
            pid: self.pid,
            runtime_version: self.clr_version,
            entrypoint: self.entrypoint_assembly,
            command_line: (!self.command_line.is_empty()).then_some(self.command_line),
            os: (!self.os.is_empty()).then_some(self.os),
            arch: (!self.arch.is_empty()).then_some(self.arch),
            details: BTreeMap::new(),
        }
    }
}

/// [`RuntimeInspector`] implementation backed by `.NET Diagnostics IPC` (`DOTNET_IPC_V1`).
#[derive(Debug, Default, Clone, Copy)]
pub struct DotnetRuntimeInspector;

impl RuntimeInspector for DotnetRuntimeInspector {
    fn id(&self) -> &'static str {
        "dotnet"
    }

    fn supports_language(&self, language: GameLanguageKind) -> bool {
        matches!(language, GameLanguageKind::Csharp | GameLanguageKind::Haxe)
    }

    fn inspect_pid(&self, pid: u32) -> Option<RuntimeProcessInfo> {
        query_dotnet_process(pid).map(DotnetProcessInfo::into_runtime_info)
    }

    fn discover(&self) -> Vec<RuntimeProcessInfo> {
        discover_dotnet_processes()
            .into_iter()
            .map(DotnetProcessInfo::into_runtime_info)
            .collect()
    }
}

/// Encode a 20-byte `DOTNET_IPC_V1` request header with zero payload.
pub fn encode_empty_request(command_set: u8, command_id: u8) -> [u8; IPC_HEADER_LEN] {
    let mut buf = [0u8; IPC_HEADER_LEN];
    buf[..14].copy_from_slice(IPC_MAGIC);
    buf[14..16].copy_from_slice(&(IPC_HEADER_LEN as u16).to_le_bytes());
    buf[16] = command_set;
    buf[17] = command_id;
    buf[18..20].copy_from_slice(&0u16.to_le_bytes());
    buf
}

/// Decode a `DOTNET_IPC_V1` `ProcessInfo` or `ProcessInfo2` response packet.
pub fn decode_process_info_response(raw: &[u8]) -> Option<DotnetProcessInfo> {
    if raw.len() < IPC_HEADER_LEN || &raw[..14] != IPC_MAGIC {
        return None;
    }
    let size = u16::from_le_bytes([raw[14], raw[15]]) as usize;
    let cset = raw[16];
    let cid = raw[17];
    if cset != CMD_SET_SERVER || cid != CMD_SERVER_OK || size < IPC_HEADER_LEN || size > raw.len() {
        return None;
    }
    let payload = &raw[IPC_HEADER_LEN..size];
    // 8-byte PID + 16-byte runtime cookie GUID.
    if payload.len() < 24 {
        return None;
    }
    let raw_pid = u64::from_le_bytes(payload[..8].try_into().ok()?);
    let pid = u32::try_from(raw_pid).ok().filter(|&p| p > 0)?;
    let mut off = 24usize;
    let mut strings = Vec::with_capacity(6);
    while off + 4 <= payload.len() {
        let char_count = u32::from_le_bytes(payload[off..off + 4].try_into().ok()?) as usize;
        off += 4;
        let byte_len = char_count.checked_mul(2)?;
        let Some(end) = off.checked_add(byte_len) else {
            break;
        };
        if end > payload.len() {
            break;
        }
        let u16s: Vec<u16> = payload[off..end]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let s = sanitize_ipc_string(&String::from_utf16_lossy(&u16s));
        strings.push(s);
        off = end;
    }
    let command_line = strings.first().cloned().unwrap_or_default();
    let os = strings.get(1).cloned().unwrap_or_default();
    let arch = strings.get(2).cloned().unwrap_or_default();
    let entrypoint_assembly = strings.get(3).filter(|s| !s.is_empty()).cloned();
    let clr_version = strings.get(4).filter(|s| !s.is_empty()).cloned();
    Some(DotnetProcessInfo {
        pid,
        command_line,
        os,
        arch,
        entrypoint_assembly,
        clr_version,
    })
}

fn sanitize_ipc_string(raw: &str) -> String {
    sanitize_runtime_string(raw, MAX_IPC_STRING_CHARS)
}

/// Query `.NET Diagnostics IPC` for a specific running PID without injection.
pub fn query_dotnet_process(pid: u32) -> Option<DotnetProcessInfo> {
    if pid == 0 {
        return None;
    }
    #[cfg(unix)]
    {
        for sock in find_unix_diagnostic_sockets(pid) {
            if let Some(info) = query_unix_socket(&sock, pid) {
                return Some(info);
            }
        }
        None
    }
    #[cfg(windows)]
    {
        query_windows_pipe(pid)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        None
    }
}

/// Discover all live local `.NET` processes advertising a Diagnostics IPC socket.
pub fn discover_dotnet_processes() -> Vec<DotnetProcessInfo> {
    #[cfg(unix)]
    {
        discover_dotnet_in_dirs(&diagnostic_socket_dirs())
    }
    #[cfg(not(unix))]
    {
        Vec::new()
    }
}

#[cfg(unix)]
fn discover_dotnet_in_dirs(dirs: &[PathBuf]) -> Vec<DotnetProcessInfo> {
    let mut out = Vec::new();
    let mut seen_pids = std::collections::HashSet::new();
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else {
                continue;
            };
            let Some(rest) = s.strip_prefix("dotnet-diagnostic-") else {
                continue;
            };
            if !rest.ends_with("-socket") {
                continue;
            }
            let Some(pid_str) = rest.split('-').next() else {
                continue;
            };
            let Ok(pid) = pid_str.parse::<u32>() else {
                continue;
            };
            if pid == 0 {
                continue;
            }
            let path = entry.path();
            if !is_owned_unix_socket(&path) || seen_pids.contains(&pid) {
                continue;
            }
            if let Some(info) = query_unix_socket(&path, pid) {
                seen_pids.insert(pid);
                out.push(info);
            }
        }
    }
    out
}

#[cfg(unix)]
fn diagnostic_socket_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Ok(tmpdir) = std::env::var("TMPDIR")
        && !tmpdir.trim().is_empty()
    {
        dirs.push(PathBuf::from(tmpdir));
    }
    let tmp = PathBuf::from("/tmp");
    if !dirs.contains(&tmp) {
        dirs.push(tmp);
    }
    dirs
}

/// Reject symlinks, non-sockets, and sockets owned by other local users.
#[cfg(unix)]
fn is_owned_unix_socket(path: &std::path::Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    meta.file_type().is_socket() && meta.uid() == crate::current_euid()
}

/// Verify via OS kernel socket credentials that the connected peer is owned by the current
/// effective UID and matches `expected_pid` (prevents `/tmp` TOCTOU and PID spoofing).
#[cfg(unix)]
#[allow(unsafe_code)]
fn verify_peer_credentials(stream: &std::os::unix::net::UnixStream, expected_pid: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::io::AsRawFd;
        const SOL_LOCAL: i32 = 0;
        const LOCAL_PEERPID: i32 = 0x002;
        unsafe extern "C" {
            fn getsockopt(
                socket: i32,
                level: i32,
                option_name: i32,
                option_value: *mut std::ffi::c_void,
                option_len: *mut u32,
            ) -> i32;
            fn getpeereid(socket: i32, euid: *mut u32, egid: *mut u32) -> i32;
        }
        let fd = stream.as_raw_fd();
        let mut euid = u32::MAX;
        let mut egid = u32::MAX;
        // SAFETY: `fd` is a valid connected Unix stream; pointers are valid stack locals.
        let rc_eid = unsafe { getpeereid(fd, &mut euid, &mut egid) };
        if rc_eid != 0 || euid != crate::current_euid() {
            return false;
        }
        let mut peer_pid: i32 = 0;
        let mut len: u32 = std::mem::size_of::<i32>() as u32;
        // SAFETY: `fd` is a valid connected Unix stream; `peer_pid`/`len` match `LOCAL_PEERPID`.
        let rc_pid = unsafe {
            getsockopt(
                fd,
                SOL_LOCAL,
                LOCAL_PEERPID,
                (&mut peer_pid as *mut i32).cast(),
                &mut len,
            )
        };
        rc_pid == 0 && peer_pid > 0 && (peer_pid as u32) == expected_pid
    }
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    {
        use std::os::unix::io::AsRawFd;
        #[repr(C)]
        struct Ucred {
            pid: i32,
            uid: u32,
            gid: u32,
        }
        const SOL_SOCKET: i32 = 1;
        const SO_PEERCRED: i32 = 17;
        unsafe extern "C" {
            fn getsockopt(
                socket: i32,
                level: i32,
                option_name: i32,
                option_value: *mut std::ffi::c_void,
                option_len: *mut u32,
            ) -> i32;
        }
        let mut cred = Ucred {
            pid: 0,
            uid: u32::MAX,
            gid: u32::MAX,
        };
        let mut len: u32 = std::mem::size_of::<Ucred>() as u32;
        // SAFETY: `fd` is a valid connected Unix stream; `cred`/`len` match `SO_PEERCRED`.
        let rc = unsafe {
            getsockopt(
                stream.as_raw_fd(),
                SOL_SOCKET,
                SO_PEERCRED,
                (&mut cred as *mut Ucred).cast(),
                &mut len,
            )
        };
        rc == 0 && cred.uid == crate::current_euid() && cred.pid > 0 && (cred.pid as u32) == expected_pid
    }
    #[cfg(not(any(
        target_os = "macos",
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )))]
    {
        let _ = (stream, expected_pid);
        true
    }
}

#[cfg(unix)]
fn find_unix_diagnostic_sockets(pid: u32) -> Vec<PathBuf> {
    let prefix = format!("dotnet-diagnostic-{pid}-");
    let mut found = Vec::new();
    for dir in diagnostic_socket_dirs() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && s.starts_with(&prefix)
                && s.ends_with("-socket")
            {
                let path = entry.path();
                if is_owned_unix_socket(&path) {
                    found.push(path);
                }
            }
        }
    }
    // Try newest sockets first (descending disambiguator/mtime) to skip stale recycled-PID sockets.
    found.sort_by(|a, b| {
        let ma = std::fs::symlink_metadata(a).and_then(|m| m.modified()).ok();
        let mb = std::fs::symlink_metadata(b).and_then(|m| m.modified()).ok();
        mb.cmp(&ma).then_with(|| b.cmp(a))
    });
    found
}

#[cfg(unix)]
fn query_unix_socket(path: &std::path::Path, expected_pid: u32) -> Option<DotnetProcessInfo> {
    if expected_pid == 0 || !is_owned_unix_socket(path) {
        return None;
    }
    for cmd_id in [CMD_PROCESS_INFO_2, CMD_PROCESS_INFO] {
        let Ok(mut stream) = std::os::unix::net::UnixStream::connect(path) else {
            return None;
        };
        if !verify_peer_credentials(&stream, expected_pid) {
            return None;
        }
        let timeout = Some(Duration::from_millis(250));
        let _ = stream.set_read_timeout(timeout);
        let _ = stream.set_write_timeout(timeout);
        let req = encode_empty_request(CMD_SET_PROCESS, cmd_id);
        if stream.write_all(&req).is_err() {
            continue;
        }
        let mut buf = vec![0u8; 8192];
        let Ok(n) = stream.read(&mut buf) else {
            continue;
        };
        if let Some(info) = decode_process_info_response(&buf[..n])
            && info.pid == expected_pid
        {
            return Some(info);
        }
    }
    None
}

#[cfg(windows)]
fn query_windows_pipe(pid: u32) -> Option<DotnetProcessInfo> {
    if pid == 0 {
        return None;
    }
    let pipe_path = format!(r"\\.\pipe\dotnet-diagnostic-{pid}");
    for cmd_id in [CMD_PROCESS_INFO_2, CMD_PROCESS_INFO] {
        let Ok(mut pipe) = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&pipe_path)
        else {
            return None;
        };
        let req = encode_empty_request(CMD_SET_PROCESS, cmd_id);
        if pipe.write_all(&req).is_err() {
            continue;
        }
        let mut buf = vec![0u8; 8192];
        let Ok(n) = pipe.read(&mut buf) else {
            continue;
        };
        if let Some(info) = decode_process_info_response(&buf[..n])
            && info.pid == pid
        {
            return Some(info);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_utf16(out: &mut Vec<u8>, s: &str) {
        let mut units: Vec<u16> = s.encode_utf16().collect();
        units.push(0);
        out.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for u in units {
            out.extend_from_slice(&u.to_le_bytes());
        }
    }

    #[test]
    fn encodes_and_decodes_dotnet_process_info2_packet() {
        let req = encode_empty_request(CMD_SET_PROCESS, CMD_PROCESS_INFO_2);
        assert_eq!(&req[..14], b"DOTNET_IPC_V1\0");
        assert_eq!(u16::from_le_bytes([req[14], req[15]]), 20);
        assert_eq!(req[16], 0x04);
        assert_eq!(req[17], 0x04);

        let mut payload = Vec::new();
        payload.extend_from_slice(&4242u64.to_le_bytes());
        payload.extend_from_slice(&[0u8; 16]); // runtime cookie
        push_utf16(&mut payload, "dotnet MyMonoGame.dll");
        push_utf16(&mut payload, "macOS");
        push_utf16(&mut payload, "arm64");
        push_utf16(&mut payload, "MyMonoGame");
        push_utf16(&mut payload, "10.0.5");

        let total_size = (IPC_HEADER_LEN + payload.len()) as u16;
        let mut packet = Vec::new();
        packet.extend_from_slice(IPC_MAGIC);
        packet.extend_from_slice(&total_size.to_le_bytes());
        packet.push(CMD_SET_SERVER);
        packet.push(CMD_SERVER_OK);
        packet.extend_from_slice(&0u16.to_le_bytes());
        packet.extend_from_slice(&payload);

        let info = decode_process_info_response(&packet).expect("decode ProcessInfo2");
        assert_eq!(info.pid, 4242);
        assert_eq!(info.command_line, "dotnet MyMonoGame.dll");
        assert_eq!(info.os, "macOS");
        assert_eq!(info.arch, "arm64");
        assert_eq!(info.entrypoint_assembly.as_deref(), Some("MyMonoGame"));
        assert_eq!(info.clr_version.as_deref(), Some("10.0.5"));
    }

    fn build_process_info_packet(pid: u64, cmdline: &str, entry: &str, clr: &str) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&pid.to_le_bytes());
        payload.extend_from_slice(&[0u8; 16]); // runtime cookie
        push_utf16(&mut payload, cmdline);
        push_utf16(&mut payload, "macOS");
        push_utf16(&mut payload, "arm64");
        push_utf16(&mut payload, entry);
        push_utf16(&mut payload, clr);

        let total_size = (IPC_HEADER_LEN + payload.len()) as u16;
        let mut packet = Vec::new();
        packet.extend_from_slice(IPC_MAGIC);
        packet.extend_from_slice(&total_size.to_le_bytes());
        packet.push(CMD_SET_SERVER);
        packet.push(CMD_SERVER_OK);
        packet.extend_from_slice(&0u16.to_le_bytes());
        packet.extend_from_slice(&payload);
        packet
    }

    #[test]
    fn rejects_invalid_or_error_ipc_packets() {
        assert!(decode_process_info_response(b"SHORT").is_none());
        let mut err_pkt = encode_empty_request(CMD_SET_SERVER, 0xFF);
        err_pkt[14..16].copy_from_slice(&20u16.to_le_bytes());
        assert!(decode_process_info_response(&err_pkt).is_none());

        // Zero PID and > u32::MAX PID must be rejected.
        let zero_pid = build_process_info_packet(0, "dotnet App.dll", "App", "10.0");
        assert!(decode_process_info_response(&zero_pid).is_none());
        let huge_pid =
            build_process_info_packet(u64::from(u32::MAX) + 1, "dotnet App.dll", "App", "10.0");
        assert!(decode_process_info_response(&huge_pid).is_none());
    }

    #[test]
    fn sanitizes_control_chars_and_bounds_decoded_strings() {
        let long_cmd = format!("dotnet {}\r\n\x1b[31mEvil", "A".repeat(700));
        let pkt = build_process_info_packet(4242, &long_cmd, "My\nApp\x07", "10.0\r\n");
        let info = decode_process_info_response(&pkt).expect("decode sanitized packet");
        assert_eq!(info.command_line.chars().count(), MAX_IPC_STRING_CHARS);
        assert!(!info.command_line.chars().any(char::is_control));
        assert_eq!(info.entrypoint_assembly.as_deref(), Some("MyApp"));
        assert_eq!(info.clr_version.as_deref(), Some("10.0"));
    }

    #[cfg(unix)]
    fn spawn_unix_ipc_script(
        listener: std::os::unix::net::UnixListener,
        replies: Vec<Option<Vec<u8>>>,
    ) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            for reply in replies {
                if let Ok((mut s, _)) = listener.accept()
                    && let Some(pkt) = reply
                {
                    let mut req = [0u8; IPC_HEADER_LEN];
                    let _ = s.read_exact(&mut req);
                    let _ = s.write_all(&pkt);
                }
            }
        })
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlink_and_spoofed_pid_on_unix_socket() {
        let sb = farsite_game_testkit::GameSandbox::new("dn");
        let my_pid = std::process::id();
        let (real_sock, link_sock, plain) = (sb.socket("s"), sb.socket("l"), sb.file("f"));
        std::fs::write(&plain, b"not-a-socket").unwrap();
        let listener = std::os::unix::net::UnixListener::bind(&real_sock).unwrap();
        std::os::unix::fs::symlink(&real_sock, &link_sock).unwrap();

        assert!(is_owned_unix_socket(&real_sock));
        assert!(!is_owned_unix_socket(&link_sock) && !is_owned_unix_socket(&plain));
        assert!(query_unix_socket(&link_sock, my_pid).is_none());

        let ok_pkt = build_process_info_packet(u64::from(my_pid), "dotnet R.dll", "Real", "10.0");
        let bad_pkt = build_process_info_packet(u64::from(my_pid + 77), "dotnet S.dll", "S", "10");
        let srv = spawn_unix_ipc_script(
            listener,
            vec![Some(ok_pkt), None, Some(bad_pkt.clone()), Some(bad_pkt)],
        );

        let ok = query_unix_socket(&real_sock, my_pid).expect("matching PID succeeds");
        assert_eq!((ok.pid, ok.entrypoint_assembly.as_deref()), (my_pid, Some("Real")));
        assert!(query_unix_socket(&real_sock, my_pid + 1).is_none());
        assert!(query_unix_socket(&real_sock, my_pid).is_none());
        let _ = srv.join();
    }

    #[test]
    fn dotnet_inspector_language_support_and_runtime_conversion() {
        let insp = DotnetRuntimeInspector;
        assert_eq!(insp.id(), "dotnet");
        assert!(insp.supports_language(GameLanguageKind::Csharp));
        assert!(insp.supports_language(GameLanguageKind::Haxe));
        assert!(!insp.supports_language(GameLanguageKind::Java));
        assert!(!insp.supports_language(GameLanguageKind::Go));
        assert!(query_dotnet_process(0).is_none());

        let rt = DotnetProcessInfo {
            pid: 777,
            command_line: "dotnet MonoGameApp.dll".into(),
            os: "macOS".into(),
            arch: "arm64".into(),
            entrypoint_assembly: Some("MonoGameApp".into()),
            clr_version: Some("10.0.5".into()),
        }
        .into_runtime_info();
        assert_eq!(rt.runtime, "dotnet");
        assert_eq!(rt.pid, 777);
        assert_eq!(rt.entrypoint.as_deref(), Some("MonoGameApp"));
        assert_eq!(rt.runtime_version.as_deref(), Some("10.0.5"));
    }

    fn build_v1_packet(pid: u32, cmd: &str, os: &str, arch: &str) -> Vec<u8> {
        let mut payload = Vec::new();
        payload.extend_from_slice(&u64::from(pid).to_le_bytes());
        payload.extend_from_slice(&[0u8; 16]);
        for s in [cmd, os, arch] {
            push_utf16(&mut payload, s);
        }
        let mut pkt = Vec::new();
        pkt.extend_from_slice(IPC_MAGIC);
        pkt.extend_from_slice(&((IPC_HEADER_LEN + payload.len()) as u16).to_le_bytes());
        pkt.extend_from_slice(&[CMD_SET_SERVER, CMD_SERVER_OK, 0, 0]);
        pkt.extend_from_slice(&payload);
        pkt
    }

    #[cfg(unix)]
    #[test]
    fn falls_back_from_process_info2_to_v1_and_discovers_dir_safely() {
        let sb = farsite_game_testkit::GameSandbox::new("d");
        let my_pid = std::process::id();
        let sock = sb.socket(&format!("dotnet-diagnostic-{my_pid}-1-socket"));
        let link = sb.socket(&format!("dotnet-diagnostic-{}-2-socket", my_pid + 5));
        std::fs::write(sb.file("unrelated"), b"x").unwrap();

        let listener = std::os::unix::net::UnixListener::bind(&sock).unwrap();
        std::os::unix::fs::symlink(&sock, &link).unwrap();
        let err_pkt = encode_empty_request(CMD_SET_SERVER, 0xFF);
        let v1_pkt = build_v1_packet(my_pid, "dotnet LegacyApp.dll", "Linux", "x64");
        let srv = spawn_unix_ipc_script(listener, vec![Some(err_pkt.to_vec()), Some(v1_pkt)]);

        let found = discover_dotnet_in_dirs(&[sb.path().to_path_buf()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, my_pid);
        assert_eq!(found[0].command_line, "dotnet LegacyApp.dll");
        assert_eq!(found[0].entrypoint_assembly, None);
        let _ = srv.join();
    }
}
