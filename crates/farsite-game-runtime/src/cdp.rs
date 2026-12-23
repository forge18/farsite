//! Minimal, loopback-only Chrome DevTools Protocol (CDP) client over `tokio-tungstenite`.

use farsite_game_adapter::LogRingBuffer;
use farsite_game_proto::{InputEvent, LogEntry, LogLevel, UiActionOp};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

const CDP_IO_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_CDP_HTTP_BYTES: usize = 2 * 1024 * 1024;
const MAX_CDP_WS_FRAME_BYTES: usize = 16 * 1024 * 1024;
const MAX_LOG_CHARS: usize = 4096;

/// Validated loopback CDP target (`ws://` direct debugger URL or `http://` `/json` discovery base).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CdpTargetUrl {
    WebSocket(String),
    HttpDiscovery { host: String, port: u16 },
}

/// Strictly validate that a CDP URL points only to loopback (`127.0.0.1`, `localhost`, or `::1`).
pub fn parse_loopback_cdp_target(raw: &str) -> Result<CdpTargetUrl, String> {
    let trimmed = raw.trim();
    if trimmed.contains('@') || trimmed.contains('\r') || trimmed.contains('\n') {
        return Err("CDP URL must not contain credentials or control characters".into());
    }
    let (is_ws, rest) = if let Some(r) = trimmed.strip_prefix("ws://") {
        (true, r)
    } else if let Some(r) = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("cdp://"))
    {
        (false, r)
    } else {
        return Err(format!(
            "CDP endpoint must use ws://, http://, or cdp:// scheme, got '{trimmed}'"
        ));
    };

    let authority = rest.split('/').next().unwrap_or("");
    let (host, port_str) = if let Some(after) = authority.strip_prefix('[') {
        let (h, tail) = after
            .split_once(']')
            .ok_or_else(|| format!("unterminated IPv6 host in '{trimmed}'"))?;
        let p = tail
            .strip_prefix(':')
            .ok_or_else(|| format!("missing port in '{trimmed}'"))?;
        (h, p)
    } else {
        authority
            .rsplit_once(':')
            .ok_or_else(|| format!("CDP endpoint requires host:port, got '{trimmed}'"))?
    };

    let host_lc = host.to_ascii_lowercase();
    if !matches!(host_lc.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return Err(format!(
            "refusing non-loopback CDP host '{host}'; only 127.0.0.1, ::1, or localhost is permitted"
        ));
    }
    let port = port_str
        .parse::<u16>()
        .ok()
        .filter(|&p| p > 0)
        .ok_or_else(|| format!("invalid CDP port '{port_str}'"))?;

    if is_ws {
        Ok(CdpTargetUrl::WebSocket(trimmed.to_string()))
    } else {
        Ok(CdpTargetUrl::HttpDiscovery {
            host: host_lc,
            port,
        })
    }
}

/// Strictly validate that an `http://` or `https://` web-game launch URL targets loopback
/// (`127.0.0.1`, `localhost`, or `::1`) without embedded credentials or control characters.
pub fn validate_loopback_http_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.contains('@')
        || trimmed.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("launch URL must not contain credentials, whitespace, or control characters".into());
    }
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .ok_or_else(|| format!("launch URL must use http:// or https://, got '{trimmed}'"))?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let (host, port_opt) = if let Some(after) = authority.strip_prefix('[') {
        let (h, tail) = after
            .split_once(']')
            .ok_or_else(|| format!("unterminated IPv6 host in '{trimmed}'"))?;
        let port = if tail.is_empty() {
            None
        } else {
            Some(
                tail.strip_prefix(':')
                    .ok_or_else(|| format!("invalid IPv6 authority in '{trimmed}'"))?,
            )
        };
        (h, port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        (h, Some(p))
    } else {
        (authority, None)
    };
    let host_lc = host.to_ascii_lowercase();
    if !matches!(host_lc.as_str(), "127.0.0.1" | "localhost" | "::1") {
        return Err(format!(
            "refusing non-loopback launch URL host '{host}'; only 127.0.0.1, ::1, or localhost is permitted (set FARSITE_ALLOW_REMOTE_GAME_URL=1 to override)"
        ));
    }
    if let Some(p) = port_opt {
        let parsed = p
            .parse::<u16>()
            .ok()
            .filter(|&n| n > 0)
            .ok_or_else(|| format!("invalid port '{p}' in launch URL"))?;
        let _ = parsed;
    }
    Ok(trimmed.to_string())
}

