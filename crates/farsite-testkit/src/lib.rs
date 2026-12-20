//! Shared dev-only test fixtures: RAII `TestSandbox`, IPC request builders,
//! corpus path resolver, and lightweight local HTTP stub server.

use farsite_proto::{IpcCommand, IpcRequest, RequestOptions};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

static SANDBOX_COUNTER: AtomicU64 = AtomicU64::new(1);

/// RAII temporary directory guaranteed to be unique per test function (PID + atomic counter)
/// and cleaned up automatically on `Drop`, even if a test panics.
#[derive(Debug)]
pub struct TestSandbox {
    root: PathBuf,
}

impl TestSandbox {
    pub fn new(prefix: &str) -> Self {
        let seq = SANDBOX_COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "farsite-test-{prefix}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create TestSandbox dir");
        Self { root }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn dir(&self, name: &str) -> PathBuf {
        let p = self.root.join(name);
        std::fs::create_dir_all(&p).expect("create sandbox subdir");
        p
    }

    pub fn socket(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn runtime_dir(&self) -> PathBuf {
        self.dir("runtime")
    }

    pub fn chrome_cache_dir(&self) -> PathBuf {
        self.dir("chrome-cache")
    }
}

impl Drop for TestSandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

/// Resolve the shared `fixtures/corpus` directory from any workspace crate.
pub fn corpus_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("fixtures")
        .join("corpus")
}

/// Build an `IpcRequest` with default options for a named session.
pub fn ipc_req(session: &str, command: IpcCommand) -> IpcRequest {
    IpcRequest {
        options: RequestOptions {
            session: Some(session.to_string()),
            ..RequestOptions::default()
        },
        command,
    }
}

/// Build an `IpcRequest` with custom `RequestOptions` for a named session.
pub fn ipc_req_with(session: &str, mut options: RequestOptions, command: IpcCommand) -> IpcRequest {
    options.session = Some(session.to_string());
    IpcRequest { options, command }
}

/// Extract an HTTP request header value (case-insensitive) from a raw HTTP/1.1 request buffer.
pub fn parse_http_header(raw_req: &str, name: &str) -> String {
    for line in raw_req.lines().skip(1) {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case(name)
        {
            return v.trim().to_string();
        }
    }
    "none".to_string()
}

