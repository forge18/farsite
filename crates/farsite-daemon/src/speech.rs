//! Synthetic voice-input helpers: `SpeechRecognition` JS dispatch + cross-OS
//! 16 kHz 16-bit mono PCM WAV generator for Chrome `--use-file-for-fake-audio-capture`.

use std::path::{Path, PathBuf};

/// Build the JS snippet that emits a transcript into active (or next-started) `SpeechRecognition` instances.
pub fn build_speech_emit_js(
    transcript: &str,
    interim: bool,
    confidence: f32,
    lang: Option<&str>,
) -> String {
    let t = serde_json::to_string(transcript).unwrap_or_else(|_| "\"\"".into());
    let l = match lang {
        Some(s) => serde_json::to_string(s).unwrap_or_else(|_| "null".into()),
        None => "null".to_string(),
    };
    let conf = confidence.clamp(0.0, 1.0);
    format!(
        "typeof globalThis.__farsiteEmitSpeech === 'function' ? globalThis.__farsiteEmitSpeech({t}, {interim}, {conf}, {l}) : 0"
    )
}

/// Synthesize a 16 kHz 16-bit mono PCM `.wav` file for Chrome's `--use-file-for-fake-audio-capture`.
/// Uses OS TTS (`say` on macOS, `espeak`/`espeak-ng` on Linux) when available, and falls back to
/// a valid pure-Rust modulated PCM WAV so tests never fail in headless containers.
pub fn synthesize_speech_wav(text: &str, out_path: &Path) -> Result<PathBuf, String> {
    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    #[cfg(target_os = "macos")]
    {
        if std::process::Command::new("say")
            .args([
                "-o",
                &out_path.display().to_string(),
                "--data-format=LEI16@16000",
                "--file-format=WAVE",
                "--",
                text,
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
            && out_path.is_file()
        {
            return Ok(out_path.to_path_buf());
        }
    }

    #[cfg(target_os = "linux")]
    {
        for bin in ["espeak-ng", "espeak"] {
            if std::process::Command::new(bin)
                .args(["-w", &out_path.display().to_string(), "--", text])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
                && out_path.is_file()
            {
                return Ok(out_path.to_path_buf());
            }
        }
    }

    // Pure-Rust fallback: write a valid 0.5s 16 kHz 16-bit mono PCM WAV containing a speech-band tone.
    write_fallback_pcm_wav(out_path, text)?;
    Ok(out_path.to_path_buf())
}

fn write_fallback_pcm_wav(out_path: &Path, text: &str) -> Result<(), String> {
    let sample_rate: u32 = 16_000;
    let duration_samples: usize = ((text.len().clamp(4, 40) as f32 * 0.04) * sample_rate as f32) as usize;
    let data_bytes = (duration_samples * 2) as u32;
    let mut buf = Vec::with_capacity(44 + data_bytes as usize);

    // RIFF header
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    // fmt chunk (PCM = 1, mono = 1, 16-bit)
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&sample_rate.to_le_bytes());
    buf.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    // data chunk
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());

    let bytes = text.as_bytes();
    for i in 0..duration_samples {
        let ch = bytes[i % bytes.len().max(1)] as f32;
        let freq = 220.0 + (ch % 40.0) * 8.0;
        let t = i as f32 / sample_rate as f32;
        let sample = ((2.0 * std::f32::consts::PI * freq * t).sin() * 6000.0) as i16;
        buf.extend_from_slice(&sample.to_le_bytes());
    }

    std::fs::write(out_path, buf).map_err(|e| format!("write WAV '{}': {e}", out_path.display()))
}
