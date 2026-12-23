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
            let path = entry.path();
            if path.is_dir() {
                collect_rs_files_recursive(&path, out);
            } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
                out.push(path);
            }
        }
    }

    fn contains_shell_sleep(line: &str) -> bool {
        let needle = concat!("sl", "eep ");
        let bytes = line.as_bytes();
        let mut idx = 0;
        while let Some(rel) = line[idx..].find(needle) {
            let start = idx + rel;
            let after = start + needle.len();
            let boundary_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
            if boundary_ok && bytes.get(after).is_some_and(u8::is_ascii_digit) {
                return true;
            }
            idx = after;
        }
        false
    }

    fn check_forbidden_patterns(
        label: &str,
        line_number: usize,
        line: &str,
        scope: &str,
        out: &mut Vec<String>,
    ) {
        if line.contains(concat!("thread::", "sleep"))
            || line.contains(concat!("time::", "sleep"))
            || contains_shell_sleep(line)
        {
            out.push(format!("{label}:{line_number}: forbidden sleep in {scope}"));
        }
        if line.contains(concat!("env::", "temp_dir(")) || line.contains(concat!("/", "tmp/")) {
            out.push(format!(
                "{label}:{line_number}: use TestSandbox instead of temp_dir/tmp in {scope}"
            ));
        }
        if line.contains(concat!(".elapsed", "()")) {
            out.push(format!(
                "{label}:{line_number}: forbidden wall-clock elapsed timing in {scope}"
            ));
        }
        if line.contains(concat!("#[", "ignore")) || line.contains(concat!("#[cfg(", "target_os")) {
            out.push(format!(
                "{label}:{line_number}: forbidden OS skip attribute in {scope}"
            ));
        }
        if line.contains(concat!("Command::", "new(")) {
            out.push(format!(
                "{label}:{line_number}: use in-process seam instead of Command::new"
            ));
        }
        if line.contains(concat!("env::", "set_var("))
            || line.contains(concat!("env::", "remove_var("))
        {
            out.push(format!(
                "{label}:{line_number}: forbidden global env mutation"
            ));
        }
    }

    fn standalone_test_file(path: &Path) -> bool {
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        name == "tests.rs"
            || name.ends_with("_tests.rs")
            || path.components().any(|part| part.as_os_str() == "tests")
    }

    fn test_module_ranges(lines: &[&str]) -> Vec<(usize, usize)> {
        let mut ranges = Vec::new();
        for (attribute, line) in lines.iter().enumerate() {
            if line.trim() != "#[cfg(test)]" {
                continue;
            }
            let Some(module) =
                (attribute + 1..lines.len()).find(|index| !lines[*index].trim().is_empty())
            else {
                continue;
            };
            if !lines[module].trim().contains("mod ") || !lines[module].contains('{') {
                continue;
            }
            let (mut depth, mut end) = (0i32, lines.len());
            for (index, source_line) in lines.iter().enumerate().skip(module) {
                for ch in source_line.chars() {
                    if ch == '{' {
                        depth += 1;
                    } else if ch == '}' {
                        depth -= 1;
                    }
                }
                if depth == 0 {
                    end = index + 1;
                    break;
                }
            }
            ranges.push((attribute, end));
        }
        ranges
    }

    fn test_attribute(line: &str) -> bool {
        let line = line.trim();
        line == "#[test]" || line == "#[tokio::test]" || line.starts_with("#[tokio::test(")
    }

    fn audit_test_lengths(
        label: &str,
        lines: &[&str],
        start: usize,
        end: usize,
        max_lines: usize,
        kind: &str,
        violations: &mut Vec<String>,
    ) {
        let mut index = start;
        while index < end {
            if !test_attribute(lines[index]) {
                index += 1;
                continue;
            }
            let mut function = index + 1;
            while function < end && !lines[function].contains("fn ") {
                function += 1;
            }
            let (mut depth, mut started, mut closing) = (0i32, false, function);
            while closing < end {
                for ch in lines[closing].chars() {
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
                closing += 1;
            }
            let length = closing.saturating_sub(index) + 1;
            if length > max_lines {
                violations.push(format!(
                    "{label}:{}: {kind} is {length} lines (>{max_lines})",
                    index + 1
                ));
            }
            index = closing + 1;
        }
    }

    fn audit_src_unit_tests(crates_dir: &Path, src_dir: &Path, violations: &mut Vec<String>) {
        let mut files = Vec::new();
        collect_rs_files_recursive(src_dir, &mut files);
        for path in files {
            let source = std::fs::read_to_string(&path).expect("read src file");
            let lines: Vec<&str> = source.lines().collect();
            let label = path
                .strip_prefix(crates_dir)
                .unwrap_or(&path)
                .display()
                .to_string()
                .replace('\\', "/");
            if standalone_test_file(&path) {
                if lines.len() > 400 {
                    violations.push(format!(
                        "{label}: {} lines exceeds 400-line cap",
                        lines.len()
                    ));
                }
                for (index, line) in lines.iter().enumerate() {
                    check_forbidden_patterns(&label, index + 1, line, "unit test", violations);
                }
                audit_test_lengths(&label, &lines, 0, lines.len(), 40, "unit test", violations);
                continue;
            }
            for (start, end) in test_module_ranges(&lines) {
                for (index, line) in lines[start..end].iter().enumerate() {
                    check_forbidden_patterns(
                        &label,
                        start + index + 1,
                        line,
                        "unit test",
                        violations,
                    );
                }
                audit_test_lengths(&label, &lines, start, end, 40, "unit test", violations);
            }
        }
    }

    pub fn collect_workspace_hygiene_violations(crates_dir: &Path) -> Vec<String> {
        let mut violations = Vec::new();
        for entry in std::fs::read_dir(crates_dir)
            .expect("read crates dir")
            .flatten()
        {
            let crate_dir = entry.path();
            let tests_dir = crate_dir.join("tests");
            if tests_dir.is_dir() {
                let mut files = Vec::new();
                collect_rs_files_recursive(&tests_dir, &mut files);
                for path in files {
                    let source = std::fs::read_to_string(&path).expect("read test file");
                    let label = path
                        .strip_prefix(crates_dir)
                        .unwrap_or(&path)
                        .display()
                        .to_string()
                        .replace('\\', "/");
                    let lines: Vec<&str> = source.lines().collect();
                    if lines.len() > 400 {
                        violations.push(format!(
                            "{label}: {} lines exceeds 400-line cap",
                            lines.len()
                        ));
                    }
                    for (index, line) in lines.iter().enumerate() {
                        check_forbidden_patterns(
                            &label,
                            index + 1,
                            line,
                            "integration test",
                            &mut violations,
                        );
                    }
                    audit_test_lengths(
                        &label,
                        &lines,
                        0,
                        lines.len(),
                        60,
                        "integration test",
                        &mut violations,
                    );
                }
            }
            let src_dir = crate_dir.join("src");
            if src_dir.is_dir() {
                audit_src_unit_tests(crates_dir, &src_dir, &mut violations);
            }
        }
        violations.sort();
        violations.dedup();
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

    #[test]
    fn hygiene_scans_early_modules_flavored_tests_and_standalone_files() {
        let sandbox = TestSandbox::new("hygiene");
        let crates_dir = sandbox.dir("crates");
        let src_dir = crates_dir.join("sample/src");
        std::fs::create_dir_all(&src_dir).unwrap();
        let env_call = ["env::", "set_var("].concat();
        let mut source = format!(
            "#[cfg(test)]\nmod early_tests {{\n    #[test]\n    fn early() {{\n        {env_call}\"KEY\", \"value\");\n    }}\n}}\nmod tests {{}}\n"
        );
        source.push_str(
            "#[cfg(test)]\nmod configured_tests {\n    #[tokio::test(flavor = \"current_thread\")]\n    async fn lengthy() {\n",
        );
        for _ in 0..39 {
            source.push_str("        let _value = 1;\n");
        }
        source.push_str("    }\n}\n");
        std::fs::write(src_dir.join("lib.rs"), source).unwrap();
        std::fs::write(src_dir.join("tests.rs"), "// fixture\n".repeat(401)).unwrap();
        let violations = hygiene::collect_workspace_hygiene_violations(&crates_dir);
        assert!(
            violations
                .iter()
                .any(|v| v.contains("sample/src/lib.rs:5: forbidden global env mutation"))
        );
        assert!(
            violations
                .iter()
                .any(|v| v.contains("sample/src/lib.rs:11: unit test is 42 lines (>40)"))
        );
        assert!(
            violations
                .iter()
                .any(|v| v.contains("sample/src/tests.rs: 401 lines exceeds 400-line cap"))
        );
    }
}
