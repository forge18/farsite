//! Private Chromium process and profile lifecycle for [`crate::WebCdpEngineAdapter`].
//!
//! Enforces loopback-only HTTP launch URLs by default, rejects symlinked local HTML files
//! (CWE-59), allocates exclusive CSPRNG `0o700` temp profiles, and guarantees cleanup on `Drop`.

use farsite_game_proto::{DiagnosticCode, GameDiagnostic};
use farsite_game_runtime::cdp::{
    CdpSession, find_chromium_binary, read_devtools_ws_url, validate_loopback_http_url,
};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::{Child, Command};

/// Owns a spawned Chromium process and its private `0o700` temp profile directory,
/// guaranteeing termination and profile cleanup even if dropped without `detach()`.
pub(crate) struct ManagedBrowser {
    child: Option<Child>,
    profile_dir: Option<PathBuf>,
}

impl ManagedBrowser {
    pub(crate) fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    pub(crate) async fn shutdown(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.kill().await;
            let _ = ch.wait().await;
        }
        if let Some(dir) = self.profile_dir.take() {
            remove_private_profile_dir(&dir);
        }
    }

    pub(crate) async fn launch(
        slug: &str,
        display_name: &str,
        headed_env_vars: &[&str],
        url: &str,
    ) -> Result<(Self, CdpSession), GameDiagnostic> {
        let chrome = find_chromium_binary().ok_or_else(|| {
            diag(
                DiagnosticCode::EngineError,
                format!(
                    "Chromium/Chrome not found for {display_name} (set FARSITE_CHROME_BIN or attach via `attach http://127.0.0.1:9222`)"
                ),
            )
        })?;
        let dir = create_private_profile_dir(slug).map_err(|e| {
            diag(DiagnosticCode::EngineError, format!("create private browser profile: {e}"))
        })?;
        let mut cmd = Command::new(&chrome);
        cmd.arg("--remote-debugging-port=0")
            .arg(format!("--user-data-dir={}", dir.display()))
            .arg("--no-first-run")
            .arg("--no-default-browser-check");
        let headed = headed_env_vars
            .iter()
            .any(|k| std::env::var(k).as_deref() == Ok("1"));
        if !headed {
            cmd.arg("--headless=new");
        }
        cmd.arg(url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());

        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                remove_private_profile_dir(&dir);
                return Err(diag(DiagnosticCode::EngineError, format!("spawn Chromium failed: {e}")));
            }
        };
        let Some(stderr) = child.stderr.take() else {
            let mut managed = Self { child: Some(child), profile_dir: Some(dir) };
            managed.shutdown().await;
            return Err(diag(DiagnosticCode::EngineError, "Chromium stderr pipe unavailable"));
        };
        let mut managed = Self { child: Some(child), profile_dir: Some(dir) };
        let ws_url = match read_devtools_ws_url(stderr).await {
            Ok(ws) => ws,
            Err(m) => {
                managed.shutdown().await;
                return Err(diag(DiagnosticCode::EngineError, m));
            }
        };
        let cdp = match CdpSession::connect(&ws_url).await {
            Ok(c) => c,
            Err(m) => {
                managed.shutdown().await;
                return Err(diag(DiagnosticCode::EngineError, m));
            }
        };
        wait_document_complete(&cdp).await;
        Ok((managed, cdp))
    }
}

impl Drop for ManagedBrowser {
    fn drop(&mut self) {
        if let Some(mut ch) = self.child.take() {
            let _ = ch.start_kill();
        }
        if let Some(dir) = self.profile_dir.take() {
            remove_private_profile_dir(&dir);
        }
    }
}

async fn wait_document_complete(cdp: &CdpSession) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(3);
    while tokio::time::Instant::now() < deadline {
        if cdp
            .evaluate_json("document.readyState")
            .await
            .ok()
            .and_then(|v| v.as_str().map(|s| s == "complete"))
            .unwrap_or(false)
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
}

