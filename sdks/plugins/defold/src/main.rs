use reqwest::{blocking::Client, redirect::Policy};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeMap,
    error::Error,
    io::{self, BufRead, IsTerminal, Read, Write},
    num::{NonZeroU16, NonZeroU32},
    time::Duration,
};

mod audio;
mod bridge;
mod capture;
mod launch;
mod telemetry;

type Result<T> = std::result::Result<T, Box<dyn Error>>;
const MAX_RESPONSE: u64 = 8 * 1024 * 1024;

#[derive(Deserialize)]
struct Info {
    service_api_version: u32,
    version: String,
    log_port: Option<String>,
}

#[derive(Deserialize)]
struct State {
    engine_instance_id: Option<String>,
    ready: bool,
    frame: Option<u32>,
}

#[derive(Deserialize)]
struct Node {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    children: Vec<Self>,
    #[serde(flatten)]
    properties: Map<String, Value>,
}

#[derive(Serialize)]
struct Entity {
    id: u64,
    parent_id: Option<u64>,
    name: String,
    kind: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    transform: Option<Value>,
    properties: Map<String, Value>,
}

fn escape_segment(segment: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut escaped = String::new();
    for byte in segment.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.~".contains(&byte) {
            escaped.push(char::from(byte));
        } else {
            escaped.push('%');
            escaped.push(char::from(HEX[usize::from(byte >> 4)]));
            escaped.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    escaped
}

fn entity_id(instance: &str, path: &str) -> u64 {
    let hash = instance
        .bytes()
        .chain([0])
        .chain(path.bytes())
        .fold(0xcbf29ce484222325_u64, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
        });
    hash.max(1)
}

fn world_transform(properties: &Map<String, Value>) -> Option<Value> {
    fn vector<T: DeserializeOwned>(value: Option<&Value>) -> Option<T> {
        T::deserialize(value?).ok()
    }
    let [x, y, z] = vector::<[f32; 3]>(properties.get("world_position"))?;
    let mut transform = json!({"position": {"x": x, "y": y, "z": z}});
    if let Some([x, y, z, w]) = vector::<[f32; 4]>(properties.get("world_rotation")) {
        transform["rotation"] = json!({"x": x, "y": y, "z": z, "w": w});
    }
    if let Some([x, y, z]) = vector::<[f32; 3]>(properties.get("world_scale")) {
        transform["scale"] = json!({"x": x, "y": y, "z": z});
    }
    Some(transform)
}

fn flatten(root: Node, instance: &str) -> Result<Vec<Entity>> {
    let mut entities = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    let mut pending = vec![(root, String::new(), None)];
    while let Some((node, parent_path, parent_id)) = pending.pop() {
        if node.id.is_empty() || node.kind.is_empty() {
            return Err("Defold scene node has an empty identifier or type".into());
        }
        let path = format!(
            "{parent_path}/{}:{}",
            escape_segment(&node.kind),
            escape_segment(&node.id)
        );
        let id = entity_id(instance, &path);
        if !ids.insert(id) {
            return Err(format!("Ambiguous Defold scene node: {path}").into());
        }
        pending.extend(
            node.children
                .into_iter()
                .rev()
                .map(|child| (child, path.clone(), Some(id))),
        );
        let name = node.id.trim_start_matches('/');
        let name = name.rsplit('/').next().filter(|name| !name.is_empty());
        let name = name.unwrap_or(&node.id).to_owned();
        let transform = world_transform(&node.properties);
        let mut properties = node.properties;
        properties.insert("id".into(), json!(node.id));
        properties.insert("type".into(), json!(node.kind));
        entities.push(Entity {
            id,
            parent_id,
            name,
            kind: node.kind,
            path,
            transform,
            properties,
        });
    }
    Ok(entities)
}

trait Engine {
    fn get(&self, path: &str) -> Result<Value>;
    fn post(&self, _path: &str, _body: &Value) -> Result<Value> {
        Err("Defold HTTP POST is unavailable".into())
    }
}

#[cfg(test)]
impl<F: Fn(&str) -> Result<Value>> Engine for F {
    fn get(&self, path: &str) -> Result<Value> {
        self(path)
    }
}

