//! Engine-agnostic, dev-only Rust SDK binding for `farsite-game`.
//!
//! Runs a tiny localhost JSON-RPC server (`sdk://127.0.0.1:<port>`) with zero graphics or
//! async runtime dependencies; compile behind `#[cfg(debug_assertions)]` so release builds
//! pay zero cost.

use farsite_game_proto::{
    AudioSnapshot, CameraState, CapabilitySet, CapabilitySource, ClockOp, ClockState,
    DebugDrawMode, InputEvent, LogEntry, LogLevel, PerfMetrics, PluginFramePayload,
    PluginRpcError, PluginRpcRequest, PluginRpcResponse, UiActionOp, UiNode, WorldEntity,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

const MAX_LINE_BYTES: u64 = 4 * 1024 * 1024;

pub type InvokeCallback = Arc<dyn Fn(&str, &str, &[Value]) -> Value + Send + Sync>;
pub type RaycastCallback = Arc<dyn Fn(f32, f32) -> Value + Send + Sync>;
pub type CaptureFrameCallback = Arc<dyn Fn() -> Option<PluginFramePayload> + Send + Sync>;
pub type SendInputCallback = Arc<dyn Fn(&InputEvent) + Send + Sync>;
pub type AudioCaptureCallback = Arc<dyn Fn(u64) -> Option<Value> + Send + Sync>;
pub type AudioMuteCallback = Arc<dyn Fn(bool) + Send + Sync>;
pub type SetDebugDrawCallback = Arc<dyn Fn(DebugDrawMode) + Send + Sync>;
pub type CaptureBuffersCallback = Arc<dyn Fn(&[String]) -> Value + Send + Sync>;

/// Shared dev-only state exposed by a custom Rust game to `farsite-game`.
#[derive(Clone)]
pub struct SdkWorldState {
    pub title: String,
    pub scene: String,
    pub clock: ClockState,
    pub camera: Option<CameraState>,
    pub entities: Vec<WorldEntity>,
    pub ui: Vec<UiNode>,
    pub perf: PerfMetrics,
    pub audio: Option<AudioSnapshot>,
    pub logs: Vec<LogEntry>,
    pub ui_actions: Vec<(u64, UiActionOp)>,
    pub language: String,
    pub framework: Option<String>,
    pub ui_middleware: Option<String>,
    pub hints: BTreeMap<String, String>,
    pub on_invoke: Option<InvokeCallback>,
    pub on_raycast: Option<RaycastCallback>,
    pub on_capture_frame: Option<CaptureFrameCallback>,
    pub on_send_input: Option<SendInputCallback>,
    pub on_audio_capture: Option<AudioCaptureCallback>,
    pub on_audio_mute: Option<AudioMuteCallback>,
    pub on_set_debug_draw: Option<SetDebugDrawCallback>,
    pub on_capture_buffers: Option<CaptureBuffersCallback>,
}

impl std::fmt::Debug for SdkWorldState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SdkWorldState")
            .field("title", &self.title)
            .field("scene", &self.scene)
            .field("clock", &self.clock)
            .field("entities", &self.entities.len())
            .field("ui", &self.ui.len())
            .finish()
    }
}

impl SdkWorldState {
    pub fn new(title: impl Into<String>, scene: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            scene: scene.into(),
            clock: ClockState {
                tick: 1,
                ..ClockState::default()
            },
            camera: None,
            entities: Vec::new(),
            ui: Vec::new(),
            perf: PerfMetrics::default(),
            audio: None,
            logs: Vec::new(),
            ui_actions: Vec::new(),
            language: "rust".into(),
            framework: None,
            ui_middleware: None,
            hints: BTreeMap::new(),
            on_invoke: None,
            on_raycast: None,
            on_capture_frame: None,
            on_send_input: None,
            on_audio_capture: None,
            on_audio_mute: None,
            on_set_debug_draw: None,
            on_capture_buffers: None,
        }
    }

    pub fn set_metadata(
        &mut self,
        language: Option<&str>,
        framework: Option<&str>,
        ui: Option<&str>,
    ) {
        if let Some(l) = language {
            self.language = l.to_string();
        }
        if let Some(f) = framework {
            self.framework = Some(f.to_string());
        }
        if let Some(u) = ui {
            self.ui_middleware = Some(u.to_string());
        }
    }

    pub fn set_hint(&mut self, capability: impl Into<String>, hint: impl Into<String>) {
        self.hints.insert(capability.into(), hint.into());
    }

    pub fn effective_dt(&self, raw_dt: f64) -> f64 {
        if self.clock.paused {
            0.0
        } else {
            raw_dt * (self.clock.time_scale as f64)
        }
    }

    pub fn push_log(&mut self, level: LogLevel, message: impl Into<String>) {
        let seq = (self.logs.len() as u64) + 1;
        self.logs.push(LogEntry {
            seq,
            timestamp_ms: 0,
            level,
            source: "sdk".into(),
            message: message.into(),
            stack: None,
        });
    }
}