/// Discover a page target's `webSocketDebuggerUrl` from `http://<host>:<port>/json`.
pub async fn discover_cdp_ws_url(host: &str, port: u16) -> Result<String, String> {
    let addr = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let raw = tokio::time::timeout(CDP_IO_TIMEOUT, http_get_json(&addr, "/json"))
        .await
        .map_err(|_| format!("CDP /json discovery on {addr} timed out"))??;
    let list: Value =
        serde_json::from_slice(&raw).map_err(|e| format!("invalid CDP /json payload: {e}"))?;
    let targets = list
        .as_array()
        .ok_or_else(|| "CDP /json did not return an array".to_string())?;
    let ws = targets
        .iter()
        .find(|t| {
            t.get("type").and_then(Value::as_str) == Some("page")
                && t.get("url").and_then(Value::as_str) != Some("about:blank")
        })
        .or_else(|| {
            targets
                .iter()
                .find(|t| t.get("type").and_then(Value::as_str) == Some("page"))
        })
        .or_else(|| targets.first())
        .and_then(|t| t.get("webSocketDebuggerUrl").and_then(Value::as_str))
        .ok_or_else(|| format!("no debuggable page found at http://{addr}/json"))?;
    match parse_loopback_cdp_target(ws)? {
        CdpTargetUrl::WebSocket(valid) => Ok(valid),
        _ => Err(format!("discovered non-WebSocket CDP URL '{ws}'")),
    }
}

