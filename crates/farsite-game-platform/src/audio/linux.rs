//! Linux per-process audio monitor via PipeWire (`pw-record`) or PulseAudio (`pactl` + `parec`).

use farsite_game_adapter::AudioCapture;
use farsite_game_proto::{AudioSnapshot, DiagnosticCode, GameDiagnostic, encode_wav_pcm16};
use std::io::Read as _;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub fn capture_process_audio(pid: u32, duration_ms: u64) -> Result<AudioCapture, GameDiagnostic> {
    let sample_rate = 48_000u32;
    let channels = 2u16;
    let target_bytes = ((sample_rate as u64 * u64::from(channels) * 4 * duration_ms) / 1000) as usize;

    // 1. Prefer PipeWire `pw-record` targeted directly at the game PID.
    if let Ok(samples) = capture_via_pw_record(pid, duration_ms, target_bytes) {
        let snapshot = AudioSnapshot::from_pcm_f32(&samples, "linux_pipewire_loopback");
        let wav_bytes = Some(encode_wav_pcm16(&samples, sample_rate, channels));
        return Ok(AudioCapture {
            sample_rate,
            channels,
            samples,
            wav_bytes,
            snapshot,
        });
    }

    // 2. Fall back to PulseAudio `pactl list sink-inputs` + `parec --monitor-stream=<idx>`.
    if let Some(stream_idx) = find_pulse_sink_input_for_pid(pid)
        && let Ok(samples) = capture_via_parec(&stream_idx, duration_ms, target_bytes)
    {
        let snapshot = AudioSnapshot::from_pcm_f32(&samples, "linux_pulseaudio_loopback");
        let wav_bytes = Some(encode_wav_pcm16(&samples, sample_rate, channels));
        return Ok(AudioCapture {
            sample_rate,
            channels,
            samples,
            wav_bytes,
            snapshot,
        });
    }

    Err(GameDiagnostic {
        code: DiagnosticCode::Unsupported,
        message: format!(
            "Linux per-process audio loopback unavailable for PID {pid} (install pipewire `pw-record` or pulseaudio `pactl`/`parec`)"
        ),
        target: None,
    })
}

fn capture_via_pw_record(pid: u32, duration_ms: u64, target_bytes: usize) -> Result<Vec<f32>, String> {
    let mut child = Command::new("pw-record")
        .args([
            "--target",
            &pid.to_string(),
            "--format",
            "f32",
            "--rate",
            "48000",
            "--channels",
            "2",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    read_bounded_f32(&mut child, duration_ms, target_bytes)
}

fn capture_via_parec(
    stream_idx: &str,
    duration_ms: u64,
    target_bytes: usize,
) -> Result<Vec<f32>, String> {
    let mut child = Command::new("parec")
        .args([
            &format!("--monitor-stream={stream_idx}"),
            "--format=float32le",
            "--rate=48000",
            "--channels=2",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    read_bounded_f32(&mut child, duration_ms, target_bytes)
}

fn read_bounded_f32(
    child: &mut std::process::Child,
    duration_ms: u64,
    target_bytes: usize,
) -> Result<Vec<f32>, String> {
    let Some(mut stdout) = child.stdout.take() else {
        let _ = child.kill();
        return Err("no stdout".into());
    };
    let mut raw = Vec::with_capacity(target_bytes.min(4 * 1024 * 1024));
    let mut chunk = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_millis(duration_ms + 250);
    while raw.len() < target_bytes && Instant::now() < deadline {
        match stdout.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => raw.extend_from_slice(&chunk[..n]),
            Err(_) => break,
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let samples = raw
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| f32::from_le_bytes(*c))
        .collect();
    Ok(samples)
}

fn find_pulse_sink_input_for_pid(pid: u32) -> Option<String> {
    let out = Command::new("pactl")
        .args(["list", "sink-inputs"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let needle = format!("application.process.id = \"{pid}\"");
    let mut cur_id: Option<String> = None;
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Sink Input #") {
            cur_id = Some(rest.trim().to_string());
        } else if t == needle {
            return cur_id;
        }
    }
    None
}
