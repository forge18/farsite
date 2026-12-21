use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, Read},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    num::NonZeroU16,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};

fn connect(port: NonZeroU16) -> io::Result<TcpStream> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
    TcpStream::connect_timeout(&address, Duration::from_millis(200))
}

#[derive(Default)]
pub(crate) struct Telemetry {
    frame: Cadence,
    logs: Option<Logs>,
    profiler: Option<Profiler>,
}

impl Telemetry {
    pub(crate) fn start(
        &mut self,
        frame: Option<u32>,
        log_port: Option<NonZeroU16>,
        profiler_port: Option<NonZeroU16>,
    ) {
        self.frame = Cadence::default();
        if let Some(frame) = frame {
            self.frame.observe(frame, Instant::now());
        }
        self.logs = log_port.and_then(Logs::open);
        self.profiler = profiler_port.and_then(Profiler::open);
    }

    pub(crate) fn sample(&mut self, frame: Option<u32>) -> (Metrics, Vec<Value>) {
        let now = Instant::now();
        if let Some(frame) = frame {
            self.frame.observe(frame, now);
        } else {
            self.frame = Cadence::default();
        }
        let mut perf = Metrics {
            engine_frame: frame,
            fps: self.frame.fps,
            frame_time_ms: self
                .frame
                .fps
                .filter(|fps| *fps > 0.0)
                .map(|fps| 1000.0 / fps),
            ..Metrics::default()
        };
        if let Some(profiler) = self.profiler.as_mut() {
            if profiler.poll() {
                perf.cpu_time_ms = profiler.cpu_time_ms.take();
                perf.draw_calls = profiler.draw_calls.take();
            } else {
                self.profiler = None;
            }
        }
        let mut logs = Vec::new();
        if let Some(stream) = self.logs.as_mut()
            && !stream.drain(&mut logs)
        {
            self.logs = None;
        }
        (perf, logs)
    }
}

#[derive(Default, Serialize)]
pub(crate) struct Metrics {
    #[serde(skip_serializing_if = "Option::is_none")]
    engine_frame: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frame_time_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cpu_time_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    draw_calls: Option<u32>,
}

#[derive(Default)]
struct Cadence {
    start: Option<(u32, Instant)>,
    fps: Option<f64>,
}

impl Cadence {
    fn observe(&mut self, frame: u32, now: Instant) {
        if let Some((before, start)) = self.start {
            let elapsed = now.saturating_duration_since(start);
            if elapsed < Duration::from_millis(250) {
                return;
            }
            let frames = frame.wrapping_sub(before);
            self.fps =
                (frames <= i32::MAX as u32).then(|| f64::from(frames) / elapsed.as_secs_f64());
        }
        self.start = Some((frame, now));
    }
}

struct Logs {
    socket: TcpStream,
    pending: Vec<u8>,
    greeted: bool,
    oversized: bool,
}

impl Logs {
    fn open(port: NonZeroU16) -> Option<Self> {
        let socket = connect(port).ok()?;
        socket.set_nonblocking(true).ok()?;
        Some(Self {
            socket,
            pending: Vec::new(),
            greeted: false,
            oversized: false,
        })
    }

