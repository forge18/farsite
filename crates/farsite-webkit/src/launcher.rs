//! Cross-OS WebKit WebDriver discovery & lifecycle (`safaridriver` on macOS,
//! `WebKitWebDriver` on Linux/Windows).

use crate::transport::{WebDriverClient, WebKitError};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Debug, Clone)]
pub struct WebKitLaunchOptions {
    pub viewport: (u32, u32),
    pub headed: bool,
    pub proxy: Option<String>,
    pub ignore_https_errors: bool,
}

impl Default for WebKitLaunchOptions {
    fn default() -> Self {
        Self {
            viewport: (1280, 720),
            headed: false,
            proxy: None,
            ignore_https_errors: false,
        }
    }
}

/// Locate a system WebKit WebDriver binary (`FARSITE_WEBKIT_DRIVER`, `safaridriver`, or `WebKitWebDriver`).
pub fn find_webkit_driver() -> Option<PathBuf> {
    if let Ok(env_path) = std::env::var("FARSITE_WEBKIT_DRIVER") {
        let p = PathBuf::from(env_path);
        if p.exists() {
            return Some(p);
        }
    }
    #[cfg(target_os = "macos")]
    let candidates: &[&str] = &[
        "/usr/bin/safaridriver",
        "/opt/homebrew/bin/WebKitWebDriver",
        "/usr/local/bin/WebKitWebDriver",
    ];
    #[cfg(target_os = "linux")]
    let candidates: &[&str] = &[
        "/usr/bin/WebKitWebDriver",
        "/usr/local/bin/WebKitWebDriver",
        "/usr/lib/webkit2gtk-4.1/WebKitWebDriver",
    ];
    #[cfg(target_os = "windows")]
    let candidates: &[&str] = &[
        r"C:\Program Files\WebKit\WebKitWebDriver.exe",
        r"C:\Program Files (x86)\WebKit\WebKitWebDriver.exe",
    ];
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    let candidates: &[&str] = &[];

    for c in candidates {
        let p = PathBuf::from(c);
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            for bin in ["WebKitWebDriver", "WebKitWebDriver.exe", "safaridriver"] {
                let p = dir.join(bin);
                if p.exists() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Managed `safaridriver` / `WebKitWebDriver` child process killed cleanly on Drop.
pub struct WebKitProcess {
    child: Child,
    base_url: String,
    driver_path: PathBuf,
}

impl WebKitProcess {
    pub async fn launch(_opts: WebKitLaunchOptions) -> Result<Self, WebKitError> {
        let driver = find_webkit_driver().ok_or_else(|| {
            WebKitError::DriverNotFound(
                "install `webkit2gtk-driver` on Linux, enable `safaridriver --enable` on macOS, or set FARSITE_WEBKIT_DRIVER"
                    .into(),
            )
        })?;
        let port = pick_free_port()?;
        let base_url = format!("http://127.0.0.1:{port}");
        let is_safari = driver
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("safaridriver"));

        let mut cmd = Command::new(&driver);
        if is_safari {
            cmd.args(["-p", &port.to_string()]);
        } else {
            cmd.arg(format!("--port={port}"));
        }
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());

        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        let child = cmd
            .spawn()
            .map_err(|e| WebKitError::Launch(format!("spawn {}: {e}", driver.display())))?;

        let proc = Self {
            child,
            base_url: base_url.clone(),
            driver_path: driver,
        };

        let client = WebDriverClient::new(&base_url)?;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if client.status().await.is_ok() {
                return Ok(proc);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        Err(WebKitError::Launch(format!(
            "{} did not respond on {base_url}/status within 10s",
            proc.driver_path.display()
        )))
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn driver_path(&self) -> &PathBuf {
        &self.driver_path
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }
}

impl Drop for WebKitProcess {
    fn drop(&mut self) {
        let pid = self.child.id();
        #[cfg(unix)]
        let _ = Command::new("kill").args(["-TERM", &format!("-{pid}")])
            .stdout(Stdio::null()).stderr(Stdio::null()).status();
        #[cfg(windows)]
        let _ = Command::new("taskkill").args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null()).stderr(Stdio::null()).status();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pick_free_port() -> Result<u16, WebKitError> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .map_err(|e| WebKitError::Launch(format!("bind ephemeral port: {e}")))?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| WebKitError::Launch(format!("read ephemeral port: {e}")))
}
