//! Zero-injection Go `.go.buildinfo` binary metadata inspector.
//!
//! Resolves the running executable path for a PID (via `proc_pidpath` on macOS or `/proc/<pid>/exe`
//! on Linux) and performs a bounded streaming scan for the Go 1.18+ inline `\xff Go buildinf:`
//! header to extract Go version, main package, main module, and notable dependencies (such as
//! `raylib-go` or `go-sdl3`) without injecting code or spawning `go`.

use crate::{MAX_RUNTIME_STRING_CHARS, RuntimeInspector, RuntimeProcessInfo, sanitize_runtime_string};
use farsite_game_proto::GameLanguageKind;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};

const GO_BUILDINFO_MAGIC: &[u8; 14] = b"\xff Go buildinf:";
const GO_BUILDINFO_HEADER_LEN: usize = 32;
const GO_FLAG_INLINE_STRINGS: u8 = 0x02;
const GO_MODINFO_PREFIX: &[u8; 16] =
    b"\x30\x77\xaf\x0c\x92\x74\x08\x02\x41\xe1\xc1\x07\xe6\xd6\x18\xe6";
const GO_MODINFO_SUFFIX: &[u8; 16] =
    b"\xf9\x32\x43\x31\x86\x18\x20\x72\x00\x82\x42\x10\x41\x16\xd8\xf2";

const SCAN_CHUNK_BYTES: usize = 64 * 1024;
const MAX_SCAN_BYTES: usize = 64 * 1024 * 1024;
const MAX_INLINE_MODINFO_BYTES: usize = 64 * 1024;
const MAX_REPORTED_DEPS: usize = 32;

/// Metadata passively extracted from an executable's embedded Go buildinfo header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoBuildInfo {
    pub go_version: String,
    pub main_package: Option<String>,
    pub main_module: Option<String>,
    pub dependencies: Vec<String>,
}

impl GoBuildInfo {
    pub fn into_runtime_info(self, pid: u32, exe_path: Option<&Path>) -> RuntimeProcessInfo {
        let mut details = BTreeMap::new();
        if let Some(m) = self.main_module {
            details.insert("main_module".into(), json!(m));
        }
        if !self.dependencies.is_empty() {
            details.insert("dependencies".into(), json!(self.dependencies));
        }
        let entrypoint = self.main_package.or_else(|| {
            exe_path
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(|s| sanitize_runtime_string(s, MAX_RUNTIME_STRING_CHARS))
        });
        RuntimeProcessInfo {
            runtime: "go".into(),
            pid,
            runtime_version: Some(self.go_version),
            entrypoint,
            command_line: exe_path
                .and_then(|p| p.to_str())
                .map(|s| sanitize_runtime_string(s, MAX_RUNTIME_STRING_CHARS)),
            os: None,
            arch: None,
            details,
        }
    }
}

/// [`RuntimeInspector`] implementation backed by Go `.go.buildinfo` binary headers.
#[derive(Debug, Default, Clone, Copy)]
pub struct GoRuntimeInspector;

impl RuntimeInspector for GoRuntimeInspector {
    fn id(&self) -> &'static str {
        "go"
    }

    fn supports_language(&self, language: GameLanguageKind) -> bool {
        language == GameLanguageKind::Go
    }

    fn inspect_pid(&self, pid: u32) -> Option<RuntimeProcessInfo> {
        inspect_go_pid(pid)
    }
}

/// Inspect a running PID's executable for embedded Go buildinfo without injection.
pub fn inspect_go_pid(pid: u32) -> Option<RuntimeProcessInfo> {
    if pid == 0 {
        return None;
    }
    let exe = resolve_process_executable(pid)?;
    let info = inspect_go_binary(&exe)?;
    Some(info.into_runtime_info(pid, Some(&exe)))
}

