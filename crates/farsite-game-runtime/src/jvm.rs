//! Zero-injection HotSpot JVM `hsperfdata` v2 read-only performance-counter inspector.
//!
//! Reads the JVM's built-in shared performance-counter file
//! (`$TMPDIR/hsperfdata_<user>/<pid>` or `/tmp/hsperfdata_<user>/<pid>`) without injecting code
//! or signaling the target process. Enforces non-symlink, same-UID ownership, and bounded reads.

use crate::{MAX_RUNTIME_STRING_CHARS, RuntimeInspector, RuntimeProcessInfo, sanitize_runtime_string};
use farsite_game_proto::GameLanguageKind;
use serde_json::json;
use std::collections::{BTreeMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};

const HSPERF_MAGIC: [u8; 4] = [0xCA, 0xFE, 0xC0, 0xC0];
const HSPERF_PROLOGUE_LEN: usize = 32;
const HSPERF_ENTRY_HEADER_LEN: usize = 20;
const MAX_HSPERF_FILE_BYTES: u64 = 256 * 1024;
const MAX_HSPERF_ENTRIES: u32 = 4096;

/// Metadata passively extracted from a HotSpot JVM `hsperfdata` v2 file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JvmProcessInfo {
    pub pid: u32,
    pub command_line: String,
    pub entrypoint: Option<String>,
    pub java_version: Option<String>,
    pub vm_name: Option<String>,
    pub threads_live: Option<i64>,
    pub gc_collections: Option<i64>,
    pub metaspace_used_bytes: Option<i64>,
}

impl JvmProcessInfo {
    pub fn into_runtime_info(self) -> RuntimeProcessInfo {
        let mut details = BTreeMap::new();
        if let Some(vm) = self.vm_name {
            details.insert("vm_name".into(), json!(vm));
        }
        if let Some(t) = self.threads_live {
            details.insert("threads_live".into(), json!(t));
        }
        if let Some(gc) = self.gc_collections {
            details.insert("gc_collections".into(), json!(gc));
        }
        if let Some(ms) = self.metaspace_used_bytes {
            details.insert("metaspace_used_bytes".into(), json!(ms));
        }
        RuntimeProcessInfo {
            runtime: "jvm".into(),
            pid: self.pid,
            runtime_version: self.java_version,
            entrypoint: self.entrypoint,
            command_line: (!self.command_line.is_empty()).then_some(self.command_line),
            os: None,
            arch: None,
            details,
        }
    }
}

/// [`RuntimeInspector`] implementation backed by HotSpot `hsperfdata` v2 counters.
#[derive(Debug, Default, Clone, Copy)]
pub struct JvmRuntimeInspector;

impl RuntimeInspector for JvmRuntimeInspector {
    fn id(&self) -> &'static str {
        "jvm"
    }

    fn supports_language(&self, language: GameLanguageKind) -> bool {
        matches!(language, GameLanguageKind::Java | GameLanguageKind::Haxe)
    }

    fn inspect_pid(&self, pid: u32) -> Option<RuntimeProcessInfo> {
        query_jvm_process(pid).map(JvmProcessInfo::into_runtime_info)
    }

    fn discover(&self) -> Vec<RuntimeProcessInfo> {
        discover_jvm_processes()
            .into_iter()
            .map(JvmProcessInfo::into_runtime_info)
            .collect()
    }
}

