//! Playwright WebKit binary discovery, installation and process lifecycle.
//! System WebDriver is available for explicitly requested desktop automation.

use crate::inspector::{self, Browser};
#[cfg(unix)]
use crate::pipe;
use crate::pipe::transport;
use crate::transport::{WebDriverClient, WebKitError};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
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
        let p = farsite_proto::normalize_os_path(&env_path);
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
        "/usr/bin/webkit2gtk-driver",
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
            for bin in [
                "WebKitWebDriver",
                "WebKitWebDriver.exe",
                "safaridriver",
                "webkit2gtk-driver",
            ] {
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
    browser: Option<Arc<Browser>>,
}

impl WebKitProcess {
    pub async fn launch(opts: WebKitLaunchOptions) -> Result<Self, WebKitError> {
        Self::launch_with_download_dir(
            opts,
            farsite_proto::farsite_cache_dir().join("webkit-downloads"),
        )
        .await
    }

    pub async fn launch_with_download_dir(
        opts: WebKitLaunchOptions,
        download_dir: PathBuf,
    ) -> Result<Self, WebKitError> {
        if std::env::var_os("FARSITE_TAURI_APP").is_some()
            || std::env::var("FARSITE_WEBKIT_WEBDRIVER").as_deref() == Ok("1")
        {
            return Self::launch_webdriver().await;
        }
        Self::launch_inspector(opts, download_dir).await
    }

