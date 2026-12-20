//! Engine-agnostic, dev-only Rust SDK binding for `farsite-game`.
//!
//! Runs a tiny localhost JSON-RPC server (`sdk://127.0.0.1:<port>`) with zero graphics or
//! async runtime dependencies; compile behind `#[cfg(debug_assertions)]` so release builds
//! pay zero cost.

use farsite_game_proto::{
    CapabilitySet, CapabilitySource, ClockOp, ClockState, LogEntry, LogLevel, PerfMetrics,
    PluginRpcError, PluginRpcRequest, PluginRpcResponse, UiActionOp, UiNode, WorldEntity,
};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;

/// Shared dev-only state exposed by a custom Rust game to `farsite-game`.
#[derive(Debug, Clone)]
pub struct SdkWorldState {
    pub title: String,
    pub scene: String,
    pub clock: ClockState,
    pub entities: Vec<WorldEntity>,
    pub ui: Vec<UiNode>,
    pub perf: PerfMetrics,
    pub logs: Vec<LogEntry>,
    pub ui_actions: Vec<(u64, UiActionOp)>,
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
            entities: Vec::new(),
            ui: Vec::new(),
            perf: PerfMetrics::default(),
            logs: Vec::new(),
            ui_actions: Vec::new(),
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
    endpoint: String,
    state: Arc<Mutex<SdkWorldState>>,
}

impl SdkServer {
    /// Start listening on `bind_addr` (e.g. `"127.0.0.1:9911"` or `"127.0.0.1:0"`).
    pub fn start(bind_addr: &str, initial: SdkWorldState) -> std::io::Result<Self> {
        let listener = TcpListener::bind(bind_addr)?;
        let addr = listener.local_addr()?;
        let state = Arc::new(Mutex::new(initial));
        let bg = Arc::clone(&state);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let s = Arc::clone(&bg);
                thread::spawn(move || handle_client(stream, s));
            }
        });
        Ok(Self {
            endpoint: format!("sdk://{addr}"),
            state,
        })
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    pub fn state(&self) -> Arc<Mutex<SdkWorldState>> {
        Arc::clone(&self.state)
    }
}

fn handle_client(stream: TcpStream, state: Arc<Mutex<SdkWorldState>>) {
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let reader = BufReader::new(stream);
    for line in reader.lines().map_while(Result::ok) {
        if line.trim().is_empty() {
            continue;
        }
        let resp = match serde_json::from_str::<PluginRpcRequest>(&line) {
            Ok(req) => dispatch_rpc(&req, &state),
            Err(e) => PluginRpcResponse {
                id: 0,
                result: None,
                error: Some(PluginRpcError {
                    code: -32700,
                    message: e.to_string(),
                }),
            },
        };
        let encoded = serde_json::to_string(&resp).unwrap_or_default();
        if writeln!(writer, "{encoded}").is_err() || writer.flush().is_err() {
            break;
        }
    }
}

fn dispatch_rpc(req: &PluginRpcRequest, state: &Arc<Mutex<SdkWorldState>>) -> PluginRpcResponse {
    let mut st = state.lock().unwrap();
    let result = match req.method.as_str() {
        "handshake" => Ok(json!({
            "title": st.title,
            "pid": std::process::id(),
            "capabilities": CapabilitySet {
                lifecycle: CapabilitySource::Sdk,
                scene: CapabilitySource::Sdk,
                ui: CapabilitySource::Sdk,
                input: CapabilitySource::CoreDefault,
                renderer: CapabilitySource::CoreDefault,
                clock: CapabilitySource::Sdk,
                telemetry: CapabilitySource::Sdk,
                deep_buffers: false,
                invoke: true,
                single_step: true,
            }
        })),
        "snapshot" => {
            let drained_logs = std::mem::take(&mut st.logs);
            Ok(json!({
                "scene": st.scene,
                "clock": st.clock,
                "entities": st.entities,
                "ui": st.ui,
                "perf": st.perf,
                "logs": drained_logs,
            }))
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
            let op: UiActionOp = serde_json::from_value(req.params["op"].clone())
                .unwrap_or(UiActionOp::Click);
            if let UiActionOp::SetValue { ref value } = op
                && let Some(u) = st.ui.iter_mut().find(|u| u.id == id)
            {
                u.value = Some(value.clone());
            }
            st.ui_actions.push((id, op));
            Ok(json!({ "ok": true }))
        }
        "clock_op" => {
            if let Ok(op) = serde_json::from_value::<ClockOp>(req.params["op"].clone()) {
                match op {
                    ClockOp::Pause => st.clock.paused = true,
                    ClockOp::Resume => st.clock.paused = false,
                    ClockOp::Step { frames } => {
                        st.clock.tick += u64::from(frames);
                        st.clock.sim_time_secs += f64::from(frames) / 60.0;
                    }
                    ClockOp::TimeScale { scale } => st.clock.time_scale = scale,
                    ClockOp::Status => {}
                }
            }
            Ok(serde_json::to_value(&st.clock).unwrap_or(Value::Null))
        }
        "invoke" => Ok(json!({
            "invoked": req.params["method"],
            "target": req.params["target"],
            "args": req.params["args"],
        })),
        other => Err(format!("unknown SDK method '{other}'")),
    };

    match result {
        Ok(val) => PluginRpcResponse {
            id: req.id,
            result: Some(val),
            error: None,
        },
        Err(msg) => PluginRpcResponse {
            id: req.id,
            result: None,
            error: Some(PluginRpcError {
                code: -32000,
                message: msg,
            }),
        },
    }
}
