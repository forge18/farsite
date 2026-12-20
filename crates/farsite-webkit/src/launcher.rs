//! Playwright WebKit binary discovery, installation and process lifecycle.
//! System WebDriver is available for explicitly requested desktop automation.

use crate::inspector::{self, Browser};
use crate::pipe;
use crate::pipe::transport;
use crate::transport::{WebDriverClient, WebKitError};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone)]
pub struct WebKitLaunchOptions {
    pub viewport: (u32, u32),
    pub headed: bool,
    pub proxy: Option<String>,
    pub ignore_https_errors: bool,
}

impl std::fmt::Debug for WebKitLaunchOptions {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("WebKitLaunchOptions")
            .field("viewport", &self.viewport)
            .field("headed", &self.headed)
            .field("proxy", &self.proxy.as_ref().map(|_| "[redacted]"))
            .field("ignore_https_errors", &self.ignore_https_errors)
            .finish()
    }
}

pub(crate) struct ProxySettings {
    pub server: String,
    pub credentials: Option<(String, String)>,
    pub authorization: Option<String>,
}

pub(crate) fn parse_proxy(proxy: Option<&str>) -> Result<Option<ProxySettings>, WebKitError> {
    let Some(proxy) = proxy else { return Ok(None) };
    let source = if proxy.contains("://") {
        proxy.to_string()
    } else {
        format!("http://{proxy}")
    };
    let mut url = reqwest::Url::parse(&source).map_err(|e| transport(e.to_string()))?;
    let credentials = if !url.username().is_empty() || url.password().is_some() {
        Some((
            decode_userinfo(url.username())?,
            decode_userinfo(url.password().unwrap_or(""))?,
        ))
    } else {
        None
    };
    url.set_username("")
        .map_err(|_| transport("invalid proxy username"))?;
    url.set_password(None)
        .map_err(|_| transport("invalid proxy password"))?;
    let authorization = credentials.as_ref().map(|(user, password)| {
        use base64::Engine as _;
        format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"))
        )
    });
    Ok(Some(ProxySettings {
        server: url.to_string(),
        credentials,
        authorization,
    }))
}

fn decode_userinfo(value: &str) -> Result<String, WebKitError> {
    let mut decoded = Vec::with_capacity(value.len());
    let mut bytes = value.bytes();
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let high = bytes.next().and_then(hex_value);
            let low = bytes.next().and_then(hex_value);
            let (Some(high), Some(low)) = (high, low) else {
                return Err(transport("invalid percent-encoded proxy credentials"));
            };
            decoded.push(high * 16 + low);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).map_err(|_| transport("proxy credentials are not valid UTF-8"))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn redact_proxy_authorization(headers: &mut Vec<(String, String)>) {
    headers.retain(|(name, _)| !name.eq_ignore_ascii_case("proxy-authorization"));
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
    child: WebKitChild,
    base_url: String,
    driver_path: PathBuf,
    browser: Option<Arc<Browser>>,
}

enum WebKitChild {
    Standard(Child),
    #[cfg(windows)]
    Inspector(pipe::WindowsChild),
}

impl WebKitChild {
    fn id(&self) -> u32 {
        match self {
            Self::Standard(child) => child.id(),
            #[cfg(windows)]
            Self::Inspector(child) => child.id(),
        }
    }

    fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        match self {
            Self::Standard(child) => child.try_wait(),
            #[cfg(windows)]
            Self::Inspector(child) => child.try_wait(),
        }
    }

    fn kill(&mut self) -> std::io::Result<()> {
        match self {
            Self::Standard(child) => child.kill(),
            #[cfg(windows)]
            Self::Inspector(child) => child.kill(),
        }
    }

    fn wait(&mut self) -> std::io::Result<ExitStatus> {
        match self {
            Self::Standard(child) => child.wait(),
            #[cfg(windows)]
            Self::Inspector(child) => child.wait(),
        }
    }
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
        #[cfg(unix)]
        let mut cmd = Command::new(&binary);
        #[cfg(unix)]
        cmd.args(["--inspector-pipe", "--no-startup-window"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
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
        #[cfg(unix)]
        let (child, reader, writer) = pipe::spawn(&mut cmd)?;
        #[cfg(windows)]
        let (child, reader, writer) = pipe::spawn(
            &binary,
            if opts.headed {
                &["--inspector-pipe", "--no-startup-window"]
            } else {
                &["--inspector-pipe", "--no-startup-window", "--headless"]
            },
        )?;
        #[cfg(unix)]
        let child = WebKitChild::Standard(child);
        #[cfg(windows)]
        let child = WebKitChild::Inspector(child);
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
            child: WebKitChild::Standard(child),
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
        let platform = resolve_linux_webkit_platform(&release)?;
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

pub fn resolve_linux_webkit_platform(os_release: &str) -> Result<&'static str, WebKitError> {
    let field = |key: &str| {
        os_release
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once('=')?;
                (name == key).then(|| value.trim().trim_matches(['"', '\'']).to_string())
            })
            .unwrap_or_default()
    };
    let id = field("ID").to_ascii_lowercase();
    let version = field("VERSION_ID");
    let like = field("ID_LIKE").to_ascii_lowercase();
    let codename = field("UBUNTU_CODENAME").to_ascii_lowercase();
    if id == "ubuntu" {
        return match version.as_str() {
            "22.04" => Ok("ubuntu-22.04"),
            "24.04" => Ok("ubuntu-24.04"),
            "26.04" => Ok("ubuntu-26.04"),
            _ => Err(transport(unsupported_linux_webkit_message(&id, &version))),
        };
    }
    match codename.as_str() {
        "jammy" => return Ok("ubuntu-22.04"),
        "noble" => return Ok("ubuntu-24.04"),
        "resolute" => return Ok("ubuntu-26.04"),
        _ => {}
    }
    if like.split_whitespace().any(|base| base == "ubuntu") {
        return Ok("ubuntu-24.04");
    }
    if id == "debian" || like.split_whitespace().any(|base| base == "debian") {
        let major = version.split('.').next().unwrap_or("");
        return match major {
            "13" => Ok("debian-13"),
            "12" => Ok("debian-12"),
            _ if id != "debian" => Ok("debian-12"),
            _ => Err(transport(unsupported_linux_webkit_message(&id, &version))),
        };
    }
    Err(transport(unsupported_linux_webkit_message(&id, &version)))
}

fn unsupported_linux_webkit_message(id: &str, version: &str) -> String {
    format!(
        "unsupported Linux WebKit distribution '{id} {version}'; set FARSITE_WEBKIT_BIN or opt in to FARSITE_WEBKIT_WEBDRIVER=1"
    )
}

fn verify_sha256(bytes: &[u8], expected: &str) -> Result<(), WebKitError> {
    if expected.len() != 64 || !expected.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(transport("invalid expected WebKit SHA-256 checksum"));
    }
    let actual = sha256_hex(bytes);
    if !actual.eq_ignore_ascii_case(expected) {
        return Err(transport(format!(
            "WebKit archive SHA-256 mismatch: expected {expected}, got {actual}"
        )));
    }
    Ok(())
}

fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h = [
        0x6a09e667u32,
        0xbb67ae85,
        0x3c6ef372,
        0xa54ff53a,
        0x510e527f,
        0x9b05688c,
        0x1f83d9ab,
        0x5be0cd19,
    ];
    let mut padded = data.to_vec();
    let bit_len = (padded.len() as u64).wrapping_mul(8);
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, bytes) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(bytes.try_into().expect("four-byte word"));
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut z] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let t1 = z
                .wrapping_add(s1)
                .wrapping_add((e & f) ^ (!e & g))
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            [a, b, c, d, e, f, g, z] = [t1.wrapping_add(t2), a, b, c, d.wrapping_add(t1), e, f, g];
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, z]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h.iter().map(|word| format!("{word:08x}")).collect()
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
    install_webkit_binary_inner(false).await
}

async fn install_webkit_binary_inner(force: bool) -> Result<PathBuf, WebKitError> {
    let (revision, platform) = platform_archive()?;
    let cache = farsite_proto::farsite_cache_dir();
    let destination = cache.join(format!("webkit-{revision}"));
    if !force
        && executable(&destination, false).is_file()
        && executable(&destination, true).is_file()
    {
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
        if let Ok(expected) = std::env::var("FARSITE_WEBKIT_SHA256") {
            let bytes = std::fs::read(&archive).map_err(|e| transport(format!("read WebKit archive for checksum: {e}")))?;
            verify_sha256(&bytes, &expected)?;
        }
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
        if destination.exists() {
            std::fs::remove_dir_all(&destination).map_err(|e| transport(format!("remove old WebKit cache: {e}")))?;
        }
        std::fs::rename(&extracted, &destination).map_err(|e| transport(e.to_string()))?;
        Ok(executable(&destination, false))
    }
    .await;
    let _ = std::fs::remove_dir_all(staging);
    result
}

/// Force a fresh Playwright WebKit install, then remove older cached revisions.
pub async fn update_webkit_binary() -> Result<PathBuf, WebKitError> {
    let binary = install_webkit_binary_inner(true).await?;
    let keep = binary.parent().map(Path::to_path_buf);
    for path in webkit_cache_dirs()? {
        if Some(&path) != keep.as_ref() {
            std::fs::remove_dir_all(&path).map_err(|e| {
                transport(format!("remove old WebKit cache {}: {e}", path.display()))
            })?;
        }
    }
    Ok(binary)
}