/// Stream-scan a binary file (bounded to 64 MiB) for a Go 1.18+ `\xff Go buildinf:` header.
pub fn inspect_go_binary(path: &Path) -> Option<GoBuildInfo> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut window = Vec::with_capacity(SCAN_CHUNK_BYTES + MAX_INLINE_MODINFO_BYTES + 64);
    let mut chunk = vec![0u8; SCAN_CHUNK_BYTES];
    let mut scanned = 0usize;

    while scanned < MAX_SCAN_BYTES {
        let n = file.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        scanned += n;
        window.extend_from_slice(&chunk[..n]);

        while let Some(pos) = find_magic(&window) {
            // Ensure we have enough bytes after the header to decode inline version + modinfo.
            let needed = pos + GO_BUILDINFO_HEADER_LEN + MAX_INLINE_MODINFO_BYTES;
            while window.len() < needed && scanned < MAX_SCAN_BYTES {
                let extra = file.read(&mut chunk).ok()?;
                if extra == 0 {
                    break;
                }
                scanned += extra;
                window.extend_from_slice(&chunk[..extra]);
            }
            if let Some(info) = parse_go_buildinfo_slice(&window[pos..]) {
                return Some(info);
            }
            // False positive magic match; continue scanning the remainder of `window`.
            let drop_to = pos + GO_BUILDINFO_MAGIC.len();
            window.drain(..drop_to);
        }

        // Retain overlap of magic length - 1 bytes across chunk boundaries.
        let keep = GO_BUILDINFO_MAGIC.len() - 1;
        if window.len() > keep {
            let drain_len = window.len() - keep;
            window.drain(..drain_len);
        }
    }
    None
}