/// Parse a HotSpot `hsperfdata` v2 binary buffer into [`JvmProcessInfo`].
pub fn parse_hsperfdata(pid: u32, raw: &[u8]) -> Option<JvmProcessInfo> {
    if pid == 0 || raw.len() < HSPERF_PROLOGUE_LEN || raw[..4] != HSPERF_MAGIC {
        return None;
    }
    let little_endian = match raw[4] {
        0 => false,
        1 => true,
        _ => return None,
    };
    let major_version = raw[5];
    if major_version != 2 {
        return None;
    }

    let read_u32 = |slice: &[u8]| -> Option<u32> {
        let arr: [u8; 4] = slice.try_into().ok()?;
        Some(if little_endian {
            u32::from_le_bytes(arr)
        } else {
            u32::from_be_bytes(arr)
        })
    };
    let read_i64 = |slice: &[u8]| -> Option<i64> {
        let arr: [u8; 8] = slice.try_into().ok()?;
        Some(if little_endian {
            i64::from_le_bytes(arr)
        } else {
            i64::from_be_bytes(arr)
        })
    };

    let used = (read_u32(&raw[8..12])? as usize).min(raw.len());
    let entry_offset = read_u32(&raw[24..28])? as usize;
    let num_entries = read_u32(&raw[28..32])?.min(MAX_HSPERF_ENTRIES);
    if entry_offset < HSPERF_PROLOGUE_LEN || entry_offset > used {
        return None;
    }

    let mut command_line = String::new();
    let mut java_version = None;
    let mut runtime_version = None;
    let mut vm_name = None;
    let mut threads_live = None;
    let mut gc_total: i64 = 0;
    let mut saw_gc = false;
    let mut metaspace_used_bytes = None;

    let mut off = entry_offset;
    for _ in 0..num_entries {
        if off.saturating_add(HSPERF_ENTRY_HEADER_LEN) > used {
            break;
        }
        let entry_len = read_u32(&raw[off..off + 4])? as usize;
        if entry_len < HSPERF_ENTRY_HEADER_LEN {
            break;
        }
        let Some(entry_end) = off.checked_add(entry_len) else {
            break;
        };
        if entry_end > used {
            break;
        }
        let entry = &raw[off..entry_end];
        let name_off = read_u32(&entry[4..8])? as usize;
        let vector_len = read_u32(&entry[8..12])? as usize;
        let data_type = entry[12];
        let data_off = read_u32(&entry[16..20])? as usize;

        if name_off < entry.len() && data_off <= entry.len() {
            let name_bytes = &entry[name_off..];
            let name_end = name_bytes
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(name_bytes.len());
            if let Ok(name) = std::str::from_utf8(&name_bytes[..name_end]) {
                if data_type == b'B' && vector_len > 0 {
                    let avail = entry.len().saturating_sub(data_off);
                    let slice_len = vector_len.min(avail);
                    let bytes = &entry[data_off..data_off + slice_len];
                    let nul = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
                    let val = sanitize_runtime_string(
                        &String::from_utf8_lossy(&bytes[..nul]),
                        MAX_RUNTIME_STRING_CHARS,
                    );
                    match name {
                        "sun.rt.javaCommand" => command_line = val,
                        "java.property.java.version" if !val.is_empty() => {
                            java_version = Some(val);
                        }
                        "java.property.java.runtime.version" if !val.is_empty() => {
                            runtime_version = Some(val);
                        }
                        "java.property.java.vm.name" if !val.is_empty() => {
                            vm_name = Some(val);
                        }
                        _ => {}
                    }
                } else if data_type == b'J'
                    && vector_len == 0
                    && data_off.saturating_add(8) <= entry.len()
                    && let Some(v) = read_i64(&entry[data_off..data_off + 8])
                {
                    match name {
                        "java.threads.live" => threads_live = Some(v),
                        "sun.gc.metaspace.used" => metaspace_used_bytes = Some(v),
                        n if n.starts_with("sun.gc.collector.") && n.ends_with(".invocations") => {
                            gc_total = gc_total.saturating_add(v.max(0));
                            saw_gc = true;
                        }
                        _ => {}
                    }
                }
            }
        }
        off = entry_end;
    }

    let entrypoint = command_line
        .split_whitespace()
        .next()
        .filter(|s| !s.is_empty())
        .map(ToString::to_string);

    let resolved_version = java_version.or(runtime_version);
    if command_line.is_empty() && resolved_version.is_none() && vm_name.is_none() {
        return None;
    }

    Some(JvmProcessInfo {
        pid,
        command_line,
        entrypoint,
        java_version: resolved_version,
        vm_name,
        threads_live,
        gc_collections: saw_gc.then_some(gc_total),
        metaspace_used_bytes,
    })
}

/// Query HotSpot `hsperfdata` for a specific running PID without injection.
pub fn query_jvm_process(pid: u32) -> Option<JvmProcessInfo> {
    if pid == 0 {
        return None;
    }
    for dir in hsperfdata_dirs() {
        let candidate = dir.join(pid.to_string());
        if let Some(info) = read_hsperfdata_file(&candidate, pid) {
            return Some(info);
        }
    }
    None
}

