//! Stealth Chrome/Chromium process launcher (no `--enable-automation`, isolated temp profile,
//! bare chromeless window when headed, automatic WebSocket endpoint discovery).

use crate::install::{
    find_installed_chrome, find_installed_chrome_headless_shell, locate_chrome_headless_shell_in,
};
use crate::transport::{CdpConnection, CdpError};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

#[derive(Debug, Clone)]
pub struct ChromeLaunchOptions {
    pub executable: Option<PathBuf>,
    pub headed: bool,
    pub viewport: (u32, u32),
    pub proxy_server: Option<String>,
    pub proxy_bypass: Vec<String>,
    pub ignore_https_errors: bool,
    pub extensions: Vec<PathBuf>,
    pub disk_cache_dir: Option<PathBuf>,
    pub profile_dir: Option<PathBuf>,
    pub fake_audio: Option<PathBuf>,
    pub fake_video: Option<PathBuf>,
    pub extra_args: Vec<String>,
}

impl Default for ChromeLaunchOptions {
    fn default() -> Self {
        Self {
            executable: None,
            headed: false,
            viewport: (1280, 720),
            proxy_server: None,
            proxy_bypass: Vec::new(),
            ignore_https_errors: false,
            extensions: Vec::new(),
            disk_cache_dir: Some(default_chrome_disk_cache_dir()),
            profile_dir: None,
            fake_audio: None,
            fake_video: None,
            extra_args: Vec::new(),
        }
    }
}

pub fn default_chrome_disk_cache_dir() -> PathBuf {
    farsite_proto::farsite_cache_dir().join("chrome-disk-cache")
}

/// Locate a usable Chrome/Chromium binary (env override -> farsite cache -> system install).
pub fn find_chrome_binary() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("FARSITE_CHROME_PATH") {
        let p = farsite_proto::normalize_os_path(&env_path);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Some(cached) = find_installed_chrome() {
        return Some(cached);
    }

    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        for rel in [
            r"Google\Chrome\Application\chrome.exe",
            r"Chromium\Application\chrome.exe",
        ] {
            let p = PathBuf::from(&local_app_data).join(rel);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    let candidates: &[&str] = &[
        // macOS
        "/Applications/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        // Linux
        "/usr/bin/google-chrome",
        "/usr/bin/google-chrome-stable",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        // Windows
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];

    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin in ["chrome", "google-chrome", "chromium", "chromium-browser", "chrome.exe"] {
                let candidate = dir.join(bin);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

/// Locate a lightweight `chrome-headless-shell` binary (env override -> farsite cache -> Playwright cache).
pub fn find_chrome_headless_shell_binary() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("FARSITE_CHROME_HEADLESS_SHELL_PATH") {
        let p = farsite_proto::normalize_os_path(&env_path);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Some(cached) = find_installed_chrome_headless_shell() {
        return Some(cached);
    }

    let mut roots = Vec::new();
    if let Some(home) = farsite_proto::user_home_dir() {
        roots.push(home.join("Library/Caches/ms-playwright"));
        roots.push(home.join(".cache/ms-playwright"));
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        roots.push(PathBuf::from(local).join("ms-playwright"));
    }

    roots
        .iter()
        .filter_map(|root| std::fs::read_dir(root).ok())
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let rev = entry
                .file_name()
                .to_str()?
                .strip_prefix("chromium_headless_shell-")?
                .parse::<u32>()
                .ok()?;
            let bin = locate_chrome_headless_shell_in(&entry.path())?;
            Some((rev, bin))
        })
        .max_by_key(|(rev, _)| *rev)
        .map(|(_, bin)| bin)
}

fn env_chrome_override() -> Option<PathBuf> {
    let env_path = std::env::var("FARSITE_CHROME_PATH").ok()?;
    let path = farsite_proto::normalize_os_path(&env_path);
    path.is_file().then_some(path)
}

fn select_chrome_executable(
    explicit_opt: Option<PathBuf>,
    headed: bool,
    has_extensions: bool,
    env_chrome: Option<PathBuf>,
    headless_shell: Option<PathBuf>,
    full_chrome: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(path) = explicit_opt.or(env_chrome) {
        return Some(path);
    }
    if !headed && !has_extensions {
        return headless_shell.or(full_chrome);
    }
    full_chrome
}

fn is_headless_shell_binary(exe: &std::path::Path) -> bool {
    exe.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            lower.contains("headless-shell") || lower.contains("headless_shell")
        })
}

