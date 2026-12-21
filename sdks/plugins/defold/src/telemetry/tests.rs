//! Verify telemetry does not invent frame timings or accept truncated profiler packets.
use super::*;
use crate::Result;
use std::{io::Write, net::TcpListener, sync::mpsc, thread};

fn loopback_peer() -> Result<(TcpListener, NonZeroU16)> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let port = NonZeroU16::new(listener.local_addr()?.port()).ok_or("no loopback port")?;
    Ok((listener, port))
}

#[test]
fn cadence_uses_native_frame_deltas_and_handles_the_u32_wrap() {
    let start = Instant::now();
    let mut cadence = Cadence::default();
    cadence.observe(u32::MAX - 10, start);
    cadence.observe(u32::MAX - 8, start + Duration::from_millis(30));
    assert_eq!(cadence.fps, None);
    cadence.observe(19, start + Duration::from_millis(500));
    assert_eq!(cadence.fps, Some(60.0));
    cadence.observe(19, start + Duration::from_secs(1));
    assert_eq!(cadence.fps, Some(0.0));
    cadence.observe(3, start + Duration::from_millis(1500));
    assert_eq!(cadence.fps, None);
}

#[test]
fn samples_are_main_thread_and_convert_microseconds_to_milliseconds() {
    let mut raw = [0; 16 + 56];
    raw[..4].copy_from_slice(&4_u32.to_le_bytes());
    raw[4..8].copy_from_slice(b"Main");
    raw[8..12].copy_from_slice(&1_u32.to_le_bytes());
    raw[16..20].copy_from_slice(&7_u32.to_le_bytes());
    raw[36..44].copy_from_slice(&1234.0_f64.to_le_bytes());
    assert_eq!(main_samples(&raw).collect::<Vec<_>>(), [(7, 1.234)]);
    assert_eq!(main_samples(&raw[..20]).count(), 0);
    raw[4..8].copy_from_slice(b"Work");
    assert_eq!(main_samples(&raw).count(), 0);
}

#[test]
fn properties_reject_truncation_and_decode_zero_as_a_sample() {
    let mut raw = [0; 8 + 40];
    raw[..4].copy_from_slice(&1_u32.to_le_bytes());
    raw[8..12].copy_from_slice(&7_u32.to_le_bytes());
    raw[20..24].copy_from_slice(&4_u32.to_le_bytes());
    assert_eq!(properties(&raw).collect::<Vec<_>>(), [(7, 0.0)]);
    assert_eq!(properties(&raw[..20]).count(), 0);
    let mut packet = b"PSNP".to_vec();
    packet.extend(56_u32.to_le_bytes());
    packet.extend(raw);
    assert_eq!(
        packet_data(&packet).map(|(kind, payload)| (kind, payload.len())),
        Some((&b"PSNP"[..], 48))
    );
    assert!(packet_data(&packet[..55]).is_none());
}

#[test]
fn engine_log_parser_preserves_domain_and_message() {
    let entry = log_entry("WARNING:SCRIPT: sound: unavailable\r", true);
    assert_eq!(entry["source"], "defold.SCRIPT");
    assert_eq!(entry["level"], "warn");
    assert_eq!(entry["message"], "sound: unavailable [truncated]");
}

#[test]
fn log_stream_reassembles_fragments_and_drains_without_replaying() -> Result<()> {
    let (listener, port) = loopback_peer()?;
    let mut telemetry = Telemetry::default();
    telemetry.start(Some(3), Some(port), None);
    assert!(telemetry.logs.is_some(), "telemetry did not connect");
    let (mut peer, _) = listener.accept()?;
    peer.write_all(b"0 OK\r\nWARN:SCRIPT: split")?;
    assert!(telemetry.sample(Some(3)).1.is_empty());
    peer.write_all(b" line\r\nINFO:ENGINE: ready\n")?;
    drop(peer);
    let deadline = Instant::now() + Duration::from_secs(1);
    let mut lines = Vec::new();
    while lines.len() < 2 && Instant::now() < deadline {
        lines.extend(telemetry.sample(Some(3)).1);
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["message"], "split line");
    assert_eq!(lines[0]["source"], "defold.SCRIPT");
    assert_eq!(lines[0]["level"], "warn");
    assert_eq!(lines[1]["message"], "ready");
    assert!(telemetry.sample(Some(3)).1.is_empty());
    Ok(())
}

