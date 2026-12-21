//! Mechanical workspace dependency-isolation tests between `farsite` (web), `farsite-core`,
//! and `farsite-game-*` crates.

use std::path::PathBuf;

fn crates_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn manifest_deps_section(manifest: &str) -> String {
    let mut in_deps = false;
    let mut out = String::new();
    for line in manifest.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            in_deps = trimmed == "[dependencies]" || trimmed.ends_with(".dependencies]");
            continue;
        }
        if in_deps && !trimmed.starts_with('#') {
            out.push_str(trimmed);
            out.push('\n');
        }
    }
    out
}

#[test]
fn web_and_core_crates_never_depend_on_game_or_wgpu_crates() {
    let dir = crates_dir();
    let forbidden = ["farsite-game-", "wgpu", "dssim", "rendiff"];
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("farsite-game-") {
            continue;
        }
        let manifest = std::fs::read_to_string(entry.path().join("Cargo.toml")).unwrap();
        let deps = manifest_deps_section(&manifest);
        for bad in forbidden {
            assert!(!deps.contains(bad), "{name} must not depend on {bad}");
        }
    }
}

#[test]
fn game_crates_never_depend_on_web_or_browser_crates() {
    let dir = crates_dir();
    let forbidden = [
        "farsite-proto", "farsite-runtime", "farsite-net", "farsite-paint",
        "farsite-semantic", "farsite-cache", "farsite-scan", "farsite-cdp",
        "farsite-bidi", "farsite-webkit", "farsite-daemon", "farsite-cli", "farsite-web",
        "oxc_", "reqwest", "scraper",
    ];
    for entry in std::fs::read_dir(&dir).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("farsite-game-") {
            continue;
        }
        let manifest = std::fs::read_to_string(entry.path().join("Cargo.toml")).unwrap();
        let deps = manifest_deps_section(&manifest);
        for bad in forbidden {
            assert!(!deps.contains(bad), "{name} must not depend on {bad}");
        }
    }
}