struct HttpEngine<'a> {
    client: &'a Client,
    port: NonZeroU16,
}

impl Engine for HttpEngine<'_> {
    fn get(&self, path: &str) -> Result<Value> {
        if path == "/state" || path.starts_with("/automation-bridge/v2/input/") {
            let request = self
                .client
                .get(format!("http://127.0.0.1:{}{path}", self.port));
            return response(request.timeout(INPUT_HTTP_TIMEOUT).send()?, path);
        }
        fetch(self.client, self.port, path)
    }

    fn post(&self, path: &str, body: &Value) -> Result<Value> {
        response(
            self.client
                .post(format!("http://127.0.0.1:{}{path}", self.port))
                .timeout(INPUT_HTTP_TIMEOUT)
                .header("Content-Type", "application/json")
                .body(body.to_string())
                .send()?,
            path,
        )
    }
}

// Leave time for cancellation within the host's 5-second RPC deadline:
// state probe + submission + last status read + cancellation, around 3.6s polling.
const INPUT_HTTP_TIMEOUT: Duration = Duration::from_millis(250);

fn fetch(client: &Client, port: NonZeroU16, path: &str) -> Result<Value> {
    response(
        client
            .get(format!("http://127.0.0.1:{port}{path}"))
            .send()?,
        path,
    )
}

