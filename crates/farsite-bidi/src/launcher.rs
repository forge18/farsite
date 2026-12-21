//! Firefox process launcher speaking official W3C WebDriver BiDi (`--remote-debugging-port`)
//! with a clean isolated temporary profile (`user.js` disabling telemetry & configuring fake media).

use crate::install::find_installed_firefox;
use crate::transport::{BidiConnection, BidiError};
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

#[derive(Debug, Clone)]
pub struct FirefoxLaunchOptions {
    pub executable: Option<PathBuf>,
    pub headed: bool,
    pub viewport: (u32, u32),
    pub fake_audio: bool,
    pub fake_video: bool,
    pub proxy_server: Option<String>,
    pub proxy_bypass: Vec<String>,
    pub ignore_https_errors: bool,
    pub profile_dir: Option<PathBuf>,
    pub extra_args: Vec<String>,
}

impl Default for FirefoxLaunchOptions {
    fn default() -> Self {
        Self {
            executable: None,
            headed: false,
            viewport: (1280, 720),
            fake_audio: false,
            fake_video: false,
            proxy_server: None,
            proxy_bypass: Vec::new(),
            ignore_https_errors: false,
            profile_dir: None,
            extra_args: Vec::new(),
        }
    }
}

pub fn find_firefox_binary() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("FARSITE_FIREFOX_PATH") {
        let p = farsite_proto::normalize_os_path(&env_path);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Some(cached) = find_installed_firefox() {
        return Some(cached);
    }

    if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local_app_data)
            .join("Mozilla Firefox")
            .join("firefox.exe");
        if p.is_file() {
            return Some(p);
        }
    }

    let candidates: &[&str] = &[
        "/Applications/Firefox.app/Contents/MacOS/firefox",
        "/Applications/Firefox Nightly.app/Contents/MacOS/firefox",
        "/Applications/Firefox Developer Edition.app/Contents/MacOS/firefox",
        "/usr/bin/firefox",
        "/usr/bin/firefox-esr",
        "/snap/bin/firefox",
        r"C:\Program Files\Mozilla Firefox\firefox.exe",
        r"C:\Program Files (x86)\Mozilla Firefox\firefox.exe",
    ];

    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin in ["firefox", "firefox-esr", "firefox.exe"] {
                let candidate = dir.join(bin);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    None
}

/// Live Firefox child process + connected W3C WebDriver BiDi WebSocket + isolated temp profile.
pub struct FirefoxProcess {
    child: Child,
    profile_dir: PathBuf,
    persistent_profile: bool,
    ws_url: String,
    bidi: BidiConnection,
}

