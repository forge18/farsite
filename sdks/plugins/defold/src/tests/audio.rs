//! Exercise mixer operations through a real loopback DAP connection with a scripted peer.
use crate::{Result, audio::Audio};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    num::NonZeroU16,
    thread,
    time::{Duration, Instant},
};

struct Peer(BufReader<TcpStream>);

impl Peer {
    fn send(&mut self, message: Value) -> Result<()> {
        let body = message.to_string();
        write!(
            self.0.get_mut(),
            "Content-Length: {}\r\n\r\n{body}",
            body.len()
        )?;
        Ok(())
    }

    fn read_request(&mut self, command: &str, arguments: Value) -> Result<Value> {
        let mut header = String::new();
        self.0.read_line(&mut header)?;
        let size = header
            .trim()
            .strip_prefix("Content-Length: ")
            .ok_or("missing DAP content length")?
            .parse()?;
        let mut separator = [0; 2];
        self.0.read_exact(&mut separator)?;
        assert_eq!(&separator, b"\r\n");
        let mut body = vec![0; size];
        self.0.read_exact(&mut body)?;
        let message: Value = serde_json::from_slice(&body)?;
        assert_eq!(message["type"], "request");
        assert_eq!(message["command"], command);
        assert_eq!(message["arguments"], arguments);
        Ok(message["seq"].clone())
    }

    fn reply(&mut self, seq: Value, body: Value) -> Result<()> {
        self.send(json!({"type":"response","request_seq":seq,"success":true,"body":body}))
    }

    fn exchange(&mut self, command: &str, args: Value, body: Value) -> Result<()> {
        let seq = self.read_request(command, args)?;
        self.reply(seq, body)
    }

    fn run(&mut self, evaluations: &[(&str, Option<&str>)]) -> Result<()> {
        self.exchange("initialize", json!({"adapterID":"defold"}), json!({}))?;
        let attach = self.read_request("attach", json!({"stopOnEntry":false}))?;
        self.send(json!({"type":"event","event":"initialized"}))?;
        self.reply(attach, json!({}))?;
        self.exchange("configurationDone", json!({}), json!({}))?;
        self.exchange("threads", json!({}), json!({"threads":[{"id":7}]}))?;
        let pause = self.read_request("pause", json!({"threadId":7}))?;
        self.send(json!({"type":"event","event":"stopped"}))?;
        self.reply(pause, json!({}))?;
        for &(expression, result) in evaluations {
            let seq = self.read_request(
                "evaluate",
                json!({"context":"repl","expression":expression}),
            )?;
            if let Some(result) = result {
                self.reply(seq, json!({"result":result}))?;
            } else {
                self.send(json!({"type":"response","request_seq":seq,"success":false,"message":"fixture mixer failed"}))?;
            }
        }
        self.exchange("continue", json!({"threadId":7}), json!({}))?;
        self.exchange("disconnect", json!({"terminateDebuggee":false}), json!({}))
    }
}

fn with_dap(
    scripts: &[&[(&str, Option<&str>)]],
    run: impl FnOnce(&mut Audio) -> Result<()>,
) -> Result<()> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = NonZeroU16::new(listener.local_addr()?.port()).ok_or("missing test DAP port")?;
    listener.set_nonblocking(true)?;
    thread::scope(|scope| {
        let worker = scope.spawn(move || -> std::result::Result<(), String> {
            for script in scripts {
                let deadline = Instant::now() + Duration::from_secs(2);
                let stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(e)
                            if e.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5))
                        }
                        Err(e) => return Err(e.to_string()),
                    }
                };
                let timeout = Some(Duration::from_secs(2));
                stream
                    .set_nonblocking(false)
                    .and_then(|()| stream.set_read_timeout(timeout))
                    .and_then(|()| stream.set_write_timeout(timeout))
                    .map_err(|e| e.to_string())?;
                Peer(BufReader::new(stream))
                    .run(script)
                    .map_err(|e| e.to_string())?;
            }
            Ok(())
        });
        let client = run(&mut Audio::new(port));
        worker.join().map_err(|_| "fixture DAP peer panicked")??;
        client
    })
}

const GAIN: &str = "sound.get_group_gain(\"master\")";
const RMS: &str = "sound.get_rms(\"master\", 0.1)";
const PEAK: &str = "sound.get_peak(\"master\", 0.1)";

#[test]
fn audio_reports_live_meter_values_and_restores_the_original_gain() -> Result<()> {
    with_dap(
        &[
            &[
                (RMS, Some("0.5, 0.5")),
                (PEAK, Some("0.75, 1")),
                (GAIN, Some("0.625")),
            ],
            &[
                (GAIN, Some("0.625")),
                ("sound.set_group_gain(\"master\", 0)", Some("nil")),
            ],
            &[(GAIN, Some("0"))],
            &[(RMS, Some("0, 0")), (PEAK, Some("0, 0")), (GAIN, Some("0"))],
            &[
                (GAIN, Some("0")),
                ("sound.set_group_gain(\"master\", 0.625)", Some("nil")),
            ],
            &[(GAIN, Some("0.625"))],
        ],
        |audio| {
            let snapshot = audio.snapshot()?;
            assert_eq!(snapshot["source"], "defold_mixer");
            assert_eq!(snapshot["active_sources"], json!([]));
            assert_eq!(snapshot["muted"], false);
            assert_eq!(snapshot["clipping"], true);
            assert_eq!(snapshot["peak_db"], 0.0);
            let rms = snapshot["rms_db"].as_f64().ok_or("missing meter")?;
            assert!((rms - 20.0 * 0.5_f64.log10()).abs() < 1e-9);
            audio.set_muted(true)?;
            audio.set_muted(true)?;
            let muted = audio.snapshot()?;
            assert_eq!(muted["muted"], true);
            assert_eq!(muted["silent"], true);
            audio.set_muted(false)?;
            audio.set_muted(false)?;
            Ok(())
        },
    )
}

#[test]
fn audio_resumes_on_mixer_error_and_refuses_to_guess_a_missing_gain() -> Result<()> {
    with_dap(&[&[(RMS, None)], &[(GAIN, Some("0"))]], |audio| {
        let Err(err) = audio.snapshot() else {
            return Err("expected mixer failure".into());
        };
        assert_eq!(err.to_string(), "fixture mixer failed");
        let Err(err) = audio.set_muted(false) else {
            return Err("unexpected gain restore".into());
        };
        assert!(err.to_string().contains("no saved gain"));
        Ok(())
    })
}
