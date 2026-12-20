//! Bounded browser audio listening (`farsite listen` & inline `--listen`):
//! captures `speechSynthesis`, media captions, Web Audio / `<audio>` / `<video>` / WebRTC PCM,
//! writes 16 kHz mono 16-bit PCM WAV, and optionally runs a local STT CLI.

use crate::speech::synthesize_speech_wav;
use base64::Engine as _;
use farsite_proto::{IpcResponse, ListenOptions};
use serde::Deserialize;
use serde_json::json;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub const DEFAULT_LISTEN_DURATION_MS: u64 = 2_000;
pub const MAX_LISTEN_DURATION_MS: u64 = 30_000;
pub const MIN_LISTEN_DURATION_MS: u64 = 50;

pub fn clamp_listen_duration_ms(duration_ms: Option<u64>) -> u64 {
    duration_ms
        .unwrap_or(DEFAULT_LISTEN_DURATION_MS)
        .clamp(MIN_LISTEN_DURATION_MS, MAX_LISTEN_DURATION_MS)
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct RawListenPayload {
    #[serde(default)]
    pub speech_synthesis: Vec<serde_json::Value>,
    #[serde(default)]
    pub captions: Vec<serde_json::Value>,
    #[serde(default)]
    pub audio_events: Vec<serde_json::Value>,
    #[serde(default)]
    pub pcm_i16_b64: Option<String>,
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,
}

fn default_sample_rate() -> u32 {
    16_000
}

/// Encode raw little-endian 16-bit mono PCM bytes into a standard RIFF WAV container.
pub fn wrap_pcm_i16_as_wav(pcm_le_bytes: &[u8], sample_rate: u32) -> Vec<u8> {
    let data_len = pcm_le_bytes.len() as u32;
    let byte_rate = sample_rate * 2;
    let mut wav = Vec::with_capacity(44 + pcm_le_bytes.len());
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32.saturating_add(data_len)).to_le_bytes());
    wav.extend_from_slice(b"WAVE");
    wav.extend_from_slice(b"fmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&byte_rate.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    wav.extend_from_slice(pcm_le_bytes);
    wav
}

/// Compute RMS dBFS and whether audible non-silence energy is present.
pub fn analyze_pcm_i16(pcm_le_bytes: &[u8]) -> (f32, bool, usize) {
    let samples = pcm_le_bytes.len() / 2;
    if samples == 0 {
        return (-120.0, false, 0);
    }
    let mut sum_sq = 0.0f64;
    for chunk in pcm_le_bytes.as_chunks::<2>().0 {
        let s = i16::from_le_bytes([chunk[0], chunk[1]]) as f64 / 32768.0;
        sum_sq += s * s;
    }
    let rms = (sum_sq / samples as f64).sqrt();
    if rms <= 1e-6 {
        (-120.0, false, samples)
    } else {
        let db = (20.0 * rms.log10()) as f32;
        (db, db > -60.0, samples)
    }
}

