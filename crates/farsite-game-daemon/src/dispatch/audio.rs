//! Audio loopback snapshot, capture, and mute command handlers.

use super::capture::encode_base64_std;
use super::{err_resp, resolve_path};
use crate::providers::CoreProviders;
use crate::session::GameSession;
use farsite_game_adapter::AdapterDispatch;
use farsite_game_proto::{
    AudioOp, AudioSnapshot, DiagnosticCode, GameDiagnostic, GameIpcResponse, encode_wav_pcm16,
};
use serde_json::json;

pub(super) async fn collect_audio_snapshot(
    session: &mut GameSession,
    providers: &CoreProviders,
) -> Result<AudioSnapshot, GameDiagnostic> {
    let snap = match session.adapter.audio_snapshot().await? {
        AdapterDispatch::Handled(mut engine_snap) => {
            // If engine reported sources/latency without PCM metering (e.g. Godot),
            // opportunistically enrich with OS per-process audio loopback metering.
            if engine_snap.rms_db.is_none()
                && let (Some(audio_prov), Some(pid)) = (&providers.audio, session.target_pid())
                && let Ok(cap) = audio_prov.capture_process_audio(pid, 120)
            {
                let has_playing_src = engine_snap.active_sources.iter().any(|s| s.playing);
                if !cap.snapshot.silent || !has_playing_src {
                    engine_snap.rms_db = cap.snapshot.rms_db;
                    engine_snap.peak_db = cap.snapshot.peak_db;
                    engine_snap.clipping = cap.snapshot.clipping;
                    if !cap.snapshot.silent {
                        engine_snap.silent = false;
                    }
                }
            }
            engine_snap
        }
        AdapterDispatch::UseCoreDefault => {
            if let (Some(audio_prov), Some(pid)) = (&providers.audio, session.target_pid()) {
                audio_prov.capture_process_audio(pid, 150)?.snapshot
            } else {
                AudioSnapshot {
                    silent: true,
                    source: Some("unavailable".into()),
                    ..AudioSnapshot::default()
                }
            }
        }
        AdapterDispatch::Unsupported(msg) => {
            return Err(GameDiagnostic {
                code: DiagnosticCode::Unsupported,
                message: msg,
                target: None,
            });
        }
    };
    session.snapshot.telemetry.audio = Some(snap.clone());
    Ok(snap)
}

pub(super) async fn handle_audio(
    session: &mut GameSession,
    providers: &CoreProviders,
    op: &AudioOp,
    caller_cwd: Option<&str>,
) -> GameIpcResponse {
    match op {
        AudioOp::Status => {
            if let Err(diagnostic) = session.refresh_snapshot(providers).await {
                return GameIpcResponse::Error { diagnostic };
            }
            match collect_audio_snapshot(session, providers).await {
                Ok(snap) => GameIpcResponse::Json {
                    value: serde_json::to_value(&snap).unwrap_or_default(),
                },
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        AudioOp::Mute | AudioOp::Unmute => {
            let muted = matches!(op, AudioOp::Mute);
            match session.adapter.audio_set_muted(muted).await {
                Ok(AdapterDispatch::Handled(())) => {
                    if let Some(ref mut a) = session.snapshot.telemetry.audio {
                        a.muted = muted;
                    }
                    GameIpcResponse::Json {
                        value: json!({ "muted": muted }),
                    }
                }
                Ok(AdapterDispatch::UseCoreDefault) => err_resp(
                    DiagnosticCode::Unsupported,
                    "audio mute/unmute is not supported natively by this adapter",
                ),
                Ok(AdapterDispatch::Unsupported(msg)) => err_resp(DiagnosticCode::Unsupported, msg),
                Err(diagnostic) => GameIpcResponse::Error { diagnostic },
            }
        }
        AudioOp::Capture {
            duration_ms,
            out,
            base64,
        } => {
            let cap = match session.adapter.audio_capture(*duration_ms).await {
                Ok(AdapterDispatch::Handled(c)) => c,
                Ok(AdapterDispatch::UseCoreDefault) => {
                    let Some(audio_prov) = &providers.audio else {
                        return err_resp(
                            DiagnosticCode::Unsupported,
                            "no OS per-process audio capture provider configured",
                        );
                    };
                    let Some(pid) = session.target_pid() else {
                        return err_resp(
                            DiagnosticCode::Detached,
                            "no target PID available for OS audio capture fallback",
                        );
                    };
                    match audio_prov.capture_process_audio(pid, *duration_ms) {
                        Ok(c) => c,
                        Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
                    }
                }
                Ok(AdapterDispatch::Unsupported(msg)) => {
                    return err_resp(DiagnosticCode::Unsupported, msg);
                }
                Err(diagnostic) => return GameIpcResponse::Error { diagnostic },
            };
            let wav = cap
                .wav_bytes
                .unwrap_or_else(|| encode_wav_pcm16(&cap.samples, cap.sample_rate, cap.channels));
            let out_path = if let Some(raw) = out {
                let p = resolve_path(caller_cwd, raw);
                if let Err(e) = farsite_core::write_owner_only_file(&p, &wav, false) {
                    return err_resp(DiagnosticCode::EngineError, format!("write audio wav: {e}"));
                }
                Some(farsite_core::format_display_path(&p))
            } else {
                None
            };
            session.snapshot.telemetry.audio = Some(cap.snapshot.clone());
            GameIpcResponse::Json {
                value: json!({
                    "sample_rate": cap.sample_rate,
                    "channels": cap.channels,
                    "duration_ms": *duration_ms,
                    "bytes": wav.len(),
                    "out": out_path,
                    "base64": base64.then(|| encode_base64_std(&wav)),
                    "audio": cap.snapshot,
                }),
            }
        }
    }
}