/// Live Chrome child process + connected CDP WebSocket + isolated or persistent user-data-dir.
pub struct ChromeProcess {
    child: Child,
    user_data_dir: PathBuf,
    persistent_profile: bool,
    ws_url: String,
    cdp: CdpConnection,
}

/// Metadata describing a live attachable CDP target (Electron window, WebView2,
/// CEF, Qt WebEngine, Android/MAUI WebView, Chrome tab, or extension view).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct CdpTargetInfo {
    pub id: String,
    pub target_type: String,
    pub title: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ws_url: Option<String>,
}

/// Query `/json/list` (for HTTP endpoints) or `Target.getTargets` (for WS endpoints) to list
/// already-open pages, webviews, Electron windows, and extension targets.
pub async fn list_cdp_targets(endpoint: &str) -> Result<Vec<CdpTargetInfo>, CdpError> {
    let trimmed = endpoint.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        let base = trimmed
            .trim_end_matches('/')
            .trim_end_matches("/json/version")
            .trim_end_matches("/json/list");
        let list_url = format!("{base}/json/list");
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| CdpError::Launch(format!("http client init failed: {e}")))?;
        let resp = client
            .get(&list_url)
            .send()
            .await
            .map_err(|e| CdpError::Launch(format!("failed to query '{list_url}': {e}")))?;
        let body = resp
            .text()
            .await
            .map_err(|e| CdpError::Launch(format!("failed to read '{list_url}': {e}")))?;
        let arr: Vec<serde_json::Value> = serde_json::from_str(&body)
            .map_err(|e| CdpError::Launch(format!("invalid JSON from '{list_url}': {e}")))?;
        return Ok(arr
            .into_iter()
            .map(|v| CdpTargetInfo {
                id: v["id"].as_str().unwrap_or("").to_string(),
                target_type: v["type"].as_str().unwrap_or("page").to_string(),
                title: v["title"].as_str().unwrap_or("").to_string(),
                url: v["url"].as_str().unwrap_or("").to_string(),
                ws_url: v["webSocketDebuggerUrl"].as_str().map(ToString::to_string),
            })
            .collect());
    }
    let cdp = CdpConnection::connect(trimmed).await?;
    list_cdp_targets_via_cdp(&cdp).await
}

pub async fn list_cdp_targets_via_cdp(cdp: &CdpConnection) -> Result<Vec<CdpTargetInfo>, CdpError> {
    let val = cdp
        .send(None, "Target.getTargets", serde_json::json!({}))
        .await?;
    let infos = val["targetInfos"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|v| CdpTargetInfo {
            id: v["targetId"].as_str().unwrap_or("").to_string(),
            target_type: v["type"].as_str().unwrap_or("page").to_string(),
            title: v["title"].as_str().unwrap_or("").to_string(),
            url: v["url"].as_str().unwrap_or("").to_string(),
            ws_url: None,
        })
        .collect();
    Ok(infos)
}