/// Start a dynamic local HTTP/1.1 server on an ephemeral localhost port.
/// The handler receives `(path, raw_request)` and returns `(content_type, body)`.
pub async fn start_http_server<F>(handler: F) -> String
where
    F: Fn(&str, &str) -> (&'static str, String) + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind dynamic test server");
    let addr = listener.local_addr().expect("dynamic test server addr");
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = raw
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (ctype, body) = h(path, &raw);
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

/// Start a single-page HTML HTTP/1.1 server on an ephemeral localhost port.
pub async fn start_html_server(html: &'static str) -> String {
    start_http_server(move |_, _| ("text/html; charset=utf-8", html.to_string())).await
}

/// Start a minimal local HTTP/1.1 stub server mapping request paths to `(content_type, body)`.
pub async fn start_stub_server(routes: Vec<(&str, &str, &str)>) -> String {
    let table: Arc<HashMap<String, (String, String)>> = Arc::new(
        routes
            .into_iter()
            .map(|(p, ct, body)| (p.to_string(), (ct.to_string(), body.to_string())))
            .collect(),
    );
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind stub server");
    let addr = listener.local_addr().expect("stub server addr");
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let table = Arc::clone(&table);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let raw_path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let path = raw_path.split('?').next().unwrap_or(raw_path);
                let (status, ct, body) = if let Some((ct, body)) = table.get(path) {
                    ("200 OK", ct.as_str(), body.as_str())
                } else if let Some((ct, body)) = table.get("/") {
                    ("200 OK", ct.as_str(), body.as_str())
                } else {
                    ("404 Not Found", "text/plain", "not found")
                };
                let resp = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

/// HTTP response descriptor for [`start_route_server`].
#[derive(Debug, Clone)]
pub struct RouteResponse {
    pub status: &'static str,
    pub content_type: &'static str,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

impl RouteResponse {
    pub fn html(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/html; charset=utf-8",
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn json(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "application/json",
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn text(status: &'static str, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            headers: Vec::new(),
            body: body.into(),
        }
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }
}

/// Start a dynamic local HTTP/1.1 route server supporting custom status codes and headers.
pub async fn start_route_server<F>(handler: F) -> String
where
    F: Fn(&str, &str) -> RouteResponse + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind route test server");
    let addr = listener.local_addr().expect("route test server addr");
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = [0u8; 8192];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = raw
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let r = h(path, &raw);
                let mut head = format!(
                    "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\n",
                    r.status,
                    r.content_type,
                    r.body.len()
                );
                for (k, v) in &r.headers {
                    head.push_str(&format!("{k}: {v}\r\n"));
                }
                head.push_str("Connection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(r.body.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[cfg(test)]
mod hygiene {
    use std::path::{Path, PathBuf};

    fn collect_rs_files_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                collect_rs_files_recursive(&p, out);
            } else if p.extension().and_then(|e| e.to_str()) == Some("rs") {
                out.push(p);
            }
        }
    }

    fn check_forbidden_patterns(
        label: &str,
        ln: usize,
        line: &str,
        scope: &str,
        out: &mut Vec<String>,
    ) {
        if line.contains("thread::sleep") || line.contains("time::sleep") {
            out.push(format!("{label}:{ln}: forbidden sleep in {scope}"));
        }
        if line.contains("env::temp_dir(") || line.contains("\"/tmp/") {
            out.push(format!(
                "{label}:{ln}: use TestSandbox instead of temp_dir/tmp in {scope}"
            ));
        }
        if line.contains(".elapsed()") {
            out.push(format!("{label}:{ln}: forbidden wall-clock .elapsed() in {scope}"));
        }
        if line.contains("#[ignore") || line.contains("#[cfg(target_os") {
            out.push(format!("{label}:{ln}: forbidden OS skip or #[ignore] in {scope}"));
        }
        if scope == "integration test" {
            if line.contains("Command::new(") {
                out.push(format!("{label}:{ln}: use in-process seam instead of Command::new"));
            }
            if line.contains("env::set_var(") || line.contains("env::remove_var(") {
                out.push(format!("{label}:{ln}: forbidden global env mutation"));
            }
        }
    }

    fn audit_src_unit_tests(crates_dir: &Path, src_dir: &Path, violations: &mut Vec<String>) {
        let mut files = Vec::new();
        collect_rs_files_recursive(src_dir, &mut files);
        for path in files {
            let src = std::fs::read_to_string(&path).expect("read src file");
            let is_test_file = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name == "tests.rs" || name.ends_with("_tests.rs"));
            let lines: Vec<&str> = src.lines().collect();
            let start = if is_test_file {
                0
            } else if let Some(pos) = lines.iter().position(|l| l.trim() == "mod tests {") {
                pos
            } else if let Some(pos) = lines.iter().position(|l| l.trim() == "#[cfg(test)]") {
                pos
            } else {
                continue;
            };
            let label = path
                .strip_prefix(crates_dir)
                .unwrap_or(&path)
                .display()
                .to_string();
            for (offset, line) in lines[start..].iter().enumerate() {
                check_forbidden_patterns(&label, start + offset + 1, line, "unit test", violations);
            }
            let mut i = start;
            while i < lines.len() {
                if lines[i].trim() == "#[test]" || lines[i].trim() == "#[tokio::test]" {
                    let mut j = i + 1;
                    while j < lines.len() && !lines[j].contains("fn ") {
                        j += 1;
                    }
                    let (mut depth, mut started, mut k) = (0i32, false, j);
                    while k < lines.len() {
                        for ch in lines[k].chars() {
                            if ch == '{' {
                                depth += 1;
                                started = true;
                            } else if ch == '}' {
                                depth -= 1;
                            }
                        }
                        if started && depth == 0 {
                            break;
                        }
                        k += 1;
                    }
                    let len = k.saturating_sub(i) + 1;
                    if len > 40 {
                        violations.push(format!("{label}:{}: unit test is {len} lines (>40)", i + 1));
                    }
                    i = k + 1;
                    continue;
                }
                i += 1;
            }
        }
    }

    pub fn collect_workspace_hygiene_violations(crates_dir: &Path) -> Vec<String> {
        let mut violations = Vec::new();
        for entry in std::fs::read_dir(crates_dir).expect("read crates dir").flatten() {
            let tests_dir = entry.path().join("tests");
            if tests_dir.is_dir() {
                let mut tfiles = Vec::new();
                collect_rs_files_recursive(&tests_dir, &mut tfiles);
                for path in tfiles {
                    let src = std::fs::read_to_string(&path).expect("read test file");
                    let label = path
                        .strip_prefix(crates_dir)
                        .unwrap_or(&path)
                        .display()
                        .to_string();
                    let line_count = src.lines().count();
                    if line_count > 400 {
                        violations.push(format!("{label}: {line_count} lines exceeds 400-line cap"));
                    }
                    for (idx, line) in src.lines().enumerate() {
                        check_forbidden_patterns(
                            &label,
                            idx + 1,
                            line,
                            "integration test",
                            &mut violations,
                        );
                    }
                    let lines: Vec<&str> = src.lines().collect();
                    let mut i = 0;
                    while i < lines.len() {
                        if matches!(lines[i].trim(), "#[test]" | "#[tokio::test]") {
                            let mut j = i + 1;
                            while j < lines.len() && !lines[j].contains("fn ") {
                                j += 1;
                            }
                            let (mut depth, mut started, mut k) = (0i32, false, j);
                            while k < lines.len() {
                                for ch in lines[k].chars() {
                                    if ch == '{' {
                                        depth += 1;
                                        started = true;
                                    } else if ch == '}' {
                                        depth -= 1;
                                    }
                                }
                                if started && depth == 0 {
                                    break;
                                }
                                k += 1;
                            }
                            let len = k.saturating_sub(i) + 1;
                            if len > 60 {
                                violations.push(format!(
                                    "{label}:{}: integration test is {len} lines (>60)",
                                    i + 1
                                ));
                            }
                            i = k + 1;
                        } else {
                            i += 1;
                        }
                    }
                }
            }
            let src_dir = entry.path().join("src");
            if src_dir.is_dir() {
                audit_src_unit_tests(crates_dir, &src_dir, &mut violations);
            }
        }
        violations
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sandbox_cleans_up_on_drop_and_is_unique() {
        let p1 = {
            let s1 = TestSandbox::new("unit");
            let s2 = TestSandbox::new("unit");
            assert_ne!(s1.path(), s2.path());
            std::fs::write(s1.file("a.txt"), "ok").unwrap();
            assert!(s1.file("a.txt").is_file());
            s1.path().to_path_buf()
        };
        assert!(!p1.exists());
    }

    #[test]
    fn workspace_integration_tests_enforce_hygiene_invariants() {
        let crates_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        let violations = hygiene::collect_workspace_hygiene_violations(&crates_dir);
        assert!(
            violations.is_empty(),
            "test hygiene violations:\n{}",
            violations.join("\n")
        );
    }
}