/// Parse a Go 1.18+ buildinfo section starting at the `\xff Go buildinf:` magic bytes.
pub fn parse_go_buildinfo_slice(data: &[u8]) -> Option<GoBuildInfo> {
    if data.len() < GO_BUILDINFO_HEADER_LEN || &data[..14] != GO_BUILDINFO_MAGIC {
        return None;
    }
    let ptr_size = data[14];
    if ptr_size != 4 && ptr_size != 8 {
        return None;
    }
    let flags = data[15];
    if (flags & GO_FLAG_INLINE_STRINGS) == 0 {
        return None;
    }

    let (ver_bytes, rest) = read_len_prefixed(&data[GO_BUILDINFO_HEADER_LEN..], 256)?;
    let go_version = sanitize_runtime_string(std::str::from_utf8(ver_bytes).ok()?, 128);
    if !go_version.starts_with("go") {
        return None;
    }

    let mut main_package = None;
    let mut main_module = None;
    let mut dependencies = Vec::new();

    if let Some((raw_mod, _)) = read_len_prefixed(rest, MAX_INLINE_MODINFO_BYTES) {
        let mod_text_bytes = if raw_mod.len() >= 32
            && &raw_mod[..16] == GO_MODINFO_PREFIX
            && &raw_mod[raw_mod.len() - 16..] == GO_MODINFO_SUFFIX
        {
            &raw_mod[16..raw_mod.len() - 16]
        } else {
            raw_mod
        };
        if let Ok(text) = std::str::from_utf8(mod_text_bytes) {
            for line in text.lines() {
                let mut cols = line.split('\t');
                match cols.next() {
                    Some("path") => {
                        if let Some(p) = cols.next() {
                            let clean = sanitize_runtime_string(p, MAX_RUNTIME_STRING_CHARS);
                            if !clean.is_empty() {
                                main_package = Some(clean);
                            }
                        }
                    }
                    Some("mod") => {
                        if let Some(m) = cols.next() {
                            let ver = cols.next().unwrap_or("");
                            let joined = if ver.is_empty() || ver == "(devel)" {
                                m.to_string()
                            } else {
                                format!("{m}@{ver}")
                            };
                            let clean = sanitize_runtime_string(&joined, MAX_RUNTIME_STRING_CHARS);
                            if !clean.is_empty() {
                                main_module = Some(clean);
                            }
                        }
                    }
                    Some("dep") if dependencies.len() < MAX_REPORTED_DEPS => {
                        if let Some(dep) = cols.next() {
                            let ver = cols.next().unwrap_or("");
                            let joined = if ver.is_empty() {
                                dep.to_string()
                            } else {
                                format!("{dep}@{ver}")
                            };
                            let clean = sanitize_runtime_string(&joined, MAX_RUNTIME_STRING_CHARS);
                            if !clean.is_empty() {
                                dependencies.push(clean);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    Some(GoBuildInfo {
        go_version,
        main_package,
        main_module,
        dependencies,
    })
}

fn find_magic(haystack: &[u8]) -> Option<usize> {
    haystack
        .windows(GO_BUILDINFO_MAGIC.len())
        .position(|w| w == GO_BUILDINFO_MAGIC)
}

fn read_uvarint(data: &[u8]) -> Option<(usize, &[u8])> {
    let mut val: u64 = 0;
    let mut shift: u32 = 0;
    for (i, &b) in data.iter().enumerate().take(10) {
        val |= u64::from(b & 0x7F).checked_shl(shift)?;
        if (b & 0x80) == 0 {
            return Some((usize::try_from(val).ok()?, &data[i + 1..]));
        }
        shift += 7;
    }
    None
}

fn read_len_prefixed(data: &[u8], max_len: usize) -> Option<(&[u8], &[u8])> {
    let (len, rest) = read_uvarint(data)?;
    if len > max_len || rest.len() < len {
        return None;
    }
    Some((&rest[..len], &rest[len..]))
}

fn resolve_process_executable(pid: u32) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        #[allow(unsafe_code)]
        {
            let raw_pid = i32::try_from(pid).ok().filter(|&p| p > 0)?;
            unsafe extern "C" {
                fn proc_pidpath(pid: i32, buffer: *mut std::ffi::c_void, buffersize: u32) -> i32;
            }
            const MAX_PATH_BUF: usize = 4096;
            let mut buf = vec![0u8; MAX_PATH_BUF];
            // SAFETY: `buf` is valid for `MAX_PATH_BUF` writable bytes; `proc_pidpath` returns length <= buffer size.
            let len = unsafe {
                proc_pidpath(raw_pid, buf.as_mut_ptr().cast(), MAX_PATH_BUF as u32)
            };
            if len <= 0 {
                return None;
            }
            let path_str = std::str::from_utf8(&buf[..len as usize]).ok()?;
            Some(PathBuf::from(path_str))
        }
    }
    #[cfg(target_os = "linux")]
    {
        std::fs::read_link(format!("/proc/{pid}/exe")).ok()
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = pid;
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_uvarint(out: &mut Vec<u8>, mut v: usize) {
        loop {
            let mut b = (v & 0x7F) as u8;
            v >>= 7;
            if v != 0 {
                b |= 0x80;
            }
            out.push(b);
            if v == 0 {
                break;
            }
        }
    }

    fn build_synthetic_go_section(ver: &str, modinfo: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(GO_BUILDINFO_MAGIC);
        out.push(8); // 64-bit
        out.push(GO_FLAG_INLINE_STRINGS);
        out.resize(GO_BUILDINFO_HEADER_LEN, 0);

        push_uvarint(&mut out, ver.len());
        out.extend_from_slice(ver.as_bytes());

        let mut wrapped = Vec::new();
        wrapped.extend_from_slice(GO_MODINFO_PREFIX);
        wrapped.extend_from_slice(modinfo.as_bytes());
        wrapped.extend_from_slice(GO_MODINFO_SUFFIX);

        push_uvarint(&mut out, wrapped.len());
        out.extend_from_slice(&wrapped);
        out
    }

    #[test]
    fn parses_go_1_18_inline_buildinfo_and_deps() {
        let modinfo = concat!(
            "path\tgithub.com/acme/spacegame\n",
            "mod\tgithub.com/acme/spacegame\t(devel)\n",
            "dep\tgithub.com/gen2brain/raylib-go/raylib\tv0.55.0\n",
            "dep\tgithub.com/jupiterrider/purego-sdl3\tv0.2.0\n",
        );
        let section = build_synthetic_go_section("go1.24.2", modinfo);
        let info = parse_go_buildinfo_slice(&section).expect("parse Go buildinfo");
        assert_eq!(info.go_version, "go1.24.2");
        assert_eq!(
            info.main_package.as_deref(),
            Some("github.com/acme/spacegame")
        );
        assert_eq!(
            info.main_module.as_deref(),
            Some("github.com/acme/spacegame")
        );
        assert_eq!(
            info.dependencies,
            vec![
                "github.com/gen2brain/raylib-go/raylib@v0.55.0",
                "github.com/jupiterrider/purego-sdl3@v0.2.0"
            ]
        );
    }

    #[test]
    fn streams_binary_across_chunk_boundary_and_resolves_current_exe() {
        let sb = farsite_game_testkit::GameSandbox::new("go");
        let path = sb.file("demo.bin");
        let mut blob = vec![0x90u8; SCAN_CHUNK_BYTES - 5];
        blob.extend_from_slice(&build_synthetic_go_section(
            "go1.23.6",
            "path\texample.com/game\nmod\texample.com/game\tv1.0.0\n",
        ));
        std::fs::write(&path, &blob).unwrap();

        let parsed = inspect_go_binary(&path).expect("find header across chunk boundary");
        assert_eq!(parsed.go_version, "go1.23.6");
        assert_eq!(parsed.main_package.as_deref(), Some("example.com/game"));

        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert!(resolve_process_executable(std::process::id()).unwrap().is_file());
    }

    #[test]
    fn rejects_invalid_go_headers_and_directories() {
        let sb = farsite_game_testkit::GameSandbox::new("goinv");
        let insp = GoRuntimeInspector;
        assert_eq!(insp.id(), "go");
        assert!(insp.supports_language(GameLanguageKind::Go));
        assert!(!insp.supports_language(GameLanguageKind::Rust));
        assert!(inspect_go_pid(0).is_none());
        assert!(inspect_go_binary(sb.path()).is_none());

        let mut legacy = build_synthetic_go_section("go1.24.0", "path\tx\n");
        legacy[15] = 0;
        assert!(parse_go_buildinfo_slice(&legacy).is_none());
        let mut bad_ptr = build_synthetic_go_section("go1.24.0", "path\tx\n");
        bad_ptr[14] = 16;
        assert!(parse_go_buildinfo_slice(&bad_ptr).is_none());
        assert!(parse_go_buildinfo_slice(&build_synthetic_go_section("notgo1.0", "")).is_none());
    }

    #[test]
    fn skips_false_positive_magic_caps_deps_and_falls_back_to_filename() {
        let sb = farsite_game_testkit::GameSandbox::new("gofp");
        let mut many_deps = String::from("mod\texample.com/app\tv0.1.0\n");
        for i in 0..40 {
            many_deps.push_str(&format!("dep\texample.com/dep{i}\tv1.0.{i}\n"));
        }
        let mut blob = Vec::new();
        blob.extend_from_slice(GO_BUILDINFO_MAGIC);
        blob.extend_from_slice(&[99u8; 32]);
        blob.extend_from_slice(&build_synthetic_go_section("go1.24.1", &many_deps));

        let path = sb.file("game_bin");
        std::fs::write(&path, &blob).unwrap();
        let parsed = inspect_go_binary(&path).expect("skip false positive and parse real header");
        assert_eq!(parsed.go_version, "go1.24.1");
        assert_eq!(parsed.dependencies.len(), MAX_REPORTED_DEPS);

        let rt = parsed.into_runtime_info(888, Some(&path));
        assert_eq!((rt.runtime.as_str(), rt.pid), ("go", 888));
        assert_eq!(rt.entrypoint.as_deref(), Some("game_bin"));
    }
}