    #[cfg(unix)]
    async fn launch_inspector(
        opts: WebKitLaunchOptions,
        download_dir: PathBuf,
    ) -> Result<Self, WebKitError> {
        let binary = find_webkit_binary(opts.headed).ok_or_else(|| {
            WebKitError::DriverNotFound(
                "run farsite install webkit or set FARSITE_WEBKIT_BIN".into(),
            )
        })?;
        std::fs::create_dir_all(&download_dir).map_err(|e| transport(e.to_string()))?;
        let mut cmd = Command::new(&binary);
        cmd.args(["--inspector-pipe", "--no-startup-window"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if !opts.headed {
            cmd.arg("--headless");
        }
        #[cfg(target_os = "macos")]
        if let Some(root) = binary.ancestors().nth(4) {
            cmd.env("DYLD_FRAMEWORK_PATH", root)
                .env("DYLD_LIBRARY_PATH", root);
        }
        #[cfg(target_os = "linux")]
        cmd.env("WEBKIT_FORCE_COMPLEX_TEXT", "1");
        let (child, reader, writer) = pipe::spawn(&mut cmd)?;
        let (pipe, events) = pipe::Pipe::connect(reader, writer);
        let browser = Browser::new(pipe, events, download_dir);
        let base_url = format!("inspector-pipe://{}", child.id());
        let proc = Self {
            child,
            base_url,
            driver_path: binary,
            browser: Some(browser.clone()),
        };
        browser
            .pipe
            .root("Playwright.enable", serde_json::json!({}))
            .await?;
        inspector::register(proc.base_url.clone(), &browser);
        Ok(proc)
    }

    #[cfg(not(unix))]
    async fn launch_inspector(
        _opts: WebKitLaunchOptions,
        _download_dir: PathBuf,
    ) -> Result<Self, WebKitError> {
        Err(WebKitError::Launch("inspector pipe unavailable on this platform; set FARSITE_WEBKIT_WEBDRIVER=1 for WebDriver".into()))
    }

    fn launch_webdriver_command(driver: &Path, port: u16) -> Command {
        let mut cmd = Command::new(driver);
        if driver
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.eq_ignore_ascii_case("safaridriver"))
        {
            cmd.args(["-p", &port.to_string()]);
        } else {
            cmd.arg(format!("--port={port}"));
        }
        cmd
    }

    async fn launch_webdriver() -> Result<Self, WebKitError> {
        let driver = find_webkit_driver().ok_or_else(|| {
            WebKitError::DriverNotFound(
                "install `webkit2gtk-driver` on Linux, enable `safaridriver --enable` on macOS, or set FARSITE_WEBKIT_DRIVER"
                    .into(),
            )
        })?;
        let port = pick_free_port()?;
        let base_url = format!("http://127.0.0.1:{port}");
        let mut cmd = Self::launch_webdriver_command(&driver, port);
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
            browser: None,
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

    pub fn has_exited(&mut self) -> bool {
        self.child.try_wait().ok().flatten().is_some()
    }
}

impl Drop for WebKitProcess {
    fn drop(&mut self) {
        if let Some(browser) = &self.browser {
            inspector::unregister(&self.base_url);
            browser.pipe.close();
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                if self.child.try_wait().ok().flatten().is_some() {
                    return;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let pid = self.child.id();
        #[cfg(unix)]
        let _ = Command::new("kill")
            .args(["-TERM", "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        #[cfg(windows)]
        let _ = Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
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

fn executable(root: &Path, headed: bool) -> PathBuf {
    #[cfg(target_os = "macos")]
    {
        let _ = headed;
        root.join("Playwright.app/Contents/MacOS/Playwright")
    }
    #[cfg(target_os = "linux")]
    {
        root.join(if headed {
            "minibrowser-gtk/MiniBrowser"
        } else {
            "minibrowser-wpe/MiniBrowser"
        })
    }
    #[cfg(target_os = "windows")]
    {
        let _ = headed;
        root.join("Playwright.exe")
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = headed;
        root.join("Playwright")
    }
}

fn cache_roots() -> (Vec<PathBuf>, Vec<PathBuf>) {
    let mut farsite = vec![farsite_proto::farsite_cache_dir()];
    let mut playwright = Vec::new();
    if let Some(home) = farsite_proto::user_home_dir() {
        farsite.extend([
            home.join(".cache/farsite"),
            home.join("Library/Caches/farsite"),
        ]);
        playwright.extend([
            home.join("Library/Caches/ms-playwright"),
            home.join(".cache/ms-playwright"),
        ]);
    }
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        playwright.push(PathBuf::from(local).join("ms-playwright"));
    }
    (farsite, playwright)
}

fn newest_binary(roots: &[PathBuf], headed: bool) -> Option<PathBuf> {
    roots
        .iter()
        .filter_map(|root| std::fs::read_dir(root).ok())
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let rev = entry
                .file_name()
                .to_str()?
                .strip_prefix("webkit-")?
                .parse::<u32>()
                .ok()?;
            let path = executable(&entry.path(), headed);
            path.is_file().then_some((rev, path))
        })
        .max_by_key(|(rev, _)| *rev)
        .map(|(_, path)| path)
}

pub fn find_webkit_binary(headed: bool) -> Option<PathBuf> {
    if let Ok(path) = std::env::var("FARSITE_WEBKIT_BIN") {
        let path = farsite_proto::normalize_os_path(&path);
        if path.is_file() {
            return Some(path);
        }
    }
    let (farsite, playwright) = cache_roots();
    newest_binary(&farsite, headed).or_else(|| newest_binary(&playwright, headed))
}

fn platform_archive() -> Result<(u32, String), WebKitError> {
    let arm = cfg!(target_arch = "aarch64");
    let suffix = if arm { "-arm64" } else { "" };
    #[cfg(target_os = "macos")]
    {
        let output = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .map_err(|e| transport(e.to_string()))?;
        let version = String::from_utf8_lossy(&output.stdout);
        let major = version
            .trim()
            .split('.')
            .next()
            .and_then(|s| s.parse::<u32>().ok())
            .unwrap_or(0);
        let (rev, platform) = match major {
            14 => (2251, "mac-14"),
            15 => (2414, "mac-15"),
            26.. => (2414, "mac-26"),
            _ => return Err(transport(format!("unsupported macOS version {version}"))),
        };
        Ok((rev, format!("{platform}{suffix}")))
    }
    #[cfg(target_os = "linux")]
    {
        let release =
            std::fs::read_to_string("/etc/os-release").map_err(|e| transport(e.to_string()))?;
        let field = |key: &str| {
            release
                .lines()
                .find_map(|line| line.strip_prefix(key))
                .unwrap_or("")
                .trim_matches('"')
        };
        let platform = match (field("ID="), field("VERSION_ID=")) {
            ("ubuntu", "22.04") => "ubuntu-22.04",
            ("ubuntu", "24.04") => "ubuntu-24.04",
            ("ubuntu", "26.04") => "ubuntu-26.04",
            ("debian", "12") => "debian-12",
            ("debian", "13") => "debian-13",
            _ => return Err(transport("unsupported Linux WebKit distribution")),
        };
        Ok((2414, format!("{platform}{suffix}")))
    }
    #[cfg(target_os = "windows")]
    {
        let _ = suffix;
        if cfg!(target_arch = "x86_64") {
            Ok((2414, "win64".into()))
        } else {
            Err(transport("unsupported Windows WebKit architecture"))
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        let _ = suffix;
        Err(transport("unsupported WebKit platform"))
    }
}

pub(crate) fn validate_webkit_download_url(url: &str) -> Result<(), WebKitError> {
    let parsed = reqwest::Url::parse(url)
        .map_err(|e| transport(format!("invalid WebKit download URL: {e}")))?;
    if parsed.scheme() != "https" || parsed.host_str() != Some("cdn.playwright.dev") {
        return Err(transport(
            "WebKit download URL must use HTTPS on cdn.playwright.dev",
        ));
    }
    Ok(())
}

pub(crate) fn validate_zip_entries(archive: &Path) -> Result<(), WebKitError> {
    let bytes = std::fs::read(archive).map_err(|e| transport(e.to_string()))?;
    let tail_start = bytes.len().saturating_sub(22 + u16::MAX as usize);
    let eocd = (tail_start..bytes.len().saturating_sub(21))
        .rev()
        .find(|offset| {
            bytes.get(*offset..*offset + 4) == Some(&[0x50, 0x4b, 0x05, 0x06])
                && bytes
                    .get(*offset + 20..*offset + 22)
                    .and_then(|v| v.try_into().ok())
                    .map(u16::from_le_bytes)
                    .is_some_and(|comment| *offset + 22 + usize::from(comment) == bytes.len())
        })
        .ok_or_else(|| transport("invalid WebKit ZIP central directory"))?;
    let entries = zip_u16(&bytes, eocd + 10)?;
    let central_size = zip_u32(&bytes, eocd + 12)? as usize;
    let central_start = zip_u32(&bytes, eocd + 16)? as usize;
    let mut cursor = central_start;
    if zip_u16(&bytes, eocd + 4)? != 0
        || zip_u16(&bytes, eocd + 6)? != 0
        || zip_u16(&bytes, eocd + 8)? != entries
    {
        return Err(transport("multi-disk WebKit ZIP archives are unsupported"));
    }
    let central_end = cursor
        .checked_add(central_size)
        .filter(|end| *end <= eocd)
        .ok_or_else(|| transport("invalid WebKit ZIP central directory bounds"))?;
    if entries == u16::MAX || central_size == u32::MAX as usize || cursor == u32::MAX as usize {
        return Err(transport("ZIP64 WebKit archives are unsupported"));
    }
    for _ in 0..entries {
        if bytes.get(cursor..cursor + 4) != Some(&[0x50, 0x4b, 0x01, 0x02]) {
            return Err(transport("invalid WebKit ZIP entry"));
        }
        let name_len = usize::from(zip_u16(&bytes, cursor + 28)?);
        let extra_len = usize::from(zip_u16(&bytes, cursor + 30)?);
        let comment_len = usize::from(zip_u16(&bytes, cursor + 32)?);
        let name_start = cursor
            .checked_add(46)
            .ok_or_else(|| transport("invalid WebKit ZIP entry"))?;
        let name_end = name_start
            .checked_add(name_len)
            .filter(|end| *end <= central_end)
            .ok_or_else(|| transport("invalid WebKit ZIP filename bounds"))?;
        let name = &bytes[name_start..name_end];
        validate_zip_name(name)?;
        let local = zip_u32(&bytes, cursor + 42)? as usize;
        if bytes.get(local..local + 4) != Some(&[0x50, 0x4b, 0x03, 0x04]) {
            return Err(transport("invalid WebKit ZIP local header"));
        }
        let local_name_start = local
            .checked_add(30)
            .ok_or_else(|| transport("invalid WebKit ZIP local header"))?;
        let local_name_len = usize::from(zip_u16(&bytes, local + 26)?);
        let local_name_end = local_name_start
            .checked_add(local_name_len)
            .filter(|end| *end <= central_start)
            .ok_or_else(|| transport("invalid WebKit ZIP local filename bounds"))?;
        let local_name = &bytes[local_name_start..local_name_end];
        validate_zip_name(local_name)?;
        if local_name != name {
            return Err(transport("mismatched WebKit ZIP filenames"));
        }
        cursor = name_end
            .checked_add(extra_len)
            .and_then(|v| v.checked_add(comment_len))
            .filter(|next| *next <= central_end)
            .ok_or_else(|| transport("invalid WebKit ZIP entry bounds"))?;
    }
    if cursor != central_end {
        return Err(transport("invalid WebKit ZIP central directory length"));
    }
    Ok(())
}

fn validate_zip_name(name: &[u8]) -> Result<(), WebKitError> {
    if name.contains(&0)
        || name.starts_with(b"/")
        || name.starts_with(b"\\")
        || name
            .windows(2)
            .any(|pair| pair == b".." || (pair[0].is_ascii_alphabetic() && pair[1] == b':'))
    {
        return Err(transport(format!(
            "unsafe WebKit ZIP entry: {}",
            String::from_utf8_lossy(name)
        )));
    }
    Ok(())
}

fn zip_u16(bytes: &[u8], offset: usize) -> Result<u16, WebKitError> {
    bytes
        .get(offset..offset + 2)
        .and_then(|value| value.try_into().ok())
        .map(u16::from_le_bytes)
        .ok_or_else(|| transport("invalid WebKit ZIP metadata"))
}

fn zip_u32(bytes: &[u8], offset: usize) -> Result<u32, WebKitError> {
    bytes
        .get(offset..offset + 4)
        .and_then(|value| value.try_into().ok())
        .map(u32::from_le_bytes)
        .ok_or_else(|| transport("invalid WebKit ZIP metadata"))
}

/// Download and extract the published Playwright browser distribution.
pub async fn install_webkit_binary() -> Result<PathBuf, WebKitError> {
    let (revision, platform) = platform_archive()?;
    let cache = farsite_proto::farsite_cache_dir();
    let destination = cache.join(format!("webkit-{revision}"));
    if executable(&destination, false).is_file() && executable(&destination, true).is_file() {
        return Ok(executable(&destination, false));
    }
    let staging = cache.join(format!(".webkit-{revision}-{}", std::process::id()));
    std::fs::create_dir_all(&staging).map_err(|e| transport(e.to_string()))?;
    let result = async {
        let url =
            format!("https://cdn.playwright.dev/builds/webkit/{revision}/webkit-{platform}.zip");
        validate_webkit_download_url(&url)?;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if validate_webkit_download_url(attempt.url().as_str()).is_ok() { attempt.follow() } else { attempt.stop() }
            }))
            .build().map_err(|e| transport(e.to_string()))?;
        let mut response = client.get(&url)
            .send()
            .await
            .map_err(|e| transport(e.to_string()))?
            .error_for_status()
            .map_err(|e| transport(e.to_string()))?;
        let archive = staging.join("webkit.zip");
        let extracted = staging.join("browser");
        std::fs::create_dir(&extracted).map_err(|e| transport(e.to_string()))?;
        use tokio::io::AsyncWriteExt;
        let mut file = tokio::fs::File::create(&archive)
            .await
            .map_err(|e| transport(e.to_string()))?;
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| transport(e.to_string()))?
        {
            file.write_all(&chunk)
                .await
                .map_err(|e| transport(e.to_string()))?;
        }
        file.flush().await.map_err(|e| transport(e.to_string()))?;
        drop(file);
        validate_zip_entries(&archive)?;
        #[cfg(unix)]
        let status = Command::new("unzip")
            .arg("-q")
            .arg(&archive)
            .arg("-d")
            .arg(&extracted)
            .status();
        #[cfg(windows)]
        let status = Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command", "Expand-Archive -LiteralPath $env:FARSITE_WEBKIT_ARCHIVE -DestinationPath $env:FARSITE_WEBKIT_DESTINATION -Force"])
            .env("FARSITE_WEBKIT_ARCHIVE", &archive)
            .env("FARSITE_WEBKIT_DESTINATION", &extracted)
            .status();
        #[cfg(not(any(unix, windows)))]
        let status: std::io::Result<std::process::ExitStatus> =
            Err(std::io::Error::other("zip extraction unavailable"));
        if !status.map_err(|e| transport(e.to_string()))?.success() {
            return Err(transport("WebKit archive extraction failed"));
        }
        for headed in [false, true] {
            let binary = executable(&extracted, headed);
            if !binary.is_file() {
                return Err(transport(format!("archive missing {}", binary.display())));
            }
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mut permissions = std::fs::metadata(&binary)
                    .map_err(|e| transport(e.to_string()))?
                    .permissions();
                permissions.set_mode(permissions.mode() | 0o755);
                std::fs::set_permissions(&binary, permissions)
                    .map_err(|e| transport(e.to_string()))?;
            }
        }
        std::fs::rename(&extracted, &destination).map_err(|e| transport(e.to_string()))?;
        Ok(executable(&destination, false))
    }
    .await;
    let _ = std::fs::remove_dir_all(staging);
    result
}

#[cfg(test)]
mod security_tests {
    use super::{validate_webkit_download_url, validate_zip_entries};