/// Discover all live local HotSpot JVM processes owned by the current user.
pub fn discover_jvm_processes() -> Vec<JvmProcessInfo> {
    discover_jvm_in_dirs(&hsperfdata_dirs())
}

fn discover_jvm_in_dirs(dirs: &[PathBuf]) -> Vec<JvmProcessInfo> {
    let mut out = Vec::new();
    let mut seen_pids = HashSet::new();
    for dir in dirs {
        if !is_owned_directory(dir) {
            continue;
        }
        let Ok(rd) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else {
                continue;
            };
            let Ok(pid) = s.parse::<u32>() else {
                continue;
            };
            if pid == 0 || !seen_pids.insert(pid) {
                continue;
            }
            #[cfg(unix)]
            if !crate::is_unix_pid_alive(pid) {
                continue;
            }
            if let Some(info) = read_hsperfdata_file(&entry.path(), pid) {
                out.push(info);
            }
        }
    }
    out
}

fn hsperfdata_dirs() -> Vec<PathBuf> {
    let mut parents = Vec::new();
    if let Ok(tmpdir) = std::env::var("TMPDIR")
        && !tmpdir.trim().is_empty()
    {
        parents.push(PathBuf::from(tmpdir));
    }
    #[cfg(unix)]
    {
        let tmp = PathBuf::from("/tmp");
        if !parents.contains(&tmp) {
            parents.push(tmp);
        }
    }
    #[cfg(windows)]
    {
        if let Ok(tmp) = std::env::var("TEMP").or_else(|_| std::env::var("TMP"))
            && !tmp.trim().is_empty()
        {
            let p = PathBuf::from(tmp);
            if !parents.contains(&p) {
                parents.push(p);
            }
        }
    }

    let mut dirs = Vec::new();
    for parent in parents {
        let Ok(rd) = std::fs::read_dir(&parent) else {
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            if let Some(s) = name.to_str()
                && s.starts_with("hsperfdata_")
            {
                let path = entry.path();
                if is_owned_directory(&path) {
                    dirs.push(path);
                }
            }
        }
    }
    dirs
}

fn is_owned_directory(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == crate::current_euid()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn is_owned_regular_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return false;
    };
    if !meta.file_type().is_file() || meta.len() > MAX_HSPERF_FILE_BYTES {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.uid() == crate::current_euid()
    }
    #[cfg(not(unix))]
    {
        true
    }
}