/// Localhost JSON-RPC dev SDK server feeding directly into `farsite-game`'s `SdkAdapter`.
pub struct SdkServer {
    addr: SocketAddr,
    endpoint: String,
    state: Arc<Mutex<SdkWorldState>>,
    stop: Arc<AtomicBool>,
    clients: Arc<Mutex<Vec<TcpStream>>>,
    accept_thread: Option<thread::JoinHandle<()>>,
}

impl SdkServer {
    /// Start listening on `bind_addr` (e.g. `"127.0.0.1:9911"` or `"127.0.0.1:0"`).
    pub fn start(bind_addr: &str, initial: SdkWorldState) -> std::io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(initial));
        let stop = Arc::new(AtomicBool::new(false));
        let clients: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
        let bg = Arc::clone(&state);
        let bg_stop = Arc::clone(&stop);
        let bg_clients = Arc::clone(&clients);
        let accept_thread = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if bg_stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(cloned) = stream.try_clone() {
                    let mut list = bg_clients.lock().unwrap_or_else(|e| e.into_inner());
                    list.push(cloned);
                }
                let s = Arc::clone(&bg);
                let st_stop = Arc::clone(&bg_stop);
                let st_clients = Arc::clone(&bg_clients);
                thread::spawn(move || handle_client(stream, s, st_stop, st_clients));
            }
        });
        Ok(Self {
            addr,
            endpoint: format!("sdk://{addr}"),
            state,
            stop,
            clients,
            accept_thread: Some(accept_thread),
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn state(&self) -> Arc<Mutex<SdkWorldState>> {
        Arc::clone(&self.state)
    }
}

impl Drop for SdkServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // Unblock `listener.incoming()` cleanly on shutdown (map unspecified bind addrs to loopback).
        let wake_ip = match self.addr.ip() {
            IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
            other => other,
        };
        let _ = TcpStream::connect(SocketAddr::new(wake_ip, self.addr.port()));
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
        let active: Vec<TcpStream> = {
            let mut list = self.clients.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *list)
        };
        for c in active {
            let _ = c.shutdown(Shutdown::Both);
        }
    }
}

fn handle_client(
    stream: TcpStream,
    state: Arc<Mutex<SdkWorldState>>,
    stop: Arc<AtomicBool>,
    clients: Arc<Mutex<Vec<TcpStream>>>,
) {
    let peer = stream.peer_addr().ok();
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut buf = Vec::with_capacity(4096);
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        buf.clear();
        let read_res = reader
            .by_ref()
            .take(MAX_LINE_BYTES + 1)
            .read_until(b'\n', &mut buf);
        match read_res {
            Ok(0) | Err(_) => break,
            Ok(n) if n as u64 > MAX_LINE_BYTES => break,
            Ok(_) => {}
        }
        let line = String::from_utf8_lossy(&buf);
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let (resp, snapshot_log_count) = match serde_json::from_str::<PluginRpcRequest>(trimmed) {
            Ok(req) => dispatch_rpc(&req, &state),
            Err(e) => (
                PluginRpcResponse {
                    id: 0,
                    result: None,
                    error: Some(PluginRpcError {
                        code: -32700,
                        message: e.to_string(),
                    }),
                },
                0,
            ),
        };
        let encoded = serde_json::to_string(&resp).unwrap_or_else(|_| {
            format!(
                r#"{{"id":{},"error":{{"code":-32000,"message":"response serialization failed"}}}}"#,
                resp.id
            )
        });
        if writeln!(writer, "{encoded}").is_err() || writer.flush().is_err() {
            break;
        }
        if snapshot_log_count > 0 {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            let drain_n = snapshot_log_count.min(st.logs.len());
            st.logs.drain(..drain_n);
        }
    }
    if let Some(p) = peer {
        let mut list = clients.lock().unwrap_or_else(|e| e.into_inner());
        list.retain(|s| s.peer_addr().ok() != Some(p));
    }
}