async fn http_get_json(addr: &str, path: &str) -> Result<Vec<u8>, String> {
    let mut stream = TcpStream::connect(addr)
        .await
        .map_err(|e| format!("connect CDP {addr}: {e}"))?;
    let req = format!("GET {path} HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| format!("write CDP /json request: {e}"))?;
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let mut header_end: Option<usize> = None;
    let mut content_len: Option<usize> = None;
    loop {
        let n = stream
            .read(&mut tmp)
            .await
            .map_err(|e| format!("read CDP /json response: {e}"))?;
        if n == 0 {
            break;
        }
        if buf.len().saturating_add(n) > MAX_CDP_HTTP_BYTES {
            return Err("CDP /json response exceeded 2 MiB limit".into());
        }
        buf.extend_from_slice(&tmp[..n]);
        if header_end.is_none()
            && let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n")
        {
            header_end = Some(pos);
            if let Ok(hdr) = std::str::from_utf8(&buf[..pos]) {
                content_len = hdr.lines().skip(1).find_map(|line| {
                    let (k, v) = line.split_once(':')?;
                    k.trim()
                        .eq_ignore_ascii_case("content-length")
                        .then(|| v.trim().parse::<usize>().ok())
                        .flatten()
                });
            }
        }
        if let (Some(pos), Some(len)) = (header_end, content_len)
            && buf.len() >= pos + 4 + len
        {
            return Ok(buf[pos + 4..pos + 4 + len].to_vec());
        }
    }
    let split = header_end
        .or_else(|| buf.windows(4).position(|w| w == b"\r\n\r\n"))
        .ok_or_else(|| "malformed HTTP response from CDP /json".to_string())?;
    Ok(buf[split + 4..].to_vec())
}

type PendingMap = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>;

/// Active WebSocket CDP session with async request/response correlation and console log capture.
pub struct CdpSession {
    endpoint: String,
    tx: mpsc::UnboundedSender<String>,
    pending: PendingMap,
    logs: Arc<Mutex<LogRingBuffer>>,
    next_id: AtomicU64,
    io_task: JoinHandle<()>,
}

impl CdpSession {
    pub async fn connect(ws_url: &str) -> Result<Self, String> {
        let valid_url = match parse_loopback_cdp_target(ws_url)? {
            CdpTargetUrl::WebSocket(u) if u.contains("/devtools/browser/") => {
                // Chromium stderr prints the browser-level WebSocket (`/devtools/browser/<id>`),
                // which does not expose `Runtime.evaluate` or `Page.captureScreenshot`. Resolve
                // the page-level WebSocket (`/devtools/page/<id>`) from `/json`.
                let http_base = u
                    .replacen("ws://", "http://", 1)
                    .split("/devtools/")
                    .next()
                    .unwrap_or("")
                    .to_string();
                let CdpTargetUrl::HttpDiscovery { host, port } =
                    parse_loopback_cdp_target(&http_base)?
                else {
                    return Err(format!("invalid browser CDP URL '{u}'"));
                };
                discover_page_with_retry(&host, port).await?
            }
            CdpTargetUrl::WebSocket(u) => u,
            CdpTargetUrl::HttpDiscovery { host, port } => discover_cdp_ws_url(&host, port).await?,
        };
        let mut cfg = WebSocketConfig::default();
        cfg.max_message_size = Some(MAX_CDP_WS_FRAME_BYTES);
        cfg.max_frame_size = Some(MAX_CDP_WS_FRAME_BYTES);
        let (ws_stream, _) = tokio::time::timeout(
            CDP_IO_TIMEOUT,
            tokio_tungstenite::connect_async_with_config(&valid_url, Some(cfg), false),
        )
        .await
        .map_err(|_| format!("CDP connect to {valid_url} timed out"))?
        .map_err(|e| format!("CDP WebSocket connect failed ({valid_url}): {e}"))?;

        let (mut sink, mut stream) = ws_stream.split();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let logs = Arc::new(Mutex::new(LogRingBuffer::default()));

        let pending_c = Arc::clone(&pending);
        let logs_c = Arc::clone(&logs);
        let io_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(outbound) = rx.recv() => {
                        if sink.send(Message::Text(outbound.into())).await.is_err() {
                            break;
                        }
                    }
                    incoming = stream.next() => {
                        match incoming {
                            Some(Ok(Message::Text(txt))) => {
                                handle_cdp_message(&txt, &pending_c, &logs_c);
                            }
                            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                            _ => {}
                        }
                    }
                }
            }
            if let Ok(mut map) = pending_c.lock() {
                for (_, sender) in map.drain() {
                    let _ = sender.send(Err("CDP WebSocket closed".into()));
                }
            }
        });

        let session = Self {
            endpoint: valid_url,
            tx,
            pending,
            logs,
            next_id: AtomicU64::new(1),
            io_task,
        };
        let _ = session.send("Runtime.enable", json!({})).await;
        let _ = session.send("Performance.enable", json!({})).await;
        let _ = session.send("Page.bringToFront", json!({})).await;
        let _ = session
            .send(
                "Emulation.setFocusEmulationEnabled",
                json!({ "enabled": true }),
            )
            .await;
        Ok(session)
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub async fn send(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (resp_tx, resp_rx) = oneshot::channel();
        if let Ok(mut map) = self.pending.lock() {
            map.insert(id, resp_tx);
        }
        let payload = serde_json::to_string(&json!({
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| format!("encode CDP command: {e}"))?;
        self.tx
            .send(payload)
            .map_err(|_| "CDP transport closed".to_string())?;
        tokio::time::timeout(CDP_IO_TIMEOUT, resp_rx)
            .await
            .map_err(|_| format!("CDP '{method}' timed out"))?
            .map_err(|_| format!("CDP '{method}' cancelled"))?
    }

    pub async fn evaluate_json(&self, expression: &str) -> Result<Value, String> {
        let res = self
            .send(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "returnByValue": true,
                    "awaitPromise": false,
                }),
            )
            .await?;
        if let Some(ex) = res.get("exceptionDetails") {
            let txt = ex
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("JS evaluation exception");
            return Err(txt.to_string());
        }
        Ok(res
            .get("result")
            .and_then(|r| r.get("value"))
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub fn drain_logs(&self, since_seq: u64) -> Vec<LogEntry> {
        self.logs
            .lock()
            .map(|l| l.drain_since(since_seq))
            .unwrap_or_default()
    }

    pub fn close(self) {
        self.io_task.abort();
    }
}

async fn discover_page_with_retry(host: &str, port: u16) -> Result<String, String> {
    let deadline = tokio::time::Instant::now() + CDP_IO_TIMEOUT;
    let mut last_err = String::new();
    while tokio::time::Instant::now() < deadline {
        match discover_cdp_ws_url(host, port).await {
            Ok(ws) => return Ok(ws),
            Err(e) => {
                last_err = e;
                tokio::time::sleep(Duration::from_millis(30)).await;
            }
        }
    }
    Err(if last_err.is_empty() {
        format!("timed out discovering CDP page target on {host}:{port}")
    } else {
        last_err
    })
}

/// Build a JS snippet performing a DOM UI action on the `idx`-th visible interactive element.
pub fn build_dom_action_js(idx: u64, op: &UiActionOp) -> String {
    let body = match op {
        UiActionOp::Click => "el.click(); return true;".to_string(),
        UiActionOp::Focus => "el.focus(); return true;".to_string(),
        UiActionOp::SetValue { value } => {
            let v = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
            format!(
                "el.value = {v}; el.dispatchEvent(new Event('input', {{ bubbles: true }})); return true;"
            )
        }
    };
    format!(
        "(() => {{ const els = Array.from(document.querySelectorAll('button,a,input,select,textarea,[role=\"button\"]')).filter(e => {{ const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0; }}); const el = els[{idx}]; if (!el) return false; {body} }})()"
    )
}

/// Map a CLI key name (e.g. `"ArrowRight"`, `"right"`, `"d"`, `"space"`, `"Enter"`) to
/// Chromium CDP `Input.dispatchKeyEvent` fields `(key, code, windowsVirtualKeyCode)`.
pub fn cdp_key_spec(raw: &str) -> (String, String, u32) {
    let trimmed = raw.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "arrowright" | "right" => ("ArrowRight".into(), "ArrowRight".into(), 39),
        "arrowleft" | "left" => ("ArrowLeft".into(), "ArrowLeft".into(), 37),
        "arrowup" | "up" => ("ArrowUp".into(), "ArrowUp".into(), 38),
        "arrowdown" | "down" => ("ArrowDown".into(), "ArrowDown".into(), 40),
        "enter" | "return" => ("Enter".into(), "Enter".into(), 13),
        "space" | " " => (" ".into(), "Space".into(), 32),
        "escape" | "esc" => ("Escape".into(), "Escape".into(), 27),
        "tab" => ("Tab".into(), "Tab".into(), 9),
        "backspace" => ("Backspace".into(), "Backspace".into(), 8),
        "shift" => ("Shift".into(), "ShiftLeft".into(), 16),
        "control" | "ctrl" => ("Control".into(), "ControlLeft".into(), 17),
        "alt" => ("Alt".into(), "AltLeft".into(), 18),
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_alphabetic() => {
            let up = s.as_bytes()[0].to_ascii_uppercase();
            (trimmed.to_string(), format!("Key{}", up as char), u32::from(up))
        }
        s if s.len() == 1 && s.as_bytes()[0].is_ascii_digit() => {
            let d = s.as_bytes()[0];
            (trimmed.to_string(), format!("Digit{}", d as char), u32::from(d))
        }
        s if s.starts_with('f') && s.len() <= 3 => {
            if let Ok(n) = s[1..].parse::<u32>()
                && (1..=12).contains(&n)
            {
                let name = format!("F{n}");
                return (name.clone(), name, 111 + n);
            }
            (trimmed.to_string(), trimmed.to_string(), 0)
        }
        _ => (trimmed.to_string(), trimmed.to_string(), 0),
    }
}