    fn zip_with_entry(name: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0; 30];
        bytes[..4].copy_from_slice(&[0x50, 0x4b, 0x03, 0x04]);
        bytes[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
        bytes.extend_from_slice(name);
        let central_offset = bytes.len() as u32;
        let mut header = vec![0; 46];
        header[..4].copy_from_slice(&[0x50, 0x4b, 0x01, 0x02]);
        header[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
        bytes.extend(header);
        bytes.extend_from_slice(name);
        let central_size = bytes.len() as u32 - central_offset;
        let mut eocd = [0; 22];
        eocd[..4].copy_from_slice(&[0x50, 0x4b, 0x05, 0x06]);
        eocd[8..10].copy_from_slice(&1u16.to_le_bytes());
        eocd[10..12].copy_from_slice(&1u16.to_le_bytes());
        eocd[12..16].copy_from_slice(&central_size.to_le_bytes());
        eocd[16..20].copy_from_slice(&central_offset.to_le_bytes());
        bytes.extend(eocd);
        bytes
    }

    #[test]
    fn webkit_download_url_requires_allowlisted_https_host() {
        assert!(
            validate_webkit_download_url("https://cdn.playwright.dev/builds/webkit.zip").is_ok()
        );
        assert!(validate_webkit_download_url("http://cdn.playwright.dev/file.zip").is_err());
        assert!(
            validate_webkit_download_url("https://cdn.playwright.dev.evil.test/file.zip").is_err()
        );
    }

    #[test]
    fn webkit_zip_rejects_traversal_and_accepts_nested_entries() {
        let sandbox = farsite_testkit::TestSandbox::new("webkit-zip-slip");
        for entry in [b"../evil".as_slice(), b"/etc/passwd", b"C:\\evil"] {
            let path = sandbox.path().join("bad.zip");
            std::fs::write(&path, zip_with_entry(entry)).unwrap();
            assert!(validate_zip_entries(&path).is_err());
        }
        let path = sandbox.path().join("valid.zip");
        std::fs::write(&path, zip_with_entry(b"nested/browser.bin")).unwrap();
        assert!(validate_zip_entries(&path).is_ok());
    }
}