fn dispatch_rpc(
    req: &PluginRpcRequest,
    state: &Arc<Mutex<SdkWorldState>>,
) -> (PluginRpcResponse, usize) {
    let mut snapshot_log_count = 0usize;
    let result: Result<Value, String> = match req.method.as_str() {
        "invoke" => {
            let target = req.params["target"].as_str().unwrap_or("");
            let method = req.params["method"].as_str().unwrap_or("");
            let args = req.params["args"].as_array().cloned().unwrap_or_default();
            let cb = {
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.on_invoke.clone()
            };
            if let Some(cb) = cb {
                Ok(cb(target, method, &args))
            } else {
                Ok(json!({ "invoked": method, "target": target, "args": args }))
            }
        }
        "raycast" => {
            let x = req.params["x"].as_f64().unwrap_or(0.0) as f32;
            let y = req.params["y"].as_f64().unwrap_or(0.0) as f32;
            let cb = {
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.on_raycast.clone()
            };
            if let Some(cb) = cb {
                Ok(cb(x, y))
            } else {
                Ok(json!([]))
            }
        }
        "capture_frame" => {
            let cb = {
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.on_capture_frame.clone()
            };
            if let Some(cb) = cb
                && let Some(payload) = cb()
            {
                Ok(serde_json::to_value(&payload).unwrap_or(Value::Null))
            } else {
                Err("no capture_frame callback registered".into())
            }
        }
        "send_input" => {
            let cb = {
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.on_send_input.clone()
            };
            if let Some(cb) = cb {
                match serde_json::from_value::<InputEvent>(req.params["event"].clone()) {
                    Ok(ev) => {
                        cb(&ev);
                        Ok(json!({ "ok": true }))
                    }
                    Err(e) => Err(format!("invalid send_input event: {e}")),
                }
            } else {
                Err("no send_input callback registered".into())
            }
        }
        "audio_capture" => {
            let cb = {
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.on_audio_capture.clone()
            };
            let duration_ms = req.params["duration_ms"].as_u64().unwrap_or(500);
            if let Some(cb) = cb
                && let Some(val) = cb(duration_ms)
            {
                Ok(val)
            } else {
                Err("method not found".into())
            }
        }
        "set_debug_draw" => {
            let cb = {
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.on_set_debug_draw.clone()
            };
            if let Some(cb) = cb {
                let mode: DebugDrawMode = serde_json::from_value(req.params["mode"].clone())
                    .unwrap_or(DebugDrawMode::Normal);
                cb(mode);
                Ok(json!({ "ok": true }))
            } else {
                Err("method not found".into())
            }
        }
        "capture_buffers" => {
            let cb = {
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                st.on_capture_buffers.clone()
            };
            if let Some(cb) = cb {
                let kinds: Vec<String> = req.params["kinds"]
                    .as_array()
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(cb(&kinds))
            } else {
                Err("method not found".into())
            }
        }
        _ => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            match req.method.as_str() {
                "handshake" => {
                    let mut hs = json!({
                        "title": st.title,
                        "pid": std::process::id(),
                        "language": st.language,
                        "capabilities": CapabilitySet {
                            lifecycle: CapabilitySource::Sdk,
                            scene: CapabilitySource::Sdk,
                            ui: CapabilitySource::Sdk,
                            input: if st.on_send_input.is_some() {
                                CapabilitySource::Sdk
                            } else {
                                CapabilitySource::CoreDefault
                            },
                            renderer: if st.on_capture_frame.is_some() {
                                CapabilitySource::Sdk
                            } else {
                                CapabilitySource::CoreDefault
                            },
                            clock: CapabilitySource::Sdk,
                            telemetry: CapabilitySource::Sdk,
                            deep_buffers: st.on_capture_buffers.is_some(),
                            invoke: true,
                            single_step: true,
                        }
                    });
                    if let Some(ref f) = st.framework {
                        hs["framework"] = json!(f);
                    }
                    if let Some(ref u) = st.ui_middleware {
                        hs["ui"] = json!(u);
                    }
                    if !st.hints.is_empty() {
                        hs["hints"] = json!(st.hints);
                    }
                    Ok(hs)
                }
                "snapshot" => {
                    snapshot_log_count = st.logs.len();
                    let mut obj = json!({
                        "scene": st.scene,
                        "clock": st.clock,
                        "entities": st.entities,
                        "ui": st.ui,
                        "perf": st.perf,
                        "logs": st.logs,
                    });
                    if let Some(ref cam) = st.camera {
                        obj["camera"] = serde_json::to_value(cam).unwrap_or(Value::Null);
                    }
                    if let Some(ref audio) = st.audio {
                        obj["audio"] = serde_json::to_value(audio).unwrap_or(Value::Null);
                    }
                    Ok(obj)
                }
                "audio_set_muted" => {
                    let muted = req.params["muted"].as_bool().unwrap_or(false);
                    let mute_cb = st.on_audio_mute.clone();
                    if let Some(ref mut a) = st.audio {
                        a.muted = muted;
                        if muted {
                            a.silent = true;
                        }
                    } else {
                        st.audio = Some(AudioSnapshot {
                            muted,
                            silent: muted,
                            source: Some("sdk".into()),
                            ..AudioSnapshot::default()
                        });
                    }
                    drop(st);
                    if let Some(cb) = mute_cb {
                        cb(muted);
                    }
                    Ok(json!({ "muted": muted }))
                }
                "get_props" => {
                    let id = req.params["id"].as_u64().unwrap_or(0);
                    st.entities
                        .iter()
                        .find(|e| e.id == id)
                        .map(|e| serde_json::to_value(&e.properties).unwrap_or(Value::Null))
                        .ok_or_else(|| format!("entity {id} not found"))
                }
                "set_prop" => {
                    let id = req.params["id"].as_u64().unwrap_or(0);
                    let key = req.params["key"].as_str().unwrap_or("").to_string();
                    let val = req.params["value"].clone();
                    if let Some(e) = st.entities.iter_mut().find(|e| e.id == id) {
                        e.properties.insert(key, val);
                        Ok(json!({ "ok": true }))
                    } else {
                        Err(format!("entity {id} not found"))
                    }
                }
                "ui_action" => {
                    let id = req.params["id"].as_u64().unwrap_or(0);
                    match serde_json::from_value::<UiActionOp>(req.params["op"].clone()) {
                        Ok(op) => {
                            if let UiActionOp::SetValue { ref value } = op
                                && let Some(u) = st.ui.iter_mut().find(|u| u.id == id)
                            {
                                u.value = Some(value.clone());
                            }
                            st.ui_actions.push((id, op));
                            Ok(json!({ "ok": true }))
                        }
                        Err(e) => Err(format!("invalid ui_action op: {e}")),
                    }
                }
                "clock_op" => {
                    if let Ok(op) = serde_json::from_value::<ClockOp>(req.params["op"].clone()) {
                        match op {
                            ClockOp::Pause => st.clock.paused = true,
                            ClockOp::Resume => st.clock.paused = false,
                            ClockOp::Step { frames } => {
                                st.clock.tick = st.clock.tick.saturating_add(u64::from(frames));
                                st.clock.sim_time_secs += f64::from(frames) / 60.0;
                            }
                            ClockOp::TimeScale { scale } => {
                                if scale.is_finite() {
                                    st.clock.time_scale = scale;
                                }
                            }
                            ClockOp::Status => {}
                        }
                    }
                    Ok(serde_json::to_value(&st.clock).unwrap_or(Value::Null))
                }
                other => Err(format!("unknown SDK method '{other}'")),
            }
        }
    };

    let code = if req.method.is_empty()
        || !matches!(
            req.method.as_str(),
            "handshake"
                | "snapshot"
                | "audio_set_muted"
                | "get_props"
                | "set_prop"
                | "ui_action"
                | "clock_op"
                | "invoke"
                | "raycast"
                | "capture_frame"
                | "send_input"
                | "audio_capture"
                | "set_debug_draw"
                | "capture_buffers"
        )
        || result.as_ref().is_err_and(|m| m == "method not found")
    {
        -32601
    } else {
        -32000
    };
    let resp = match result {
        Ok(val) => PluginRpcResponse {
            id: req.id,
            result: Some(val),
            error: None,
        },
        Err(msg) => PluginRpcResponse {
            id: req.id,
            result: None,
            error: Some(PluginRpcError { code, message: msg }),
        },
    };
    (resp, snapshot_log_count)
}