/// Dispatch keyboard, text, or pointer input events over an active [`CdpSession`].
pub async fn dispatch_cdp_input(cdp: &CdpSession, event: &InputEvent) -> Result<(), String> {
    match event {
        InputEvent::KeyPress { key, duration_ms } => {
            let (k, code, vk) = cdp_key_spec(key);
            cdp.send(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyDown", "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }),
            )
            .await?;
            let hold_ms = duration_ms.unwrap_or(50).min(10_000);
            if hold_ms > 0 {
                tokio::time::sleep(Duration::from_millis(hold_ms)).await;
            }
            cdp.send(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }),
            )
            .await?;
        }
        InputEvent::KeyChord { keys, duration_ms } => {
            let specs: Vec<_> = keys.iter().map(|key| cdp_key_spec(key)).collect();
            for (k, code, vk) in &specs {
                cdp.send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyDown", "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }),
                )
                .await?;
            }
            let hold_ms = duration_ms.unwrap_or(50).min(10_000);
            if hold_ms > 0 {
                tokio::time::sleep(Duration::from_millis(hold_ms)).await;
            }
            for (k, code, vk) in specs.iter().rev() {
                cdp.send(
                    "Input.dispatchKeyEvent",
                    json!({ "type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }),
                )
                .await?;
            }
        }
        InputEvent::KeyDown { key } => {
            let (k, code, vk) = cdp_key_spec(key);
            cdp.send(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyDown", "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }),
            )
            .await?;
        }
        InputEvent::KeyUp { key } => {
            let (k, code, vk) = cdp_key_spec(key);
            cdp.send(
                "Input.dispatchKeyEvent",
                json!({ "type": "keyUp", "key": k, "code": code, "windowsVirtualKeyCode": vk, "nativeVirtualKeyCode": vk }),
            )
            .await?;
        }
        InputEvent::TextType { text } => {
            cdp.send("Input.insertText", json!({ "text": text })).await?;
        }
        InputEvent::MouseMove { x, y } => {
            cdp.send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseMoved", "x": x, "y": y }),
            )
            .await?;
        }
        InputEvent::MouseClick { x, y, button } => {
            let btn = match button.to_ascii_lowercase().as_str() {
                "right" => "right",
                "middle" => "middle",
                _ => "left",
            };
            cdp.send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mousePressed", "x": x, "y": y, "button": btn, "clickCount": 1 }),
            )
            .await?;
            cdp.send(
                "Input.dispatchMouseEvent",
                json!({ "type": "mouseReleased", "x": x, "y": y, "button": btn, "clickCount": 1 }),
            )
            .await?;
        }
        _ => {}
    }
    Ok(())
}

