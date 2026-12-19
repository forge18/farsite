//! Lightweight local HTTP server for serving `fixtures/corpus/` in tests and benchmarks.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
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
                    let mut buf = [0u8; 4096];
                    let Ok(n) = stream.read(&mut buf).await else {
                        return;
                    };
                    if n == 0 {
                        return;
                    }
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/");
                    let clean_path = path.split('?').next().unwrap_or("/");

                    let (status, content_type, body) = serve_path(&root, clean_path);
                    let header = format!(
                        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(&body).await;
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
        return (
            "200 OK",
            "application/json",
            b"{\"ok\":true}".to_vec(),
        );
    }

    let rel = path.trim_start_matches('/');
    let rel = if rel.is_empty() { "manifest.json" } else { rel };
    if rel.contains("..") {
        return ("400 Bad Request", "text/plain", b"bad path".to_vec());
    }

    let full = root.join(rel);
    match std::fs::read(&full) {
        Ok(bytes) => {
            let ct = if rel.ends_with(".json") {
                "application/json; charset=utf-8"
            } else {
                "text/html; charset=utf-8"
            };
            ("200 OK", ct, bytes)
        }
        Err(_) => ("404 Not Found", "text/plain", b"not found".to_vec()),
    }
}