/// Connect to an already-running Chrome/Chromium/Electron/WebView2/CEF/Qt/Android CDP endpoint
/// (`ws://...`, `wss://...`, or `http://host:port`). Falls back to `/json/list` when `/json/version`
/// does not expose a browser-level `webSocketDebuggerUrl` (e.g. Android/MAUI WebViews).
pub async fn connect_cdp_endpoint(endpoint: &str) -> Result<CdpConnection, CdpError> {
    let trimmed = endpoint.trim();
    if trimmed.starts_with("ws://") || trimmed.starts_with("wss://") {
        return CdpConnection::connect(trimmed).await;
    }
    let base = trimmed.trim_end_matches('/');
    let version_url = if base.ends_with("/json/version") {
        base.to_string()
    } else {
        format!("{base}/json/version")
    };
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| CdpError::Launch(format!("http client init failed: {e}")))?;
    if let Ok(resp) = client.get(&version_url).send().await
        && let Ok(body) = resp.text().await
        && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&body)
        && let Some(ws_url) = parsed["webSocketDebuggerUrl"].as_str()
    {
        return CdpConnection::connect(ws_url).await;
    }
    let targets = list_cdp_targets(base).await?;
    let ws_url = targets
        .iter()
        .find(|t| t.target_type == "page" && t.ws_url.is_some())
        .or_else(|| targets.iter().find(|t| t.ws_url.is_some()))
        .and_then(|t| t.ws_url.as_deref())
        .ok_or_else(|| {
            CdpError::Launch(format!(
                "'{version_url}' and '/json/list' did not return any `webSocketDebuggerUrl`"
            ))
        })?;
    CdpConnection::connect(ws_url).await
}

pub fn acquire_profile_lock(dir: &std::path::Path) -> Result<PathBuf, CdpError> {
    farsite_runtime::acquire_profile_lock(dir).map_err(CdpError::Launch)
}

#[cfg(target_os = "linux")]
fn should_disable_linux_sandbox() -> bool {
    if std::env::var("FARSITE_CHROME_NO_SANDBOX").as_deref() == Ok("1") {
        return true;
    }
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status.lines().find_map(|line| {
                let rest = line.strip_prefix("Uid:")?;
                let effective = rest.split_whitespace().nth(1)?;
                Some(effective == "0")
            })
        })
        .unwrap_or(false)
}

impl ChromeProcess {
    pub async fn launch(opts: ChromeLaunchOptions) -> Result<Self, CdpError> {
        let exe = select_chrome_executable(
            opts.executable,
            opts.headed,
            !opts.extensions.is_empty(),
            env_chrome_override(),
            find_chrome_headless_shell_binary(),
            find_chrome_binary(),
        )
        .ok_or(CdpError::ChromeNotFound)?;

        let (user_data_dir, persistent_profile) = if let Some(ref pdir) = opts.profile_dir {
            acquire_profile_lock(pdir)?;
            (pdir.clone(), true)
        } else {
            let dir = farsite_runtime::create_private_temp_dir("farsite-chrome")
                .map_err(CdpError::Launch)?;
            (dir, false)
        };

        let mut cmd = Command::new(&exe);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        cmd.process_group(0);
        #[cfg(windows)]
        if !opts.headed {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        // Stealth & resource-capped flags: omit `--enable-automation`, cap V8 heap, disable autoplay.
        cmd.arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", user_data_dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check")
            .arg("--disable-blink-features=AutomationControlled")
            .arg("--disable-background-networking")
            .arg("--disable-background-timer-throttling")
            .arg("--disable-backgrounding-occluded-windows")
            .arg("--disable-renderer-backgrounding")
            .arg("--disable-sync")
            .arg("--disable-default-apps")
            .arg("--disable-component-update")
            .arg("--metrics-recording-only")
            .arg("--mute-audio")
            .arg("--autoplay-policy=user-gesture-required")
            .arg("--js-flags=--max-old-space-size=512")
            .arg("--password-store=basic")
            .arg("--use-mock-keychain")
            .arg(format!("--window-size={},{}", opts.viewport.0, opts.viewport.1));

        let headless_shell = is_headless_shell_binary(&exe);
        // `chrome-headless-shell` deadlocks the HTTP cache on a second `Target.createBrowserContext`
        // when all contexts share one `--disk-cache-dir`; only full Chrome uses it.
        if !headless_shell
            && let Some(ref cache_dir) = opts.disk_cache_dir
        {
            let _ = std::fs::create_dir_all(cache_dir);
            cmd.arg(format!("--disk-cache-dir={}", cache_dir.display()));
        }

        if opts.extensions.is_empty() {
            cmd.arg("--disable-extensions");
        } else {
            let joined = opts
                .extensions
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(",");
            cmd.arg(format!("--disable-extensions-except={joined}"));
            cmd.arg(format!("--load-extension={joined}"));
        }

        for arg in fake_media_args(opts.fake_audio.as_ref(), opts.fake_video.as_ref()) {
            cmd.arg(arg);
        }

        if let Some(ref proxy) = opts.proxy_server {
            let (server, _) = crate::transport::proxy_settings(proxy);
            cmd.arg(format!("--proxy-server={server}"));
            if !opts.proxy_bypass.is_empty() {
                cmd.arg(format!("--proxy-bypass-list={}", opts.proxy_bypass.join(";")));
            }
        }
        if opts.ignore_https_errors {
            cmd.arg("--ignore-certificate-errors");
        }
        #[cfg(target_os = "linux")]
        if should_disable_linux_sandbox() {
            cmd.arg("--no-sandbox").arg("--disable-dev-shm-usage");
        }

        if opts.headed {
            // Bare chromeless app window: zero URL bar, zero tabs, zero toolbar.
            cmd.arg("--app=about:blank");
        } else {
            // Headless with SwiftShader ANGLE so WebGL 1/2 + Canvas 2D work deterministically even without a GPU.
            if !headless_shell {
                cmd.arg("--headless=new");
            }
            cmd.arg("--enable-features=CDPScreenshotNewSurface")
                .arg("--use-gl=angle")
                .arg("--use-angle=swiftshader")
                .arg("--enable-unsafe-swiftshader")
                .arg("about:blank");
        }

        for arg in &opts.extra_args {
            cmd.arg(arg);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| CdpError::Launch(format!("spawn {}: {e}", exe.display())))?;

        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| CdpError::Launch("Chrome stderr pipe missing".into()))?;
        let mut reader = BufReader::new(stderr).lines();

