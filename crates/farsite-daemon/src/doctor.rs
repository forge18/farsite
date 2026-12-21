//! Environment and runtime preflight diagnostics (`farsite doctor`).

use serde_json::{Value, json};
use std::fs::File;
use std::path::{Path, PathBuf};

pub fn browser_inventory() -> Vec<Value> {
    let cache_dir = farsite_proto::farsite_cache_dir();
    let webkit_path = if let Some(path) = farsite_webkit::find_webkit_binary(false) {
        Some(path)
    } else if std::env::var("FARSITE_WEBKIT_WEBDRIVER").as_deref() == Ok("1")
        || std::env::var_os("FARSITE_TAURI_APP").is_some()
    {
        farsite_webkit::find_webkit_driver()
    } else {
        None
    };
    vec![
        browser_report(
            "chrome",
            farsite_cdp::find_chrome_binary()
                .or_else(farsite_cdp::find_chrome_headless_shell_binary),
            &farsite_cdp::chrome_cache_root(),
            "FARSITE_CHROME_PATH",
        ),
        browser_report(
            "firefox",
            farsite_bidi::find_firefox_binary(),
            &farsite_bidi::firefox_cache_root(),
            "FARSITE_FIREFOX_PATH",
        ),
        browser_report("webkit", webkit_path, &cache_dir, "FARSITE_WEBKIT_BIN"),
    ]
}

pub fn run_doctor(daemon_status: Option<Value>) -> Value {
    let cache_dir = farsite_proto::farsite_cache_dir();
    let browsers = browser_inventory();
    let mut warnings = Vec::new();
    let cache_is_writable = cache_writable(&cache_dir);
    for browser in &browsers {
        let name = browser["name"].as_str().unwrap_or("browser");
        if browser["installed"] != true {
            warnings.push(format!("{name} is not installed; run `farsite install {name}` or set its executable path override."));
        }
        if browser["path"].is_string() && browser["executable"] != true {
            warnings.push(format!(
                "{name} was found but is not readable and executable; check file permissions."
            ));
        }
        if let Some(libs) = browser["missing_shared_libs"].as_array()
            && !libs.is_empty()
        {
            let names = libs
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ");
            warnings.push(format!(
                "{name} is missing Linux shared libraries: {names}; install the listed OS packages."
            ));
        }
    }
    if farsite_webkit::find_webkit_driver().is_some()
        && std::env::var("FARSITE_WEBKIT_WEBDRIVER").as_deref() != Ok("1")
    {
        warnings.push(
            "A WebKit WebDriver is installed; set FARSITE_WEBKIT_WEBDRIVER=1 to opt in to it."
                .into(),
        );
    }
    if !cache_is_writable {
        warnings.push(format!(
            "farsite cache {} is not writable; adjust its directory permissions before installing browsers.",
            cache_dir.display()
        ));
    }
    let any_installed = browsers.iter().any(|browser| browser["installed"] == true);
    let critical = browsers.iter().any(|browser| {
        (browser["path"].is_string() && browser["executable"] != true)
            || browser["missing_shared_libs"]
                .as_array()
                .is_some_and(|libs| !libs.is_empty())
    });
    json!({
        "ok": any_installed && !critical,
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol_version": farsite_proto::IPC_PROTOCOL_VERSION,
        "daemon": daemon_status,
        "browsers": browsers,
        "cache_dir": {"path": farsite_proto::format_display_path(&cache_dir), "writable": cache_is_writable},
        "warnings": warnings,
    })
}

fn browser_report(name: &str, path: Option<PathBuf>, cache_root: &Path, env_key: &str) -> Value {
    let installed = path.as_ref().is_some_and(|path| path.is_file());
    let executable = path.as_ref().is_some_and(|path| is_executable(path));
    let source = path.as_ref().map_or("missing", |path| {
        let matches_override = std::iter::once(env_key)
            .chain((name == "webkit").then_some("FARSITE_WEBKIT_DRIVER"))
            .filter_map(|key| std::env::var(key).ok())
            .map(|value| farsite_proto::normalize_os_path(&value))
            .any(|configured| &configured == path);
        if matches_override {
            "environment"
        } else if path.starts_with(cache_root) {
            "farsite_cache"
        } else if farsite_proto::user_home_dir().is_some_and(|home| {
            path.starts_with(home.join(".cache/ms-playwright"))
                || path.starts_with(home.join("Library/Caches/ms-playwright"))
        }) {
            "playwright_cache"
        } else {
            "system"
        }
    });
    let missing_shared_libs = path
        .as_ref()
        .map_or_else(Vec::new, |path| missing_shared_libs(path));
    json!({
        "name": name,
        "installed": installed,
        "source": source,
        "path": path.map(|path| farsite_proto::format_display_path(&path)),
        "executable": executable,
        "missing_shared_libs": missing_shared_libs,
    })
}

fn is_executable(path: &Path) -> bool {
    if !path.is_file() || File::open(path).is_err() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    {
        path.extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
    }
    #[cfg(not(any(unix, windows)))]
    {
        true
    }
}

fn missing_shared_libs(path: &Path) -> Vec<String> {
    if std::env::consts::OS != "linux" {
        return Vec::new();
    }
    std::process::Command::new("ldd")
        .arg(path)
        .output()
        .ok()
        .and_then(|output| String::from_utf8(output.stdout).ok())
        .map_or_else(Vec::new, |output| parse_ldd_missing_libs(&output))
}

pub fn parse_ldd_missing_libs(output: &str) -> Vec<String> {
    output
        .lines()
        .filter_map(|line| {
            let (library, status) = line.split_once("=>")?;
            status
                .trim()
                .starts_with("not found")
                .then(|| library.trim().to_string())
        })
        .collect()
}

fn cache_writable(path: &Path) -> bool {
    let mut candidate = path;
    while !candidate.exists() {
        let Some(parent) = candidate.parent() else {
            return false;
        };
        candidate = parent;
    }
    let Ok(metadata) = std::fs::metadata(candidate) else {
        return false;
    };
    if !metadata.is_dir() || metadata.permissions().readonly() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o222 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_missing_ldd_libraries() {
        let _sandbox = farsite_testkit::TestSandbox::new("doctor-ldd");
        let output = "linux-vdso.so.1 (0x0)\nlibssl.so.3 => not found\nlibc.so.6 => /lib/libc.so.6 (0x1)\nlibX.so => not found\n";
        assert_eq!(parse_ldd_missing_libs(output), ["libssl.so.3", "libX.so"]);
    }

    #[test]
    fn doctor_report_has_expected_json_shape() {
        let _sandbox = farsite_testkit::TestSandbox::new("doctor-json");
        let status = json!({"running": true});
        let report = run_doctor(Some(status.clone()));
        assert!(report["ok"].is_boolean() && report["os"].is_string());
        assert!(report["arch"].is_string() && report["cache_dir"]["writable"].is_boolean());
        assert_eq!(report["daemon"], status);
        assert_eq!(report["version"], env!("CARGO_PKG_VERSION"));
        assert_eq!(
            report["protocol_version"],
            farsite_proto::IPC_PROTOCOL_VERSION
        );
        assert_eq!(report["browsers"].as_array().unwrap().len(), 3);
        for browser in report["browsers"].as_array().unwrap() {
            assert!(browser["name"].is_string() && browser["installed"].is_boolean());
            assert!(browser["source"].is_string() && browser["executable"].is_boolean());
            assert!(browser["missing_shared_libs"].is_array());
        }
        assert!(report["cache_dir"]["path"].is_string() && report["warnings"].is_array());
    }
}