    fn drain(&mut self, out: &mut Vec<Value>) -> bool {
        let mut buffer = [0; 8192];
        for _ in 0..8 {
            match self.socket.read(&mut buffer) {
                Ok(0) => return false,
                Ok(count) => {
                    for &byte in &buffer[..count] {
                        if byte == b'\n' {
                            let line = std::mem::take(&mut self.pending);
                            let truncated = std::mem::replace(&mut self.oversized, false);
                            if !self.greeted {
                                if truncated || !matches!(line.as_slice(), b"0 OK" | b"0 OK\r") {
                                    return false;
                                }
                                self.greeted = true;
                            } else if !line.is_empty() {
                                out.push(log_entry(&String::from_utf8_lossy(&line), truncated));
                            }
                        } else if self.pending.len() < 8192 {
                            self.pending.push(byte);
                        } else {
                            self.oversized = true;
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => return true,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => return false,
            }
        }
        true
    }
}

fn log_entry(line: &str, truncated: bool) -> Value {
    let (level, source, message) = match line
        .trim_end_matches('\r')
        .splitn(3, ':')
        .collect::<Vec<_>>()
        .as_slice()
    {
        [level, domain, message] => match *level {
            "DEBUG" => ("debug", *domain, message.trim_start()),
            "INFO" => ("info", *domain, message.trim_start()),
            "WARN" | "WARNING" => ("warn", *domain, message.trim_start()),
            "ERROR" | "FATAL" => ("error", *domain, message.trim_start()),
            _ => ("info", "engine", line),
        },
        _ => ("info", "engine", line),
    };
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    json!({"seq":0,"timestamp_ms":timestamp as u64,"level":level,"source":format!("defold.{source}"),
        "message":if truncated {format!("{message} [truncated]")} else {message.to_owned()}})
}

struct Profiler {
    ws: WebSocket<TcpStream>,
    names: BTreeMap<u32, Option<String>>,
    cpu_time_ms: Option<f64>,
    draw_calls: Option<u32>,
}

impl Profiler {
    fn open(port: NonZeroU16) -> Option<Self> {
        let socket = connect(port).ok()?;
        socket
            .set_read_timeout(Some(Duration::from_millis(200)))
            .ok()?;
        socket
            .set_write_timeout(Some(Duration::from_millis(200)))
            .ok()?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(1024 * 1024))
            .max_frame_size(Some(1024 * 1024));
        let (mut ws, _) =
            client_with_config(format!("ws://127.0.0.1:{port}/rmt"), socket, Some(config)).ok()?;
        ws.get_mut().set_nonblocking(true).ok()?;
        Some(Self {
            ws,
            names: BTreeMap::new(),
            cpu_time_ms: None,
            draw_calls: None,
        })
    }

    fn name(&mut self, id: u32) -> Option<&str> {
        if self.names.len() < 512 && !self.names.contains_key(&id) {
            self.names.insert(id, None);
            match self.ws.send(Message::Text(format!("GSMP{id}").into())) {
                Ok(()) => {}
                Err(tungstenite::Error::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => {}
                Err(_) => {
                    self.names.remove(&id);
                }
            }
        }
        self.names.get(&id).and_then(Option::as_deref)
    }

    fn poll(&mut self) -> bool {
        let deadline = Instant::now() + Duration::from_millis(8);
        for _ in 0..96 {
            if Instant::now() >= deadline {
                break;
            }
            match self.ws.read() {
                Ok(Message::Binary(bytes)) => self.packet(&bytes),
                Ok(Message::Close(_)) => return false,
                Ok(_) => {}
                Err(tungstenite::Error::Io(err)) if err.kind() == io::ErrorKind::WouldBlock => {
                    break;
                }
                Err(_) => return false,
            }
        }
        match self.ws.flush() {
            Ok(()) => true,
            Err(tungstenite::Error::Io(err)) => err.kind() == io::ErrorKind::WouldBlock,
            Err(_) => false,
        }
    }

    fn packet(&mut self, bytes: &[u8]) {
        let Some((kind, data)) = packet_data(bytes) else {
            return;
        };
        match kind {
            b"SSMP" => {
                if let Some(id) = u32le(data, 0)
                    && let Some(name) = string(data, 4)
                    && name.len() <= 256
                    && let Some(found) = self.names.get_mut(&id)
                {
                    *found = Some(name.to_owned());
                }
            }
            b"SMPL" => {
                for (id, ms) in main_samples(data) {
                    if self.name(id) == Some("Frame") {
                        self.cpu_time_ms = Some(ms);
                    }
                }
            }
            b"PSNP" => {
                for (id, value) in properties(data) {
                    if self.name(id) == Some("DrawCalls")
                        && value >= 0.0
                        && value <= f64::from(u32::MAX)
                        && value.fract() == 0.0
                    {
                        self.draw_calls = Some(value as u32);
                    }
                }
            }
            _ => {}
        }
    }
}

fn u32le(data: &[u8], offset: usize) -> Option<u32> {
    Some(u32::from_le_bytes(*data.get(offset..)?.first_chunk()?))
}

fn f64le(data: &[u8], offset: usize) -> Option<f64> {
    let value = f64::from_le_bytes(*data.get(offset..)?.first_chunk()?);
    value.is_finite().then_some(value)
}

fn string(data: &[u8], offset: usize) -> Option<&str> {
    let len = u32le(data, offset)? as usize;
    let start = offset.checked_add(4)?;
    std::str::from_utf8(data.get(start..start.checked_add(len)?)?).ok()
}

fn packet_data(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let length = u32le(bytes, 4)? as usize;
    Some((bytes.get(..4)?, bytes.get(8..length)?))
}

fn main_samples(data: &[u8]) -> impl Iterator<Item = (u32, f64)> + '_ {
    let samples = (|| {
        let thread = string(data, 0)?;
        if thread != "Main" {
            return None;
        }
        let entry = 4 + thread.len();
        let count = u32le(data, entry)? as usize;
        if u32le(data, entry + 4)? != 0 {
            return None;
        } // partial tree
        let start = (entry + 8).next_multiple_of(4);
        let len = count.checked_mul(56)?;
        data.get(start..start.checked_add(len)?)
    })()
    .unwrap_or_default();
    samples.as_chunks::<56>().0.iter().filter_map(|s| {
        let duration = f64le(s, 20)?;
        (duration >= 0.0).then(|| (u32le(s, 0).unwrap_or_default(), duration / 1000.0))
    })
}

fn properties(data: &[u8]) -> impl Iterator<Item = (u32, f64)> + '_ {
    let records = (|| {
        let count = u32le(data, 0)? as usize;
        data.get(8..8_usize.checked_add(count.checked_mul(40)?)?)
    })()
    .unwrap_or_default();
    records.as_chunks::<40>().0.iter().filter_map(|record| {
        let kind = u32le(record, 12)?;
        if !(1..=4).contains(&kind) && kind != 7 {
            return None;
        }
        Some((u32le(record, 0)?, f64le(record, 16)?))
    })
}

#[cfg(test)]
mod tests;