        let ws_url = tokio::time::timeout(Duration::from_secs(15), async {
            let mut recent_lines = Vec::new();
            while let Ok(Some(line)) = reader.next_line().await {
                if let Some(pos) = line.find("DevTools listening on ") {
                    let url = line[pos + "DevTools listening on ".len()..].trim().to_string();
                    // Continue draining stderr in background so Chrome never blocks on full pipe.
                    tokio::spawn(async move {
                        while let Ok(Some(_)) = reader.next_line().await {}
                    });
                    return Ok(url);
                }
                if recent_lines.len() < 12 {
                    recent_lines.push(line);
                }
            }
            Err(CdpError::Launch(format!(
                "Chrome exited before publishing DevTools WS URL (stderr: {})",
                recent_lines.join(" | ")
            )))
        })
        .await
        .map_err(|_| CdpError::Launch("timed out waiting for Chrome DevTools WS URL".into()))??;

        let mut cdp = CdpConnection::connect(&ws_url).await?;
        cdp.proxy_credentials = opts
            .proxy_server
            .as_deref()
            .and_then(|proxy| crate::transport::proxy_settings(proxy).1);

        Ok(Self {
            child,
            user_data_dir,
            persistent_profile,
            ws_url,
            cdp,
        })
    }

    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    pub fn cdp(&self) -> &CdpConnection {
        &self.cdp
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn has_exited(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_some()
    }

    pub fn user_data_dir(&self) -> &std::path::Path {
        &self.user_data_dir
    }

    /// List active extension service workers / background pages attached to this Chrome instance.
    pub async fn extension_targets(&self) -> Vec<serde_json::Value> {
        let Ok(res) = self
            .cdp
            .send(None, "Target.getTargets", serde_json::json!({}))
            .await
        else {
            return Vec::new();
        };
        res["targetInfos"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter(|t| {
                        let ty = t["type"].as_str().unwrap_or("");
                        let url = t["url"].as_str().unwrap_or("");
                        url.starts_with("chrome-extension://")
                            || matches!(ty, "service_worker" | "background_page")
                    })
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub async fn close(mut self) {
        let pid = self.child.id();
        if !self.has_exited() {
            let _ = self
                .cdp
                .send_with_timeout(None, "Browser.close", serde_json::json!({}), Duration::from_secs(2))
                .await;
            let _ = self.child.kill().await;
            if let Some(p) = pid {
                kill_process_group(p);
            }
            let _ = self.child.wait().await;
        } else if let Some(p) = pid {
            kill_process_group(p);
        }
        if self.persistent_profile {
            let _ = std::fs::remove_file(self.user_data_dir.join(".farsite-profile.lock"));
        } else {
            let _ = std::fs::remove_dir_all(&self.user_data_dir);
        }
    }
}

fn fake_media_args(fake_audio: Option<&PathBuf>, fake_video: Option<&PathBuf>) -> Vec<String> {
    let mut args = Vec::new();
    if fake_audio.is_some() || fake_video.is_some() {
        args.push("--use-fake-ui-for-media-stream".into());
        args.push("--use-fake-device-for-media-stream".into());
    }
    if let Some(path) = fake_audio {
        args.push(format!("--use-file-for-fake-audio-capture={}", path.display()));
    }
    if let Some(path) = fake_video {
        args.push(format!("--use-file-for-fake-video-capture={}", path.display()));
    }
    args
}

impl Drop for ChromeProcess {
    fn drop(&mut self) {
        if let Some(p) = self.child.id() {
            kill_process_group(p);
        }
        let _ = self.child.start_kill();
        if self.persistent_profile {
            let _ = std::fs::remove_file(self.user_data_dir.join(".farsite-profile.lock"));
        } else {
            let _ = std::fs::remove_dir_all(&self.user_data_dir);
        }
    }
}

/// Kill the entire process group (Chrome browser + renderer/GPU helpers) so no helper survives.
fn kill_process_group(pid: u32) {
    #[cfg(unix)]
    {
        let _ = std::process::Command::new("kill")
            .args(["-TERM", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

#[cfg(test)]
mod fake_media_tests {
    use super::*;

    #[test]
    fn fake_video_and_audio_share_media_flags_once() {
        let audio = PathBuf::from("audio.wav");
        let video = PathBuf::from("video.y4m");
        let args = fake_media_args(Some(&audio), Some(&video));
        assert_eq!(args.iter().filter(|arg| *arg == "--use-fake-ui-for-media-stream").count(), 1);
        assert_eq!(args.iter().filter(|arg| *arg == "--use-fake-device-for-media-stream").count(), 1);
        assert!(args.iter().any(|arg| arg == "--use-file-for-fake-video-capture=video.y4m"));
    }

    #[test]
    fn headless_mode_prefers_headless_shell_unless_headed_extensions_or_override() {
        let hs = Some(PathBuf::from("/cache/chrome-headless-shell"));
        let full = Some(PathBuf::from("/apps/chrome"));
        let env_bin = Some(PathBuf::from("/custom/chrome"));
        assert_eq!(select_chrome_executable(None, false, false, None, hs.clone(), full.clone()), hs);
        assert_eq!(select_chrome_executable(None, false, false, None, None, full.clone()), full);
        assert_eq!(select_chrome_executable(None, true, false, None, hs.clone(), full.clone()), full);
        assert_eq!(select_chrome_executable(None, false, true, None, hs.clone(), full.clone()), full);
        assert_eq!(select_chrome_executable(None, false, false, env_bin.clone(), hs, full), env_bin);
        assert!(is_headless_shell_binary(std::path::Path::new("/bin/chrome-headless-shell")));
        assert!(is_headless_shell_binary(std::path::Path::new(r"C:\bin\headless_shell.exe")));
        assert!(!is_headless_shell_binary(std::path::Path::new("/usr/bin/google-chrome")));
    }
}