/// Extract the DevTools WebSocket URL from a Chromium/Electron stderr line.
pub fn parse_devtools_ws_line(line: &str) -> Option<String> {
    let idx = line.find("DevTools listening on ")?;
    Some(line[idx + "DevTools listening on ".len()..].trim().to_string())
}

/// Wait event-driven on a spawned Chromium/Electron stderr pipe for its DevTools URL.
pub async fn read_devtools_ws_url(stderr: tokio::process::ChildStderr) -> Result<String, String> {
    let mut lines = BufReader::new(stderr).lines();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(rem, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                if let Some(ws) = parse_devtools_ws_line(&line) {
                    return Ok(ws);
                }
            }
            Ok(Ok(None)) => break,
            _ => break,
        }
    }
    Err("Chromium exited or timed out before printing DevTools WebSocket URL".into())
}

/// Locate a local Chromium/Chrome binary (`FARSITE_CHROME_BIN` or standard OS install paths).
pub fn find_chromium_binary() -> Option<PathBuf> {
    if let Ok(env_bin) = std::env::var("FARSITE_CHROME_BIN")
        && !env_bin.trim().is_empty()
    {
        let p = PathBuf::from(env_bin);
        if p.is_file() {
            return Some(p);
        }
    }
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
        "/usr/bin/chromium",
        "/usr/bin/chromium-browser",
        "/usr/bin/google-chrome",
    ];
    candidates.iter().map(PathBuf::from).find(|p| p.is_file())
}