/// Remove cached numeric WebKit revision directories under the farsite cache dir.
pub fn clean_webkit_cache() -> Result<Vec<String>, WebKitError> {
    let paths = webkit_cache_dirs()?;
    for path in &paths {
        std::fs::remove_dir_all(path)
            .map_err(|e| transport(format!("remove WebKit cache {}: {e}", path.display())))?;
    }
    Ok(paths
        .iter()
        .map(|path| path.display().to_string())
        .collect())
}

fn webkit_cache_dirs() -> Result<Vec<PathBuf>, WebKitError> {
    let root = farsite_proto::farsite_cache_dir();
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(transport(format!("read WebKit cache: {error}"))),
    };
    entries
        .map(|entry| {
            entry
                .map(|entry| entry.path())
                .map_err(|error| transport(format!("read WebKit cache entry: {error}")))
        })
        .filter_map(|entry| match entry {
            Ok(path)
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("webkit-"))
                    .is_some_and(|revision| revision.parse::<u32>().is_ok())
                    && path.is_dir() =>
            {
                Some(Ok(path))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error)),
        })
        .collect()
}

#[cfg(test)]
mod security_tests {
    use super::{
        WebKitLaunchOptions, parse_proxy, redact_proxy_authorization,
        resolve_linux_webkit_platform, validate_webkit_download_url, validate_zip_entries,
    };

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
        let _sandbox = farsite_testkit::TestSandbox::new("webkit-download-url");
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

    #[test]
    fn linux_platform_resolution_covers_supported_families() {
        let _sandbox = farsite_testkit::TestSandbox::new("webkit-linux-platform");
        assert_eq!(
            resolve_linux_webkit_platform("ID=ubuntu\nVERSION_ID=22.04").unwrap(),
            "ubuntu-22.04"
        );
        assert_eq!(
            resolve_linux_webkit_platform("ID=debian\nVERSION_ID=13").unwrap(),
            "debian-13"
        );
        assert_eq!(
            resolve_linux_webkit_platform("ID=linuxmint\nUBUNTU_CODENAME=noble").unwrap(),
            "ubuntu-24.04"
        );
        assert_eq!(
            resolve_linux_webkit_platform("ID=pop\nID_LIKE=ubuntu\nVERSION_ID=22.04").unwrap(),
            "ubuntu-24.04"
        );
        assert!(
            resolve_linux_webkit_platform("ID=fedora\nVERSION_ID=42")
                .unwrap_err()
                .to_string()
                .contains("FARSITE_WEBKIT_BIN")
        );
    }

    #[test]
    fn linux_platform_resolution_maps_supported_ubuntu_debian_versions() {
        let _sandbox = farsite_testkit::TestSandbox::new("webkit-linux-versions");
        assert_eq!(
            resolve_linux_webkit_platform("ID=ubuntu\nVERSION_ID=24.04").unwrap(),
            "ubuntu-24.04"
        );
        assert_eq!(
            resolve_linux_webkit_platform("ID=ubuntu\nVERSION_ID=26.04").unwrap(),
            "ubuntu-26.04"
        );
        assert_eq!(
            resolve_linux_webkit_platform("ID=debian\nVERSION_ID=12.5").unwrap(),
            "debian-12"
        );
        assert_eq!(
            resolve_linux_webkit_platform("ID=kali\nID_LIKE=debian\nVERSION_ID=2025.1").unwrap(),
            "debian-12"
        );
    }

    #[test]
    fn webkit_archive_checksum_uses_sha256() {
        let _sandbox = farsite_testkit::TestSandbox::new("webkit-sha256");
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(super::verify_sha256(b"abc", expected).is_ok());
        assert!(super::verify_sha256(b"abc", &"0".repeat(64)).is_err());
    }

    #[test]
    fn proxy_credentials_are_stripped_and_redacted() {
        let proxy = parse_proxy(Some("http://user%40example:p%3Ass@proxy.test:8080"))
            .unwrap()
            .unwrap();
        assert_eq!(proxy.server, "http://proxy.test:8080/");
        assert!(!proxy.server.contains("user"));
        assert_eq!(
            proxy
                .credentials
                .as_ref()
                .map(|(u, p)| (u.as_str(), p.as_str())),
            Some(("user@example", "p:ss"))
        );
        assert_eq!(
            proxy.authorization.as_deref(),
            Some("Basic dXNlckBleGFtcGxlOnA6c3M=")
        );
        let launch = WebKitLaunchOptions {
            proxy: Some("http://user:p%3Ass@proxy.test:8080".into()),
            ..Default::default()
        };
        assert!(!format!("{launch:?}").contains("p%3Ass"));
        let mut headers = vec![
            ("Proxy-Authorization".into(), "private".into()),
            ("Accept".into(), "*/*".into()),
        ];
        redact_proxy_authorization(&mut headers);
        assert_eq!(headers, [("Accept".into(), "*/*".into())]);
    }
}
