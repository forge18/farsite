//! Cross-OS per-process audio loopback capture provider (zero injection):
//! - macOS 14.2+: CoreAudio `AudioHardwareCreateProcessTap`
//! - Windows 10 (20348+) / 11: WASAPI Process Loopback (`AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`)
//! - Linux: PipeWire (`pw-record`) / PulseAudio (`pactl` + `parec`) per-PID monitor

use farsite_game_adapter::AudioCapture;
use farsite_game_proto::GameDiagnostic;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "windows")]
mod windows;
#[cfg(target_os = "linux")]
mod linux;

/// Host OS per-process audio loopback provider (used when engine-native PCM capture is unavailable).
pub trait AudioCaptureProvider: Send + Sync {
    fn capture_process_audio(
        &self,
        pid: u32,
        duration_ms: u64,
    ) -> Result<AudioCapture, GameDiagnostic>;
}

/// Default native OS audio loopback provider for the current platform.
pub struct NativeAudioCaptureProvider;

impl AudioCaptureProvider for NativeAudioCaptureProvider {
    fn capture_process_audio(
        &self,
        pid: u32,
        duration_ms: u64,
    ) -> Result<AudioCapture, GameDiagnostic> {
        let clamped_ms = duration_ms.clamp(50, 10_000);
        #[cfg(target_os = "macos")]
        {
            macos::capture_process_audio(pid, clamped_ms)
        }
        #[cfg(target_os = "windows")]
        {
            windows::capture_process_audio(pid, clamped_ms)
        }
        #[cfg(target_os = "linux")]
        {
            linux::capture_process_audio(pid, clamped_ms)
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
        {
            let _ = (pid, clamped_ms);
            Err(GameDiagnostic {
                code: farsite_game_proto::DiagnosticCode::Unsupported,
                message: "OS per-process audio loopback is unsupported on this platform".into(),
                target: None,
            })
        }
    }
}