fn packet(tag: &[u8; 4], payload: &[u8]) -> Message {
    let mut bytes = tag.to_vec();
    bytes.extend(((payload.len() + 8) as u32).to_le_bytes());
    bytes.extend(payload);
    Message::Binary(bytes.into())
}

#[test]
fn remotery_looks_up_names_and_reports_only_fresh_samples() -> Result<()> {
    let (listener, port) = loopback_peer()?;
    let mut samples = [0; 16 + 56];
    samples[..4].copy_from_slice(&4_u32.to_le_bytes());
    samples[4..8].copy_from_slice(b"Main");
    samples[8..12].copy_from_slice(&1_u32.to_le_bytes());
    samples[16..20].copy_from_slice(&7_u32.to_le_bytes());
    samples[36..44].copy_from_slice(&1250.0_f64.to_le_bytes());
    let mut props = [0; 8 + 40];
    props[..4].copy_from_slice(&1_u32.to_le_bytes());
    props[8..12].copy_from_slice(&9_u32.to_le_bytes());
    props[20..24].copy_from_slice(&4_u32.to_le_bytes());
    props[24..32].copy_from_slice(&12.0_f64.to_le_bytes());
    let (done, wait) = mpsc::channel();
    thread::scope(|scope| {
        let peer = scope.spawn(move || -> std::result::Result<(), String> {
            let (stream, _) = listener.accept().map_err(|e| e.to_string())?;
            stream
                .set_read_timeout(Some(Duration::from_secs(2)))
                .map_err(|e| e.to_string())?;
            let mut socket = tungstenite::accept(stream).map_err(|e| e.to_string())?;
            for (tag, payload, id, name) in [
                (b"SMPL", samples.as_slice(), 7_u32, "Frame"),
                (b"PSNP", props.as_slice(), 9_u32, "DrawCalls"),
            ] {
                socket
                    .send(packet(tag, payload))
                    .map_err(|e| e.to_string())?;
                assert_eq!(
                    socket
                        .read()
                        .map_err(|e| e.to_string())?
                        .to_text()
                        .map_err(|e| e.to_string())?,
                    format!("GSMP{id}")
                );
                let mut record = id.to_le_bytes().to_vec();
                record.extend((name.len() as u32).to_le_bytes());
                record.extend(name.as_bytes());
                socket
                    .send(packet(b"SSMP", &record))
                    .map_err(|e| e.to_string())?;
                socket
                    .send(packet(tag, payload))
                    .map_err(|e| e.to_string())?;
            }
            let _ = wait.recv_timeout(Duration::from_secs(2));
            Ok(())
        });
        let mut telemetry = Telemetry::default();
        telemetry.start(Some(3), None, Some(port));
        let deadline = Instant::now() + Duration::from_secs(1);
        let mut cpu = None;
        let mut draws = None;
        while Instant::now() < deadline && (cpu.is_none() || draws.is_none()) {
            let (perf, _) = telemetry.sample(Some(3));
            cpu = cpu.or(perf.cpu_time_ms);
            draws = draws.or(perf.draw_calls);
            thread::sleep(Duration::from_millis(5));
        }
        let (next, _) = telemetry.sample(Some(3));
        let _ = done.send(());
        peer.join()
            .map_err(|_| "fixture profiler peer panicked")??;
        assert_eq!(cpu, Some(1.25));
        assert_eq!(draws, Some(12));
        assert_eq!(next.cpu_time_ms, None);
        assert_eq!(next.draw_calls, None);
        Ok(())
    })
}