fn response(response: reqwest::blocking::Response, path: &str) -> Result<Value> {
    if response.status() != reqwest::StatusCode::OK {
        return Err(format!("Defold {path} returned HTTP {}", response.status()).into());
    }
    let mut bytes = Vec::new();
    response.take(MAX_RESPONSE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_RESPONSE {
        return Err(format!("Defold {path} response is too large").into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Default)]
struct Session {
    instance: Option<String>,
    bridge: bridge::Bridge,
    audio: Option<audio::Audio>,
    profiler_port: Option<NonZeroU16>,
    owns_process: bool,
    telemetry: telemetry::Telemetry,
    properties: BTreeMap<u64, Map<String, Value>>,
}

impl Session {
    fn observation(&self, get: &impl Fn(&str) -> Result<Value>) -> Result<(String, Option<u32>)> {
        let state: State = decode(get, "/state")?;
        let Some(instance) = state.engine_instance_id.filter(|id| !id.is_empty()) else {
            return Err("Defold game is not ready".into());
        };
        if !state.ready {
            return Err("Defold game is not ready".into());
        }
        if self
            .instance
            .as_ref()
            .is_some_and(|attached| attached != &instance)
        {
            return Err("Defold engine instance changed; detach and reattach".into());
        }
        Ok((instance, state.frame))
    }

    fn dispatch(
        &mut self,
        method: &str,
        params: &Value,
        pid: NonZeroU32,
        engine: &impl Engine,
    ) -> Result<Value> {
        let get = &|path: &str| engine.get(path);
        if method == "handshake" {
            let info: Info = decode(get, "/info")?;
            if info.service_api_version != 2 {
                return Err("Defold engine-service API revision 2 is required".into());
            }
            let (instance, frame) = self.observation(get)?;
            // The desktop 1.14.2 engine-service token contains the process ID.
            // Treat other token dialects as opaque, rather than guessing a PID.
            let reported = (info.version == "1.14.2")
                .then(|| instance_pid(&instance))
                .flatten();
            if reported.is_some_and(|actual| actual != pid) {
                return Err(
                    "Defold engine service PID does not match the supplied game PID".into(),
                );
            }
            let verified = self.owns_process || reported == Some(pid);
            let fallback = if verified {
                "core_default"
            } else {
                "unsupported"
            };
            self.telemetry.start(
                frame,
                info.log_port.and_then(|port| port.parse().ok()),
                self.profiler_port,
            );
            self.bridge = bridge::Bridge::discover(get, &instance);
            self.instance = Some(instance);
            let mut response = json!({
                "title": format!("Defold {}", info.version),
                "pid": verified.then_some(pid.get()),
                "audio_snapshot_rpc": self.audio.is_some(),
                "gamepad_supported": false,
                "capabilities": {
                    "lifecycle": "engine_native",
                    "scene": "engine_native",
                    "ui": if self.bridge.has("scene") { "engine_native" } else { fallback },
                    "input": if self.bridge.native_input() { "engine_native" } else { fallback },
                    "renderer": if self.bridge.has("screenshot") { "engine_native" } else { fallback },
                    "clock": "core_default",
                    "telemetry": if frame.is_some() { "engine_native" } else { "core_default" },
                    "deep_buffers": false,
                    "invoke": false,
                    "single_step": false
                }
            });
            if !verified {
                response["pid_unverified"] = json!(true);
            }
            return Ok(response);
        }
        if self.instance.is_none() {
            return Err("Defold plugin is not attached".into());
        }
        if method == "snapshot" {
            self.properties.clear();
            self.bridge.invalidate_ui();
            let mut bridge = self.bridge.clone();
            let (instance, _) = self.observation(get)?;
            let graph: Node = decode(get, "/scene_graph")?;
            let ui = if self.bridge.has("scene") {
                bridge.ui(engine, &instance)?
            } else {
                Vec::new()
            };
            let (_, frame) = self.observation(get)?;
            let scene = graph.id.clone();
            let entities = flatten(graph, &instance)?;
            let (perf, logs) = self.telemetry.sample(frame);
            let properties = entities
                .iter()
                .map(|row| (row.id, row.properties.clone()))
                .collect();
            let mut snapshot =
                json!({"scene": scene, "entities": entities, "ui": ui, "logs": logs});
            if frame.is_some() {
                snapshot["perf"] = serde_json::to_value(perf)?;
            }
            self.properties = properties;
            self.bridge = bridge;
            return Ok(snapshot);
        }
        self.observation(get)?;
        match method {
            "capture_frame" => {
                let frame = capture::capture(get)?;
                self.observation(get)?;
                Ok(frame)
            }
            "ui_action" => self.bridge.action(engine, params),
            "send_input" => self.bridge.input(engine, &params["event"]),
            "audio_snapshot" => self
                .audio
                .as_ref()
                .ok_or("Defold debugger is not configured")?
                .snapshot(),
            "audio_set_muted" => self
                .audio
                .as_mut()
                .ok_or("Defold debugger is not configured")?
                .set_muted(
                    params["muted"]
                        .as_bool()
                        .ok_or("Expected a muted boolean")?,
                ),
            "get_props" => {
                let id = params["id"]
                    .as_u64()
                    .ok_or("Expected an unsigned entity ID")?;
                if let Some(properties) = self.properties.get(&id) {
                    return Ok(json!(properties));
                }
                self.bridge
                    .props(engine, id)?
                    .ok_or_else(|| "Defold entity is not in the last snapshot".into())
            }
            _ => Err("Unsupported Defold method".into()),
        }
    }
}

fn instance_pid(instance: &str) -> Option<NonZeroU32> {
    let mut parts = instance.split('-');
    u64::from_str_radix(parts.next()?, 16).ok()?;
    u64::from_str_radix(parts.next()?, 16).ok()?;
    let pid = NonZeroU32::new(u32::from_str_radix(parts.next()?, 16).ok()?)?;
    parts.next()?.parse::<NonZeroU32>().ok()?;
    parts.next().is_none().then_some(pid)
}

fn decode<T: DeserializeOwned>(get: &impl Fn(&str) -> Result<Value>, path: &str) -> Result<T> {
    Ok(serde_json::from_value(get(path)?)?)
}

fn reply(session: &mut Session, line: &[u8], pid: NonZeroU32, engine: &impl Engine) -> Value {
    fn error(id: &Value, code: i32, message: &str) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
    }
    let Ok(request) = serde_json::from_slice::<Value>(line) else {
        return error(&Value::Null, -32700, "Parse error");
    };
    let id = &request["id"];
    let Some(method) = request["method"].as_str() else {
        return error(id, -32600, "Invalid request");
    };
    let supported = match method {
        "handshake" | "snapshot" | "get_props" => true,
        "capture_frame" => session.bridge.has("screenshot"),
        "send_input" => session.bridge.native_input(),
        "ui_action" => session.bridge.ui_click(),
        "audio_snapshot" | "audio_set_muted" => {
            session.audio.is_some() && session.instance.is_some()
        }
        _ => false,
    };
    if !supported {
        return error(id, -32601, "Method not found");
    }
    if method == "get_props" && request["params"]["id"].as_u64().is_none() {
        return error(id, -32602, "Expected an unsigned entity ID");
    }
    match session.dispatch(method, &request["params"], pid, engine) {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(err) => error(id, -32000, &err.to_string()),
    }
}

fn parse_args(args: &[impl AsRef<str>]) -> Result<(NonZeroU16, NonZeroU32)> {
    let [port, pid] = args else {
        return Err(
            "Usage: farsite-game-defold-plugin <engine-service-port> <verified-game-pid>".into(),
        );
    };
    Ok((port.as_ref().parse()?, pid.as_ref().parse()?))
}

fn engine_client() -> Result<Client> {
    Ok(Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_secs(2))
        .build()?)
}