impl FirefoxProcess {
    pub async fn launch(opts: FirefoxLaunchOptions) -> Result<Self, BidiError> {
        let mut last_err = None;
        for attempt in 0..2 {
            match Self::launch_once(&opts).await {
                Ok(proc) => return Ok(proc),
                Err(err)
                    if attempt == 0
                        && matches!(
                            err,
                            BidiError::Timeout { ref method, .. } if method == "session.new"
                        ) =>
                {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(150)).await;
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.unwrap_or(BidiError::Closed))
    }

    async fn launch_once(opts: &FirefoxLaunchOptions) -> Result<Self, BidiError> {
        let exe = opts
            .executable
            .clone()
            .or_else(find_firefox_binary)
            .ok_or(BidiError::FirefoxNotFound)?;

        let (profile_dir, persistent_profile) = if let Some(ref pdir) = opts.profile_dir {
            farsite_runtime::acquire_profile_lock(pdir)
                .map_err(BidiError::Launch)?;
            (pdir.clone(), true)
        } else {
            let dir = farsite_runtime::create_private_temp_dir("farsite-firefox")
                .map_err(BidiError::Launch)?;
            (dir, false)
        };

        let mut prefs = String::from(
            r#"user_pref("browser.shell.checkDefaultBrowser", false);
user_pref("browser.startup.homepage", "about:blank");
user_pref("startup.homepage_welcome_url", "about:blank");
user_pref("datareporting.healthreport.uploadEnabled", false);
user_pref("toolkit.telemetry.enabled", false);
user_pref("toolkit.telemetry.reportingpolicy.firstRun", false);
user_pref("browser.tabs.warnOnClose", false);
user_pref("dom.webdriver.enabled", false);
user_pref("media.autoplay.default", 5);
user_pref("remote.active-protocols", 1);
"#,
        );
        let download_dir = profile_dir.join("downloads");
        std::fs::create_dir_all(&download_dir)
            .map_err(|e| BidiError::Launch(format!("create Firefox download dir: {e}")))?;
        let download_dir = download_dir
            .canonicalize()
            .map_err(|e| BidiError::Launch(format!("resolve Firefox download dir: {e}")))?;
        prefs.push_str(&format!(
            "user_pref(\"browser.download.folderList\", 2);\nuser_pref(\"browser.download.dir\", {});\n",
            json!(farsite_proto::format_display_path(&download_dir))
        ));
        prefs.push_str(r#"user_pref("browser.download.useDownloadDir", true);
user_pref("browser.helperApps.neverAsk.saveToDisk", "application/octet-stream,application/pdf,application/zip,application/json,text/csv,text/plain,image/png,image/jpeg");
user_pref("browser.download.alwaysOpenPanel", false);
user_pref("browser.download.always_ask_before_handling_new_types", false);
"#);
        prefs.push_str(fake_media_preferences(opts.fake_audio || opts.fake_video));
        std::fs::write(profile_dir.join("user.js"), prefs)
            .map_err(|e| BidiError::Launch(format!("write user.js: {e}")))?;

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

        cmd.arg("--remote-debugging-port=0")
            .arg("--profile")
            .arg(&profile_dir)
            .arg("--no-remote")
            .arg("--new-instance");

        if !opts.headed {
            cmd.arg("--headless");
        }
        for arg in &opts.extra_args {
            cmd.arg(arg);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| BidiError::Launch(format!("spawn {}: {e}", exe.display())))?;

        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| BidiError::Launch("Firefox stderr pipe missing".into()))?;
        let mut reader = BufReader::new(stderr).lines();

        let ws_base = tokio::time::timeout(Duration::from_secs(30), async {
            let mut recent = Vec::new();
            while let Ok(Some(line)) = reader.next_line().await {
                if let Some(pos) = line.find("WebDriver BiDi listening on ") {
                    let url = line[pos + "WebDriver BiDi listening on ".len()..]
                        .trim()
                        .to_string();
                    tokio::spawn(async move {
                        while let Ok(Some(_)) = reader.next_line().await {}
                    });
                    return Ok(url);
                }
                if recent.len() < 12 {
                    recent.push(line);
                }
            }
            Err(BidiError::Launch(format!(
                "Firefox exited before publishing BiDi WS URL (stderr: {})",
                recent.join(" | ")
            )))
        })
        .await
        .map_err(|_| BidiError::Launch("timed out waiting for Firefox BiDi WS URL".into()))??;

        let ws_url = if ws_base.ends_with("/session") {
            ws_base
        } else {
            format!("{}/session", ws_base.trim_end_matches('/'))
        };

        let mut bidi = BidiConnection::connect(&ws_url)
            .await?
            .with_download_dir(download_dir);

        // Initialize W3C WebDriver BiDi session with optional insecure-TLS and proxy capabilities.
        // Set `unhandledPromptBehavior: ignore` so our `browsingContext.userPromptOpened` handler
        // can supply `accept` and `userText` for alert/confirm/prompt dialogs.
        let mut always_match = serde_json::Map::new();
        always_match.insert(
            "unhandledPromptBehavior".into(),
            json!({ "default": "ignore" }),
        );
        if opts.ignore_https_errors {
            always_match.insert("acceptInsecureCerts".into(), json!(true));
        }
        if let Some(ref proxy) = opts.proxy_server {
            let (server, credentials) = crate::transport::proxy_settings(proxy);
            bidi.proxy_credentials = credentials;
            let proxy = &server;
            let host_port = proxy
                .split("://")
                .nth(1)
                .unwrap_or(proxy)
                .rsplit('@')
                .next()
                .unwrap_or(proxy);
            let mut proxy_obj = if proxy.starts_with("socks5://") || proxy.starts_with("socks5h://") {
                json!({
                    "proxyType": "manual",
                    "socksProxy": host_port,
                    "socksVersion": 5,
                })
            } else {
                json!({
                    "proxyType": "manual",
                    "httpProxy": host_port,
                    "sslProxy": host_port,
                })
            };
            if !opts.proxy_bypass.is_empty() {
                proxy_obj["noProxy"] = json!(opts.proxy_bypass);
            }
            always_match.insert("proxy".into(), proxy_obj);
        }
        let init_res = bidi
            .send_with_timeout(
                "session.new",
                json!({ "capabilities": { "alwaysMatch": always_match } }),
                Duration::from_secs(10),
            )
            .await;
        if let Err(err) = init_res {
            if let Some(p) = child.id() {
                kill_process_group(p);
            }
            let _ = child.kill().await;
            let _ = child.wait().await;
            if persistent_profile {
                let _ = std::fs::remove_file(profile_dir.join(".farsite-profile.lock"));
            } else {
                let _ = std::fs::remove_dir_all(&profile_dir);
            }
            return Err(err);
        }
        let _ = bidi
            .send(
                "session.subscribe",
                json!({
                    "events": [
                        "browsingContext.load",
                        "browsingContext.userPromptOpened",
                        "network.beforeRequestSent",
                        "network.responseCompleted",
                        "network.fetchError",
                        "log.entryAdded"
                    ]
                }),
            )
            .await;

        // Wait briefly for Firefox's initial browser window to finish startup before callers
        // create isolated UserContexts/tabs (avoids a Firefox Fission startup race on Windows
        // where early tabs can be discarded with `DiscardedBrowsingContextError`).
        for _ in 0..20 {
            if let Ok(tree) = bidi
                .send_with_timeout(
                    "browsingContext.getTree",
                    json!({ "maxDepth": 0 }),
                    Duration::from_secs(2),
                )
                .await
                && tree["contexts"]
                    .as_array()
                    .is_some_and(|arr| !arr.is_empty())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        Ok(Self {
            child,
            profile_dir,
            persistent_profile,
            ws_url,
            bidi,
        })
    }

    pub fn ws_url(&self) -> &str {
        &self.ws_url
    }

    pub fn bidi(&self) -> &BidiConnection {
        &self.bidi
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub fn has_exited(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_some()
    }

    pub fn profile_dir(&self) -> &Path {
        &self.profile_dir
    }

    pub async fn close(mut self) {
        let pid = self.child.id();
        if !self.has_exited() {
            let _ = self
                .bidi
                .send_with_timeout("browser.close", json!({}), Duration::from_secs(2))
                .await;
            let exited = tokio::time::timeout(Duration::from_secs(3), self.child.wait())
                .await
                .is_ok();
            if !exited {
                let _ = self.child.kill().await;
                if let Some(p) = pid {
                    kill_process_group(p);
                }
                let _ = self.child.wait().await;
            }
        } else if let Some(p) = pid {
            kill_process_group(p);
        }
        if self.persistent_profile {
            let _ = std::fs::remove_file(self.profile_dir.join(".farsite-profile.lock"));
        } else {
            let _ = std::fs::remove_dir_all(&self.profile_dir);
        }
    }
}

fn fake_media_preferences(enabled: bool) -> &'static str {
    if enabled {
        "user_pref(\"media.navigator.streams.fake\", true);\nuser_pref(\"media.navigator.permission.disabled\", true);\n"
    } else {
        ""
    }
}

impl Drop for FirefoxProcess {
    fn drop(&mut self) {
        if let Some(p) = self.child.id() {
            kill_process_group(p);
        }
        let _ = self.child.start_kill();
        if self.persistent_profile {
            let _ = std::fs::remove_file(self.profile_dir.join(".farsite-profile.lock"));
        } else {
            let _ = std::fs::remove_dir_all(&self.profile_dir);
        }
    }
}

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
    fn fake_video_enables_firefox_fake_stream_preferences() {
        let opts = FirefoxLaunchOptions { fake_video: true, ..Default::default() };
        let prefs = fake_media_preferences(opts.fake_audio || opts.fake_video);
        assert!(prefs.contains("media.navigator.streams.fake"));
        assert!(prefs.contains("media.navigator.permission.disabled"));
    }
}