pub(crate) fn validate_launch_http_url(raw: &str) -> Result<String, String> {
    if std::env::var("FARSITE_ALLOW_REMOTE_GAME_URL").as_deref() == Ok("1") {
        let trimmed = raw.trim();
        if trimmed.contains('@')
            || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(
                "launch URL must not contain credentials, whitespace, or control characters".into(),
            );
        }
        return Ok(trimmed.to_string());
    }
    validate_loopback_http_url(raw)
}

/// Resolve a local `.html`/`.htm` launch path to a properly encoded `file://` URL, rejecting
/// symlinks (CWE-59) so an untrusted project cannot redirect Chromium to an arbitrary local file.
pub(crate) fn resolve_local_html_file_url(raw: &str) -> Result<Option<String>, String> {
    let p = Path::new(raw);
    let is_html_ext = p
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("html") || e.eq_ignore_ascii_case("htm"));
    if !is_html_ext {
        return Ok(None);
    }
    let meta = match p.symlink_metadata() {
        Ok(m) => m,
        Err(_) => return Ok(None),
    };
    if meta.file_type().is_symlink() {
        return Err(format!("refusing to open symlinked HTML file '{}'", p.display()));
    }
    if !meta.is_file() {
        return Ok(None);
    }
    let abs = std::fs::canonicalize(p).map_err(|e| format!("canonicalize HTML path: {e}"))?;
    let url = url::Url::from_file_path(&abs)
        .map_err(|()| format!("cannot encode local HTML path '{}'", abs.display()))?;
    Ok(Some(url.to_string()))
}

pub(crate) fn create_private_profile_dir(slug: &str) -> std::io::Result<PathBuf> {
    let nonce = farsite_core::hex_encode(
        &farsite_core::random_bytes::<16>().map_err(std::io::Error::other)?,
    );
    let dir = std::env::temp_dir().join(format!("fg-{slug}-{}-{nonce}", std::process::id()));
    farsite_core::reject_symlink_path(&dir)?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&dir)?;
    #[cfg(windows)]
    farsite_core::restrict_windows_owner_acl(&dir)?;
    Ok(dir)
}

pub(crate) fn remove_private_profile_dir(dir: &Path) {
    if let Ok(meta) = dir.symlink_metadata()
        && meta.is_dir()
        && !meta.file_type().is_symlink()
    {
        let _ = std::fs::remove_dir_all(dir);
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic { code, message: message.into(), target: None }
}

#[cfg(test)]
mod tests {
    use super::*;
    use farsite_game_testkit::GameSandbox;

    #[test]
    fn private_profile_dir_is_random_owner_only_and_cleans_up_on_drop() {
        let a = create_private_profile_dir("test").unwrap();
        let b = create_private_profile_dir("test").unwrap();
        assert_ne!(a, b);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = a.symlink_metadata().unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o700);
        }
        {
            let _guard = ManagedBrowser { child: None, profile_dir: Some(a.clone()) };
        }
        assert!(!a.exists());
        remove_private_profile_dir(&b);
        assert!(!b.exists());
    }

    #[test]
    fn local_html_resolver_encodes_regular_files_and_rejects_symlinks() {
        let sb = GameSandbox::new("html-url");
        let real = sb.file("game page#1.html");
        std::fs::write(&real, "<html></html>").unwrap();
        let encoded = resolve_local_html_file_url(real.to_str().unwrap()).unwrap().unwrap();
        assert!(encoded.starts_with("file://") && encoded.contains("game%20page%231.html"));

        #[cfg(unix)]
        {
            let secret = sb.file("secret.txt");
            std::fs::write(&secret, "top-secret").unwrap();
            let link = sb.file("index.html");
            std::os::unix::fs::symlink(&secret, &link).unwrap();
            let err = resolve_local_html_file_url(link.to_str().unwrap()).unwrap_err();
            assert!(err.contains("symlink"));
        }
    }
}