fn handle_cdp_message(
    raw: &str,
    pending: &PendingMap,
    logs: &Arc<Mutex<LogRingBuffer>>,
) {
    let Ok(val) = serde_json::from_str::<Value>(raw) else {
        return;
    };
    if let Some(id) = val.get("id").and_then(Value::as_u64) {
        if let Ok(mut map) = pending.lock()
            && let Some(sender) = map.remove(&id)
        {
            if let Some(err) = val.get("error") {
                let msg = err
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("CDP error")
                    .to_string();
                let _ = sender.send(Err(msg));
            } else {
                let _ = sender.send(Ok(val.get("result").cloned().unwrap_or(Value::Null)));
            }
        }
        return;
    }
    let Some(method) = val.get("method").and_then(Value::as_str) else {
        return;
    };
    let params = val.get("params").unwrap_or(&Value::Null);
    if method == "Runtime.consoleAPICalled" {
        let kind = params.get("type").and_then(Value::as_str).unwrap_or("log");
        let level = match kind {
            "error" | "assert" => LogLevel::Error,
            "warning" => LogLevel::Warn,
            "debug" => LogLevel::Debug,
            "trace" => LogLevel::Trace,
            _ => LogLevel::Info,
        };
        let text: String = params
            .get("args")
            .and_then(Value::as_array)
            .map(|args| {
                args.iter()
                    .filter_map(|a| {
                        a.get("value")
                            .map(|v| v.as_str().map(ToString::to_string).unwrap_or_else(|| v.to_string()))
                            .or_else(|| a.get("description").and_then(Value::as_str).map(ToString::to_string))
                    })
                    .collect::<Vec<_>>()
                    .join(" ")
            })
            .unwrap_or_default()
            .chars()
            .take(MAX_LOG_CHARS)
            .collect();
        if !text.is_empty()
            && let Ok(mut ring) = logs.lock()
        {
            ring.push(level, "cdp.console", text, None);
        }
    } else if method == "Runtime.exceptionThrown" {
        let ex = params.get("exceptionDetails").unwrap_or(&Value::Null);
        let desc = ex
            .get("exception")
            .and_then(|e| e.get("description"))
            .and_then(Value::as_str)
            .or_else(|| ex.get("text").and_then(Value::as_str))
            .unwrap_or("Uncaught JS exception");
        let clean: String = desc.chars().take(MAX_LOG_CHARS).collect();
        if let Ok(mut ring) = logs.lock() {
            ring.push(LogLevel::Error, "cdp.exception", clean, None);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_loopback_cdp_urls_and_rejects_remote_or_credentials() {
        assert!(matches!(
            parse_loopback_cdp_target("http://127.0.0.1:9222").unwrap(),
            CdpTargetUrl::HttpDiscovery { port: 9222, .. }
        ));
        assert!(matches!(
            parse_loopback_cdp_target("cdp://localhost:9222").unwrap(),
            CdpTargetUrl::HttpDiscovery { port: 9222, .. }
        ));
        assert!(matches!(
            parse_loopback_cdp_target("ws://127.0.0.1:9222/devtools/page/1").unwrap(),
            CdpTargetUrl::WebSocket(_)
        ));
        for bad in [
            "https://127.0.0.1:9222",
            "ws://10.0.0.5:9222/devtools/page/1",
            "http://evil.example:9222",
            "ws://user:pass@127.0.0.1:9222/x",
            "http://127.0.0.1:0",
        ] {
            assert!(parse_loopback_cdp_target(bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn validates_loopback_http_launch_urls_and_rejects_remote_or_metadata_hosts() {
        for ok in [
            "http://127.0.0.1:8080/play",
            "https://localhost/index.html?level=1",
            "http://[::1]:5173/",
        ] {
            assert_eq!(validate_loopback_http_url(ok).unwrap(), ok);
        }
        for bad in [
            "http://169.254.169.254/latest/meta-data/",
            "https://evil.example/game",
            "http://user:pass@127.0.0.1:8080/",
            "http://127.0.0.1:0/game",
            "http://127.0.0.1:8080/a b",
        ] {
            assert!(validate_loopback_http_url(bad).is_err(), "should reject {bad}");
        }
    }

    #[tokio::test]
    async fn discovers_loopback_ws_from_http_json_and_rejects_remote_ws() {
        let ok_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ok_port = ok_l.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = ok_l.accept().await {
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b).await;
                let body = format!(r#"[{{"type":"page","webSocketDebuggerUrl":"ws://127.0.0.1:{ok_port}/devtools/page/1"}}]"#);
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await;
            }
        });
        let ws = discover_cdp_ws_url("127.0.0.1", ok_port).await.unwrap();
        assert_eq!(ws, format!("ws://127.0.0.1:{ok_port}/devtools/page/1"));

        let bad_l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let bad_port = bad_l.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = bad_l.accept().await {
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b).await;
                let body = r#"[{"type":"page","webSocketDebuggerUrl":"ws://10.0.0.9:9222/devtools/page/1"}]"#;
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await;
            }
        });
        assert!(discover_cdp_ws_url("127.0.0.1", bad_port).await.is_err());
    }

    #[tokio::test]
    async fn discovers_cdp_json_over_http11_keepalive_without_waiting_for_eof() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let (hold_tx, hold_rx) = tokio::sync::oneshot::channel::<()>();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut b = [0u8; 1024];
                let _ = s.read(&mut b).await;
                let body = format!(r#"[{{"type":"page","url":"http://127.0.0.1:8000/","webSocketDebuggerUrl":"ws://127.0.0.1:{port}/devtools/page/9"}}]"#);
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}", body.len()).as_bytes()).await;
                let _ = hold_rx.await; // keep TCP socket open (HTTP/1.1 keep-alive)
            }
        });
        let ws = discover_cdp_ws_url("127.0.0.1", port).await.unwrap();
        assert_eq!(ws, format!("ws://127.0.0.1:{port}/devtools/page/9"));
        let _ = hold_tx.send(());
    }

    #[test]
    fn maps_cdp_keys_to_dom_code_and_virtual_keycode() {
        assert_eq!(cdp_key_spec("ArrowRight"), ("ArrowRight".into(), "ArrowRight".into(), 39));
        assert_eq!(cdp_key_spec("right"), ("ArrowRight".into(), "ArrowRight".into(), 39));
        assert_eq!(cdp_key_spec("d"), ("d".into(), "KeyD".into(), 68));
        assert_eq!(cdp_key_spec("space"), (" ".into(), "Space".into(), 32));
        assert_eq!(cdp_key_spec("Enter"), ("Enter".into(), "Enter".into(), 13));
    }

    #[test]
    fn captures_console_warnings_errors_and_uncaught_exceptions() {
        let pending: PendingMap = Arc::new(Mutex::new(HashMap::new()));
        let logs = Arc::new(Mutex::new(LogRingBuffer::default()));
        handle_cdp_message(
            r#"{"method":"Runtime.consoleAPICalled","params":{"type":"warning","args":[{"value":"low fps"}]}}"#,
            &pending,
            &logs,
        );
        handle_cdp_message(
            r#"{"method":"Runtime.exceptionThrown","params":{"exceptionDetails":{"text":"Uncaught","exception":{"description":"TypeError: sprite is null"}}}}"#,
            &pending,
            &logs,
        );
        let out = logs.lock().unwrap().drain_since(0);
        assert_eq!(out.len(), 2);
        assert_eq!((out[0].level, out[0].message.as_str()), (LogLevel::Warn, "low fps"));
        assert_eq!((out[1].level, out[1].source.as_str()), (LogLevel::Error, "cdp.exception"));
        assert!(out[1].message.contains("TypeError: sprite is null"));
    }
}
