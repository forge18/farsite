use crate::Result;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    num::NonZeroU16,
    time::{Duration, Instant},
};

pub(crate) struct Audio {
    port: NonZeroU16,
    restore_gain: Option<f64>,
}

impl Audio {
    pub(crate) fn new(port: NonZeroU16) -> Self {
        Self {
            port,
            restore_gain: None,
        }
    }

    pub(crate) fn snapshot(&self) -> Result<Value> {
        with_paused(self.port, |dap| {
            let [left, right] = pair(&dap.evaluate("sound.get_rms(\"master\", 0.1)")?)?;
            let [left_peak, right_peak] = pair(&dap.evaluate("sound.get_peak(\"master\", 0.1)")?)?;
            let gain = gain(dap)?;
            let rms = left.hypot(right) / std::f64::consts::SQRT_2;
            let peak = left_peak.max(right_peak);
            let db = |amplitude: f64| 20.0 * amplitude.max(1e-6).log10();
            Ok(
                json!({"source":"defold_mixer","muted":gain == 0.0,"active_sources":[],
                "rms_db":db(rms),"peak_db":db(peak),"silent":db(rms) < -60.0,"clipping":peak >= 0.999}),
            )
        })
    }

    pub(crate) fn set_muted(&mut self, muted: bool) -> Result<Value> {
        with_paused(self.port, |dap| {
            let current = gain(dap)?;
            if muted {
                if current > 0.0 {
                    dap.evaluate("sound.set_group_gain(\"master\", 0)")?;
                    self.restore_gain = Some(current);
                }
            } else if let Some(restore) = self.restore_gain {
                if current == 0.0 {
                    dap.evaluate(&format!("sound.set_group_gain(\"master\", {restore})"))?;
                }
                self.restore_gain = None;
            } else if current == 0.0 {
                return Err(
                    "Defold master bus is already muted and has no saved gain to restore".into(),
                );
            }
            Ok(json!({}))
        })
    }
}

fn amplitude(value: &str) -> Result<f64> {
    let result = value.trim().parse::<f64>()?;
    if !result.is_finite() || result < 0.0 {
        return Err("Invalid Defold mixer reading".into());
    }
    Ok(result)
}

fn pair(value: &str) -> Result<[f64; 2]> {
    let (left, right) = value
        .split_once(',')
        .ok_or("Expected two Defold mixer channels")?;
    Ok([amplitude(left)?, amplitude(right)?])
}

fn gain(dap: &mut Dap) -> Result<f64> {
    amplitude(&dap.evaluate("sound.get_group_gain(\"master\")")?)
}

fn with_paused<T>(port: NonZeroU16, f: impl FnOnce(&mut Dap) -> Result<T>) -> Result<T> {
    let mut dap = Dap::connect(port)?;
    dap.call("initialize", json!({"adapterID":"defold"}))?;
    let attach = dap.send("attach", json!({"stopOnEntry":false}))?;
    dap.receive(|msg| msg["event"] == "initialized")?;
    dap.call("configurationDone", json!({}))?;
    dap.response(attach)?;
    let threads = dap.call("threads", json!({}))?;
    let thread = threads["threads"][0]["id"]
        .as_u64()
        .ok_or("Defold debugger has no Lua threads")?;
    dap.call("pause", json!({"threadId":thread}))?;
    dap.receive(|msg| msg["event"] == "stopped")?;
    let sample = f(&mut dap);
    // Always resume, even if reading the mixer failed. Closing a dead DAP
    // connection also releases the debugger's pause in Defold.
    let resumed = dap.call("continue", json!({"threadId":thread}));
    let disconnected = dap.call("disconnect", json!({"terminateDebuggee":false}));
    let sample = sample?;
    resumed?;
    disconnected?;
    Ok(sample)
}

struct Dap {
    stream: BufReader<TcpStream>,
    next: u64,
    queued: VecDeque<Value>,
    deadline: Instant,
}

impl Dap {
    fn connect(port: NonZeroU16) -> Result<Self> {
        let start = Instant::now();
        let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port.get()));
        let stream = TcpStream::connect_timeout(&addr, Duration::from_millis(300))?;
        stream.set_write_timeout(Some(Duration::from_millis(300)))?;
        Ok(Self {
            stream: BufReader::new(stream),
            next: 0,
            queued: VecDeque::new(),
            deadline: start + Duration::from_secs(3),
        })
    }

    fn send(&mut self, command: &str, arguments: Value) -> Result<u64> {
        self.next += 1;
        let body =
            json!({"seq":self.next,"type":"request","command":command,"arguments":arguments})
                .to_string();
        let stream = self.stream.get_mut();
        write!(stream, "Content-Length: {}\r\n\r\n{}", body.len(), body)?;
        stream.flush()?;
        Ok(self.next)
    }

    fn receive(&mut self, matches: impl Fn(&Value) -> bool) -> Result<Value> {
        if let Some(index) = self.queued.iter().position(&matches) {
            return self
                .queued
                .remove(index)
                .ok_or_else(|| "Missing queued Defold DAP message".into());
        }
        for _ in 0..128 {
            let remaining = self.deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Defold DAP request timed out".into());
            }
            self.stream.get_ref().set_read_timeout(Some(remaining))?;
            let mut header = String::new();
            let mut size = None;
            for _ in 0..8 {
                header.clear();
                if std::io::Read::by_ref(&mut self.stream)
                    .take(2048)
                    .read_line(&mut header)?
                    == 0
                {
                    return Err("Defold DAP disconnected".into());
                }
                if header == "\r\n" {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("Content-Length")
                {
                    size = Some(value.trim().parse::<usize>()?);
                }
            }
            let size = size
                .filter(|&n| n > 0 && n <= 1024 * 1024)
                .ok_or("Invalid Defold DAP message size")?;
            let mut body = vec![0; size];
            self.stream.read_exact(&mut body)?;
            let message: Value = serde_json::from_slice(&body)?;
            if matches(&message) {
                return Ok(message);
            }
            if self.queued.len() < 64 {
                self.queued.push_back(message);
            }
        }
        Err("Expected Defold DAP response was not received".into())
    }

    fn response(&mut self, seq: u64) -> Result<Value> {
        let reply = self.receive(|msg| msg["request_seq"].as_u64() == Some(seq))?;
        if reply["success"] != true {
            return Err(reply["message"]
                .as_str()
                .unwrap_or("Defold DAP request failed")
                .to_owned()
                .into());
        }
        Ok(reply["body"].clone())
    }

    fn call(&mut self, command: &str, args: Value) -> Result<Value> {
        let seq = self.send(command, args)?;
        self.response(seq)
    }

    fn evaluate(&mut self, expression: &str) -> Result<String> {
        self.call(
            "evaluate",
            json!({"context":"repl","expression":expression}),
        )?["result"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| "Defold mixer did not return an evaluation result".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_reads_channels_without_inventing_missing_samples() {
        assert_eq!(pair("0.03, 0.125").ok(), Some([0.03, 0.125]));
        assert!(pair("0").is_err());
        assert!(pair("NaN, 0").is_err());
        assert!(amplitude("-1").is_err());
    }
}
