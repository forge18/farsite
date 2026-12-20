//! Lightweight local HTTP server for serving `fixtures/corpus/` in tests and benchmarks.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;

pub struct CorpusServer {
    pub addr: SocketAddr,
    handle: JoinHandle<()>,
}

impl CorpusServer {
    pub async fn start(root: impl Into<PathBuf>) -> std::io::Result<Self> {
        let root = root.into();
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;

        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let root = root.clone();
                tokio::spawn(async move {
                    let request = read_request(&mut stream).await;
                    let (status, content_type, body, head) = match request {
                        Ok((method, path)) => {
                            let clean_path = path.split('?').next().unwrap_or("/");
                            let (status, content_type, body) =
                                if matches!(method.as_str(), "GET" | "HEAD")
                                    || (method == "POST"
                                        && matches!(clean_path, "/api/login" | "/api/account"))
                                    || (method == "DELETE" && clean_path == "/api/account")
                                {
                                    serve_path(&root, clean_path)
                                } else {
                                    (
                                        "405 Method Not Allowed",
                                        "text/plain",
                                        b"method not allowed".to_vec(),
                                    )
                                };
                            (status, content_type, body, method == "HEAD")
                        }
                        Err(status) => (status, "text/plain", b"bad request".to_vec(), false),
                    };
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    if !head {
                        let _ = stream.write_all(&body).await;
                    }
                });
            }
        });

        Ok(Self { addr, handle })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

impl Drop for CorpusServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

// One HTTP/1.x request per connection. Bound header and body sizes and consume
// all Content-Length bytes before producing any response.
async fn read_request(
    stream: &mut tokio::net::TcpStream,
) -> Result<(String, String), &'static str> {
    const BAD_REQUEST: &str = "400 Bad Request";
    const MAX_HEADERS: u64 = 64 * 1024;
    const MAX_BODY: u64 = 16 * 1024 * 1024;
    let mut reader = BufReader::new(stream);
    let mut headers = Vec::new();
    {
        let mut limited = (&mut reader).take(MAX_HEADERS);
        loop {
            let start = headers.len();
            let read = limited
                .read_until(b'\n', &mut headers)
                .await
                .map_err(|_| BAD_REQUEST)?;
            if read == 0 || !headers.ends_with(b"\r\n") {
                return Err(BAD_REQUEST);
            }
            if &headers[start..] == b"\r\n" {
                break;
            }
        }
    }
    let text = std::str::from_utf8(&headers).map_err(|_| BAD_REQUEST)?;
    let mut lines = text.split("\r\n");
    let parts: Vec<_> = lines
        .next()
        .ok_or(BAD_REQUEST)?
        .split_whitespace()
        .collect();
    let [method, path, "HTTP/1.0" | "HTTP/1.1"] = parts.as_slice() else {
        return Err(BAD_REQUEST);
    };
    if !path.starts_with('/') {
        return Err(BAD_REQUEST);
    }
    let mut content_length = None;
    for line in lines.take_while(|line| !line.is_empty()) {
        let (key, value) = line.split_once(':').ok_or(BAD_REQUEST)?;
        if key.eq_ignore_ascii_case("content-length") {
            let length = value.trim().parse::<u64>().map_err(|_| BAD_REQUEST)?;
            if content_length.replace(length).is_some() {
                return Err(BAD_REQUEST);
            }
        }
        if key.eq_ignore_ascii_case("transfer-encoding") {
            return Err(BAD_REQUEST);
        }
    }
    let length = content_length.unwrap_or(0);
    if length > MAX_BODY {
        return Err("413 Payload Too Large");
    }
    let read = tokio::io::copy(&mut reader.take(length), &mut tokio::io::sink())
        .await
        .map_err(|_| BAD_REQUEST)?;
    if read != length {
        return Err(BAD_REQUEST);
    }
    Ok((method.to_string(), path.to_string()))
}

fn serve_path(root: &Path, path: &str) -> (&'static str, &'static str, Vec<u8>) {
    if path == "/favicon.ico" {
        return ("204 No Content", "image/x-icon", Vec::new());
    }
    if path == "/api/fail-500" {
        return (
            "500 Internal Server Error",
            "application/json",
            b"{\"error\":\"simulated failure\"}".to_vec(),
        );
    }
    if path == "/api/account" || path == "/api/login" {
        return ("200 OK", "application/json", b"{\"ok\":true}".to_vec());
    }

    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "manifest.json" } else { rel };
    if rel.contains("..") {
        return ("400 Bad Request", "text/plain", b"bad path".to_vec());
    }

    let full = root.join(rel);
    match std::fs::read(&full) {
        Ok(bytes) => ("200 OK", mime_type(&full), bytes),
        Err(_) => ("404 Not Found", "text/plain", b"not found".to_vec()),
    }
}

fn mime_type(path: &Path) -> &'static str {
    let extension = path
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match extension.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "js" | "mjs" => "application/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corpus_assets_have_browser_appropriate_mime_types() {
        for (name, expected) in [
            ("page.html", "text/html; charset=utf-8"),
            ("manifest.json", "application/json; charset=utf-8"),
            ("bundle.js", "application/javascript; charset=utf-8"),
            ("module.MJS", "application/javascript; charset=utf-8"),
            ("style.css", "text/css; charset=utf-8"),
            ("icon.svg", "image/svg+xml"),
            ("photo.png", "image/png"),
            ("readme.txt", "text/plain; charset=utf-8"),
        ] {
            assert_eq!(mime_type(Path::new(name)), expected);
        }
    }
}