fn resolve_in_path(bin: &str) -> Option<PathBuf> {
    #[cfg(windows)]
    let exts: &[&str] = &["", ".exe", ".cmd", ".bat"];
    #[cfg(not(windows))]
    let exts: &[&str] = &[""];

    if bin.contains('/') || bin.contains('\\') {
        for ext in exts {
            let cand = PathBuf::from(format!("{bin}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
        return None;
    }

    let path_var = std::env::var("PATH").ok()?;
    for dir in std::env::split_paths(&path_var) {
        for ext in exts {
            let cand = dir.join(format!("{bin}{ext}"));
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}

fn stt_command(bin: &Path) -> Command {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Parse an STT command template into `(program, args)` without invoking a shell (`sh -c` / `cmd /C`).
/// Rejects shell metacharacters outside quotes and shell interpreters to prevent command injection.
pub fn parse_stt_command_argv(
    template: &str,
    wav_str: &str,
) -> Result<(String, Vec<String>), String> {
    let mut tokens: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        match quote {
            Some(q) if ch == q => quote = None,
            Some(_) => cur.push(ch),
            None => match ch {
                '\'' | '"' => quote = Some(ch),
                c if c.is_whitespace() => {
                    if !cur.is_empty() {
                        tokens.push(std::mem::take(&mut cur));
                    }
                }
                ';' | '|' | '&' | '`' | '>' | '<' | '\n' | '\r' => {
                    return Err(format!(
                        "STT command rejected shell metacharacter '{ch}'; pass executable and arguments directly"
                    ));
                }
                '$' if chars.peek() == Some(&'(') => {
                    return Err(
                        "STT command rejected shell subshell '$('; pass executable and arguments directly"
                            .into(),
                    );
                }
                other => cur.push(other),
            },
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in STT command".into());
    }
    if !cur.is_empty() {
        tokens.push(cur);
    }
    if tokens.is_empty() {
        return Err("empty STT command".into());
    }
    let prog = tokens.remove(0);
    let base_prog = Path::new(&prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(&prog)
        .to_ascii_lowercase();
    if matches!(
        base_prog.as_str(),
        "sh" | "bash"
            | "zsh"
            | "dash"
            | "ksh"
            | "fish"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "powershell.exe"
            | "pwsh"
    ) {
        return Err(format!(
            "STT command rejected shell interpreter '{base_prog}'; invoke the STT binary directly"
        ));
    }
    let mut substituted = false;
    let mut args: Vec<String> = tokens
        .into_iter()
        .map(|tok| {
            if tok.contains("{wav}") {
                substituted = true;
                tok.replace("{wav}", wav_str)
            } else {
                tok
            }
        })
        .collect();
    if !substituted {
        args.push(wav_str.to_string());
    }
    Ok((prog, args))
}

/// Run an optional local STT CLI (explicit `--transcribe-cmd`, `FARSITE_STT_CMD`,
/// or auto-detected `whisper-cli` / `whisper` / `mlx_whisper`) on a WAV file.
pub fn transcribe_wav_file(
    wav_path: &Path,
    cmd_override: Option<&str>,
) -> Result<Option<String>, String> {
    let wav_str = farsite_proto::format_display_path(wav_path);

    if let Some(template) = cmd_override
        .map(str::to_string)
        .or_else(|| std::env::var("FARSITE_STT_CMD").ok())
        .filter(|s| !s.trim().is_empty())
    {
        let (prog, args) = parse_stt_command_argv(&template, &wav_str)?;
        let bin = resolve_in_path(&prog).unwrap_or_else(|| PathBuf::from(&prog));
        let out = stt_command(&bin)
            .args(&args)
            .output()
            .map_err(|e| format!("failed to run STT command '{prog}': {e}"))?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            return Err(format!("STT command failed ({}): {err}", out.status));
        }
        let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
        return Ok(if text.is_empty() { None } else { Some(text) });
    }

    if let Some(bin) = resolve_in_path("whisper-cli") {
        let out = stt_command(&bin)
            .args(["-f", &wav_str, "--no-timestamps"])
            .output()
            .map_err(|e| format!("whisper-cli failed: {e}"))?;
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if text.is_empty() { None } else { Some(text) });
        }
    }

    if let Some(bin) = resolve_in_path("mlx_whisper") {
        let out = stt_command(&bin)
            .args([&wav_str, "--output-format", "txt"])
            .output()
            .map_err(|e| format!("mlx_whisper failed: {e}"))?;
        if out.status.success() {
            let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return Ok(if text.is_empty() { None } else { Some(text) });
        }
    }

    if let Some(bin) = resolve_in_path("whisper") {
        let out_dir = std::env::temp_dir().join(format!("farsite-stt-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&out_dir);
        let out = stt_command(&bin)
            .args([
                &wav_str,
                "--output_format",
                "txt",
                "--output_dir",
                &out_dir.display().to_string(),
            ])
            .output()
            .map_err(|e| format!("whisper failed: {e}"))?;
        if out.status.success() {
            let stem = wav_path.file_stem().and_then(|s| s.to_str()).unwrap_or("audio");
            let txt_path = out_dir.join(format!("{stem}.txt"));
            let text = std::fs::read_to_string(&txt_path)
                .unwrap_or_default()
                .trim()
                .to_string();
            let _ = std::fs::remove_dir_all(&out_dir);
            return Ok(if text.is_empty() { None } else { Some(text) });
        }
    }

    Ok(None)
}

/// Process raw JS listen payload into WAV output, silence metrics, optional STT transcript,
/// and structured JSON response.
pub fn finalize_listen_payload(
    engine: &str,
    duration_ms: u64,
    raw_json: &str,
    opts: &ListenOptions,
) -> Result<serde_json::Value, String> {
    let raw: RawListenPayload = serde_json::from_str(raw_json)
        .unwrap_or_default();

    let mut transcript_parts: Vec<String> = Vec::new();
    for u in &raw.speech_synthesis {
        if let Some(t) = u.get("text").and_then(|v| v.as_str())
            && !t.trim().is_empty()
        {
            transcript_parts.push(t.trim().to_string());
        }
    }
    for c in &raw.captions {
        if let Some(t) = c.get("text").and_then(|v| v.as_str())
            && !t.trim().is_empty()
        {
            transcript_parts.push(t.trim().to_string());
        }
    }

    let pcm_bytes: Vec<u8> = raw
        .pcm_i16_b64
        .as_deref()
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64).ok())
        .unwrap_or_default();

    let (rms_db, has_sound, pcm_samples) = analyze_pcm_i16(&pcm_bytes);
    let mut synthesized_fallback = false;
    let mut wav_bytes: Option<Vec<u8>> = if !pcm_bytes.is_empty() {
        Some(wrap_pcm_i16_as_wav(&pcm_bytes, raw.sample_rate.max(8_000)))
    } else {
        None
    };

    // If `--out` or `--transcribe` was requested on a page that only used `speechSynthesis`
    // (e.g. headless browser without audio capture), synthesize a clean 16 kHz PCM WAV fallback.
    let joined_direct = transcript_parts.join(" ");
    if wav_bytes.is_none()
        && !joined_direct.is_empty()
        && (opts.out.is_some() || opts.base64 || opts.transcribe)
    {
        let tmp_wav = std::env::temp_dir().join(format!(
            "farsite-listen-synth-{}-{}.wav",
            std::process::id(),
            duration_ms
        ));
        if synthesize_speech_wav(&joined_direct, &tmp_wav).is_ok() {
            wav_bytes = std::fs::read(&tmp_wav).ok();
            synthesized_fallback = wav_bytes.is_some();
            let _ = std::fs::remove_file(&tmp_wav);
        }
    }

    let mut saved_path: Option<PathBuf> = None;
    let mut temp_stt_path: Option<PathBuf> = None;
    if let Some(ref bytes) = wav_bytes {
        if let Some(ref out_str) = opts.out {
            let p = farsite_proto::normalize_os_path(out_str);
            if let Some(parent) = p.parent()
                && !parent.as_os_str().is_empty()
            {
                let _ = std::fs::create_dir_all(parent);
            }
            std::fs::write(&p, bytes)
                .map_err(|e| format!("failed to write WAV to {}: {e}", p.display()))?;
            saved_path = Some(p);
        } else if opts.transcribe {
            let p = std::env::temp_dir().join(format!(
                "farsite-listen-stt-{}.wav",
                std::process::id()
            ));
            let _ = std::fs::write(&p, bytes);
            temp_stt_path = Some(p);
        }
    }

    let mut stt_transcript: Option<String> = None;
    let mut stt_note: Option<String> = None;
    if opts.transcribe {
        let wav_for_stt = saved_path.as_deref().or(temp_stt_path.as_deref());
        if let Some(path) = wav_for_stt {
            match transcribe_wav_file(path, opts.transcribe_cmd.as_deref()) {
                Ok(Some(text)) => {
                    stt_transcript = Some(text.clone());
                    if !transcript_parts.iter().any(|p| p == &text) {
                        transcript_parts.push(text);
                    }
                }
                Ok(None) => {
                    stt_note = Some(
                        "no local STT binary found (install whisper-cli/whisper/mlx_whisper or pass --transcribe-cmd)".into(),
                    );
                }
                Err(e) => {
                    stt_note = Some(e);
                }
            }
        }
    }
    if let Some(tmp) = temp_stt_path {
        let _ = std::fs::remove_file(tmp);
    }

    let combined_transcript = transcript_parts.join(" ");
    let mut out = json!({
        "engine": engine,
        "duration_ms": duration_ms,
        "sample_rate": raw.sample_rate,
        "pcm_samples": pcm_samples,
        "has_sound": has_sound,
        "has_measured_audio": pcm_samples > 0,
        "has_speech_metadata": !raw.speech_synthesis.is_empty() || !raw.captions.is_empty(),
        "synthesized_fallback": synthesized_fallback,
        "rms_db": (rms_db * 10.0).round() / 10.0,
        "speech_synthesis": raw.speech_synthesis,
        "captions": raw.captions,
        "audio_events": raw.audio_events,
        "transcript": combined_transcript,
    });

    if let Some(ref stt) = stt_transcript {
        out["stt_transcript"] = json!(stt);
    }
    if let Some(ref note) = stt_note {
        out["stt_note"] = json!(note);
    }
    if let Some(ref p) = saved_path {
        out["wav_path"] = json!(farsite_proto::format_display_path(p));
    }
    if let Some(ref bytes) = wav_bytes {
        out["wav_bytes"] = json!(bytes.len());
        if opts.base64 {
            let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
            out["wav_data_uri"] = json!(format!("data:audio/wav;base64,{b64}"));
        }
    }

    Ok(out)
}

/// Attach a listen payload to any non-error `IpcResponse`.
pub fn attach_listen_to_response(resp: IpcResponse, listen: serde_json::Value) -> IpcResponse {
    match resp {
        IpcResponse::Error { .. } => resp,
        IpcResponse::Json { mut value } => {
            if let Some(obj) = value.as_object_mut() {
                obj.insert("listen".into(), listen);
                IpcResponse::Json { value }
            } else {
                IpcResponse::Json {
                    value: json!({ "result": value, "listen": listen }),
                }
            }
        }
        IpcResponse::Map(map) => {
            let text = map.format_compact();
            IpcResponse::Json {
                value: json!({ "result": map, "text": text, "listen": listen }),
            }
        }
        IpcResponse::Zoom(view) => {
            let text = view.format_compact();
            IpcResponse::Json {
                value: json!({ "result": view, "text": text, "listen": listen }),
            }
        }
        IpcResponse::Diff { diff, diagnostic } => {
            let text = diff.format_compact();
            IpcResponse::Json {
                value: json!({ "result": diff, "diagnostic": diagnostic, "text": text, "listen": listen }),
            }
        }
        IpcResponse::Text { content } => IpcResponse::Json {
            value: json!({ "text": content, "listen": listen }),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_metadata_is_not_measured_sound() {
        let result = finalize_listen_payload(
            "chrome",
            50,
            r#"{"speech_synthesis":[{"text":"Hello"}]}"#,
            &ListenOptions::default(),
        ).unwrap();
        assert_eq!(result["has_sound"], false);
        assert_eq!(result["has_measured_audio"], false);
        assert_eq!(result["has_speech_metadata"], true);
        assert_eq!(result["synthesized_fallback"], false);
    }

    #[test]
    fn parse_stt_command_preserves_quoted_windows_paths_and_blocks_shells() {
        let (prog, args) = parse_stt_command_argv(
            r#""C:\Program Files\Whisper\whisper.cmd" --file {wav}"#,
            r"C:\Users\test dir\clip.wav",
        )
        .unwrap();
        assert_eq!(prog, r"C:\Program Files\Whisper\whisper.cmd");
        assert_eq!(args, vec!["--file", r"C:\Users\test dir\clip.wav"]);
        assert!(parse_stt_command_argv("cmd.exe /C echo hi", "a.wav").is_err());
        assert!(parse_stt_command_argv("whisper {wav} && whoami", "a.wav").is_err());
    }
}