fn read_hsperfdata_file(path: &Path, pid: u32) -> Option<JvmProcessInfo> {
    if !is_owned_regular_file(path) {
        return None;
    }
    let file = std::fs::File::open(path).ok()?;
    let mut buf = Vec::new();
    file.take(MAX_HSPERF_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .ok()?;
    if buf.len() as u64 > MAX_HSPERF_FILE_BYTES {
        return None;
    }
    parse_hsperfdata(pid, &buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_string_entry(buf: &mut Vec<u8>, name: &str, value: &str) {
        let mut name_bytes = name.as_bytes().to_vec();
        name_bytes.push(0);
        let mut val_bytes = value.as_bytes().to_vec();
        val_bytes.push(0);

        let name_off = HSPERF_ENTRY_HEADER_LEN as u32;
        let data_off = name_off + name_bytes.len() as u32;
        let entry_len = data_off + val_bytes.len() as u32;

        buf.extend_from_slice(&entry_len.to_le_bytes());
        buf.extend_from_slice(&name_off.to_le_bytes());
        buf.extend_from_slice(&(val_bytes.len() as u32).to_le_bytes());
        buf.push(b'B');
        buf.push(1); // flags
        buf.push(5); // units: string
        buf.push(1); // variability: constant
        buf.extend_from_slice(&data_off.to_le_bytes());
        buf.extend_from_slice(&name_bytes);
        buf.extend_from_slice(&val_bytes);
    }

    fn push_long_entry(buf: &mut Vec<u8>, name: &str, value: i64) {
        let mut name_bytes = name.as_bytes().to_vec();
        name_bytes.push(0);
        let name_off = HSPERF_ENTRY_HEADER_LEN as u32;
        let data_off = name_off + name_bytes.len() as u32;
        let entry_len = data_off + 8;

        buf.extend_from_slice(&entry_len.to_le_bytes());
        buf.extend_from_slice(&name_off.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes()); // scalar
        buf.push(b'J');
        buf.push(1);
        buf.push(1);
        buf.push(2);
        buf.extend_from_slice(&data_off.to_le_bytes());
        buf.extend_from_slice(&name_bytes);
        buf.extend_from_slice(&value.to_le_bytes());
    }

    fn build_hsperf_v2(entries_fn: impl FnOnce(&mut Vec<u8>) -> u32) -> Vec<u8> {
        let mut body = Vec::new();
        let num_entries = entries_fn(&mut body);
        let used = (HSPERF_PROLOGUE_LEN + body.len()) as u32;
        let mut out = Vec::with_capacity(used as usize);
        out.extend_from_slice(&HSPERF_MAGIC);
        out.push(1); // little-endian
        out.push(2); // major v2
        out.push(0); // minor
        out.push(1); // accessible
        out.extend_from_slice(&used.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u64.to_le_bytes());
        out.extend_from_slice(&(HSPERF_PROLOGUE_LEN as u32).to_le_bytes());
        out.extend_from_slice(&num_entries.to_le_bytes());
        out.extend_from_slice(&body);
        out
    }

    #[test]
    fn parses_hsperfdata_v2_counters_and_sanitizes_strings() {
        let raw = build_hsperf_v2(|b| {
            push_string_entry(b, "sun.rt.javaCommand", "SpaceGame.jar --fullscreen\r\n");
            push_string_entry(b, "java.property.java.version", "21.0.5");
            push_string_entry(b, "java.property.java.vm.name", "OpenJDK 64-Bit Server VM");
            push_long_entry(b, "java.threads.live", 18);
            push_long_entry(b, "sun.gc.collector.0.invocations", 7);
            push_long_entry(b, "sun.gc.collector.1.invocations", 2);
            push_long_entry(b, "sun.gc.metaspace.used", 33_554_432);
            7
        });

        let info = parse_hsperfdata(4321, &raw).expect("parse hsperfdata");
        assert_eq!(info.pid, 4321);
        assert_eq!(info.entrypoint.as_deref(), Some("SpaceGame.jar"));
        assert_eq!(info.command_line, "SpaceGame.jar --fullscreen");
        assert_eq!(info.java_version.as_deref(), Some("21.0.5"));
        assert_eq!(info.vm_name.as_deref(), Some("OpenJDK 64-Bit Server VM"));
        assert_eq!(info.threads_live, Some(18));
        assert_eq!(info.gc_collections, Some(9));
        assert_eq!(info.metaspace_used_bytes, Some(33_554_432));

        let rt = info.into_runtime_info();
        assert_eq!(rt.runtime, "jvm");
        assert_eq!(rt.details["threads_live"], json!(18));
        assert_eq!(rt.details["gc_collections"], json!(9));
    }

    #[test]
    fn rejects_invalid_or_truncated_hsperfdata() {
        assert!(parse_hsperfdata(100, b"NOT_HSPERF").is_none());
        assert!(parse_hsperfdata(0, &build_hsperf_v2(|b| {
            push_string_entry(b, "java.property.java.version", "21");
            1
        })).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_hsperfdata_file() {
        let sb = farsite_game_testkit::GameSandbox::new("jvm");
        let (real, link) = (sb.file("12345"), sb.file("12346"));
        let raw = build_hsperf_v2(|b| {
            push_string_entry(b, "java.property.java.version", "21.0.5");
            1
        });
        std::fs::write(&real, &raw).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();

        assert!(read_hsperfdata_file(&real, 12345).is_some());
        assert!(read_hsperfdata_file(&link, 12346).is_none());
    }

    #[test]
    fn parses_big_endian_hsperfdata_and_runtime_version_fallback() {
        let name_bytes = b"java.property.java.runtime.version\0";
        let val_bytes = b"17.0.12+7\0";
        let name_off = HSPERF_ENTRY_HEADER_LEN as u32;
        let data_off = name_off + name_bytes.len() as u32;
        let entry_len = data_off + val_bytes.len() as u32;

        let mut body = Vec::new();
        body.extend_from_slice(&entry_len.to_be_bytes());
        body.extend_from_slice(&name_off.to_be_bytes());
        body.extend_from_slice(&(val_bytes.len() as u32).to_be_bytes());
        body.push(b'B');
        body.push(1);
        body.push(5);
        body.push(1);
        body.extend_from_slice(&data_off.to_be_bytes());
        body.extend_from_slice(name_bytes);
        body.extend_from_slice(val_bytes);

        let used = (HSPERF_PROLOGUE_LEN + body.len()) as u32;
        let mut raw = Vec::new();
        raw.extend_from_slice(&HSPERF_MAGIC);
        raw.push(0); // big-endian
        raw.push(2); // major v2
        raw.push(0);
        raw.push(1);
        raw.extend_from_slice(&used.to_be_bytes());
        raw.extend_from_slice(&0u32.to_be_bytes());
        raw.extend_from_slice(&0u64.to_be_bytes());
        raw.extend_from_slice(&(HSPERF_PROLOGUE_LEN as u32).to_be_bytes());
        raw.extend_from_slice(&1u32.to_be_bytes());
        raw.extend_from_slice(&body);

        let info = parse_hsperfdata(5050, &raw).expect("parse big-endian hsperfdata");
        assert_eq!(info.java_version.as_deref(), Some("17.0.12+7"));
        assert_eq!(info.entrypoint, None);
    }

    #[test]
    fn rejects_malformed_hsperfdata_headers_and_oversized_files() {
        let insp = JvmRuntimeInspector;
        assert_eq!(insp.id(), "jvm");
        assert!(insp.supports_language(GameLanguageKind::Java));
        assert!(insp.supports_language(GameLanguageKind::Haxe));
        assert!(!insp.supports_language(GameLanguageKind::Csharp));
        assert!(query_jvm_process(0).is_none());

        // Unsupported major version (v1)
        let mut bad_ver = build_hsperf_v2(|b| {
            push_string_entry(b, "java.property.java.version", "21");
            1
        });
        bad_ver[5] = 1;
        assert!(parse_hsperfdata(10, &bad_ver).is_none());

        // Invalid byte_order (2)
        let mut bad_endian = build_hsperf_v2(|b| {
            push_string_entry(b, "java.property.java.version", "21");
            1
        });
        bad_endian[4] = 2;
        assert!(parse_hsperfdata(10, &bad_endian).is_none());

        // Zero-length entry must break safely without looping.
        let mut zero_entry = build_hsperf_v2(|b| {
            b.extend_from_slice(&[0u8; 20]);
            1
        });
        assert!(parse_hsperfdata(10, &zero_entry).is_none());
        zero_entry.clear();

        // Oversized hsperfdata file (> 256 KiB) must be rejected.
        let sb = farsite_game_testkit::GameSandbox::new("jvmbig");
        let big = sb.file("10");
        std::fs::write(&big, vec![0u8; (MAX_HSPERF_FILE_BYTES as usize) + 16]).unwrap();
        assert!(read_hsperfdata_file(&big, 10).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn discovers_live_jvm_and_skips_dead_pid_and_symlinked_dir() {
        let sb = farsite_game_testkit::GameSandbox::new("jvmdisc");
        let my_pid = std::process::id();
        let real_dir = sb.dir("hsperfdata_me");
        let link_dir = sb.file("hsperfdata_link");
        std::os::unix::fs::symlink(&real_dir, &link_dir).unwrap();

        let raw = build_hsperf_v2(|b| {
            push_string_entry(b, "sun.rt.javaCommand", "RaylibGame.jar");
            push_string_entry(b, "java.property.java.version", "21.0.5");
            2
        });
        std::fs::write(real_dir.join(my_pid.to_string()), &raw).unwrap();
        std::fs::write(real_dir.join("99999999"), &raw).unwrap();
        std::fs::write(real_dir.join("not-a-pid"), &raw).unwrap();

        assert!(discover_jvm_in_dirs(std::slice::from_ref(&link_dir)).is_empty());
        let found = discover_jvm_in_dirs(std::slice::from_ref(&real_dir));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].pid, my_pid);
        assert_eq!(found[0].entrypoint.as_deref(), Some("RaylibGame.jar"));
    }
}