#[cfg(test)]
fn serve(
    input: impl BufRead,
    mut output: impl Write,
    pid: NonZeroU32,
    engine: &impl Engine,
) -> Result<()> {
    serve_session(input, &mut output, pid, engine, Session::default())
}

fn serve_session(
    input: impl BufRead,
    mut output: impl Write,
    pid: NonZeroU32,
    engine: &impl Engine,
    mut session: Session,
) -> Result<()> {
    for line in input.split(b'\n') {
        let line = line?;
        if !line.iter().all(u8::is_ascii_whitespace) {
            let response = reply(&mut session, &line, pid, engine);
            serde_json::to_writer(&mut output, &response)?;
            writeln!(output)?;
            output.flush()?;
        }
    }
    Ok(())
}

fn launch_paths(args: &[String]) -> Result<(&str, &str)> {
    match args {
        [_, flag, engine, project] if flag == "--allow-network" => Ok((engine, project)),
        _ => Err("Defold launch refused: the debug engine can expose unauthenticated services to the network. On an isolated or trusted network, opt in with --launch --allow-network <dmengine> <game.projectc>.".into()),
    }
}

fn report_launch_error(input: impl BufRead, mut output: impl Write, message: &str) -> Result<()> {
    // The host discards plugin stderr. Return the refusal on its startup handshake instead.
    for line in input.lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let request: Value = serde_json::from_str(&line)?;
        if request["method"] == "handshake" {
            let response = json!({"jsonrpc":"2.0","id":request["id"],
                "error":{"code":-32000,"message":message}});
            writeln!(output, "{response}")?;
            output.flush()?;
        }
        break;
    }
    Ok(())
}

fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let client = engine_client()?;
    let mut owned = None;
    let (args, explicit_profiler) = match args.as_slice() {
        [args @ .., flag, port] if flag == "--profiler-port" => (args, Some(port.parse()?)),
        args => (args, None),
    };
    let (port, pid, debugger, profiler) = match args {
        [flag, ..] if flag == "--launch" => {
            let (engine, project) = match launch_paths(args) {
                Ok(paths) => paths,
                Err(error) => {
                    if !io::stdin().is_terminal() {
                        report_launch_error(
                            io::stdin().lock(),
                            io::stdout().lock(),
                            &error.to_string(),
                        )?;
                    }
                    return Err(error);
                }
            };
            let game = launch::OwnedGame::start(&client, engine.as_ref(), project.as_ref())?;
            let target = (game.port, game.pid()?, game.debugger, game.profiler);
            owned = Some(game);
            target
        }
        [port, pid, debugger] => (port.parse()?, pid.parse()?, Some(debugger.parse()?), None),
        _ => {
            let (port, pid) = parse_args(args)?;
            (port, pid, None, None)
        }
    };
    let result = serve_session(
        io::stdin().lock(),
        io::stdout().lock(),
        pid,
        &HttpEngine {
            client: &client,
            port,
        },
        Session {
            audio: debugger.map(audio::Audio::new),
            profiler_port: explicit_profiler.or(profiler),
            owns_process: owned.is_some(),
            ..Session::default()
        },
    );
    drop(owned);
    result
}

#[cfg(test)]
mod tests;
