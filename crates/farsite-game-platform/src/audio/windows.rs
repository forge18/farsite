//! Windows 10 (20348+) / 11 per-process WASAPI loopback capture via
//! `ActivateAudioInterfaceAsync` + `AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS`.
#![allow(unsafe_code)]

use farsite_game_adapter::AudioCapture;
use farsite_game_proto::{AudioSnapshot, DiagnosticCode, GameDiagnostic, encode_wav_pcm16};
use std::sync::mpsc;
use std::time::{Duration, Instant};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_LOOPBACK, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync,
    IActivateAudioInterfaceAsyncOperation, IActivateAudioInterfaceCompletionHandler,
    IActivateAudioInterfaceCompletionHandler_Impl, IAudioCaptureClient, IAudioClient,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{BLOB, COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{HRESULT, Interface, Result as WinResult, implement};

const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;

#[implement(IActivateAudioInterfaceCompletionHandler)]
struct LoopbackHandler {
    tx: mpsc::Sender<WinResult<IAudioClient>>,
}

impl IActivateAudioInterfaceCompletionHandler_Impl for LoopbackHandler_Impl {
    fn ActivateCompleted(
        &self,
        operation: windows_core::Ref<'_, IActivateAudioInterfaceAsyncOperation>,
    ) -> WinResult<()> {
        let Some(op) = operation.as_ref() else {
            let _ = self.tx.send(Err(windows::core::Error::from(HRESULT(-1))));
            return Ok(());
        };
        let mut hr = HRESULT(0);
        let mut unk = None;
        unsafe {
            if let Err(e) = op.GetActivateResult(&mut hr, &mut unk) {
                let _ = self.tx.send(Err(e));
                return Ok(());
            }
        }
        if hr.is_err() {
            let _ = self.tx.send(Err(windows::core::Error::from(hr)));
            return Ok(());
        }
        match unk.and_then(|u| u.cast::<IAudioClient>().ok()) {
            Some(client) => {
                let _ = self.tx.send(Ok(client));
            }
            None => {
                let _ = self.tx.send(Err(windows::core::Error::from(HRESULT(-1))));
            }
        }
        Ok(())
    }
}

pub fn capture_process_audio(pid: u32, duration_ms: u64) -> Result<AudioCapture, GameDiagnostic> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);

        let mut act = AUDIOCLIENT_ACTIVATION_PARAMS {
            ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
            Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                    TargetProcessId: pid,
                    ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                },
            },
        };

        let mut pv = PROPVARIANT::default();
        (*pv.Anonymous.Anonymous).vt = VT_BLOB;
        (*pv.Anonymous.Anonymous).Anonymous.blob = BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: (&mut act as *mut AUDIOCLIENT_ACTIVATION_PARAMS).cast(),
        };

        let (tx, rx) = mpsc::channel();
        let handler: IActivateAudioInterfaceCompletionHandler = LoopbackHandler { tx }.into();
        let _op = ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&pv),
            &handler,
        )
        .map_err(|e| {
            diag(
                DiagnosticCode::EngineError,
                format!("WASAPI ActivateAudioInterfaceAsync failed: {e}"),
            )
        })?;
        // Prevent PROPVARIANT destructor from calling CoTaskMemFree on stack `act`.
        std::mem::forget(pv);

        let client = rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| diag(DiagnosticCode::Timeout, "timed out activating WASAPI process loopback"))?
            .map_err(|e| diag(DiagnosticCode::EngineError, format!("WASAPI loopback activation: {e}")))?;

        let sample_rate = 48_000u32;
        let channels = 2u16;
        let wfx = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT,
            nChannels: channels,
            nSamplesPerSec: sample_rate,
            nAvgBytesPerSec: sample_rate * u32::from(channels) * 4,
            nBlockAlign: channels * 4,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let buffer_100ns = 2_000_000i64; // 200ms
        client
            .Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                buffer_100ns,
                0,
                &wfx,
                None,
            )
            .map_err(|e| diag(DiagnosticCode::EngineError, format!("WASAPI Initialize: {e}")))?;
        let capture: IAudioCaptureClient = client
            .GetService()
            .map_err(|e| diag(DiagnosticCode::EngineError, format!("WASAPI GetService: {e}")))?;
        client
            .Start()
            .map_err(|e| diag(DiagnosticCode::EngineError, format!("WASAPI Start: {e}")))?;

        let mut samples = Vec::new();
        let deadline = Instant::now() + Duration::from_millis(duration_ms);
        while Instant::now() < deadline {
            loop {
                let mut data_ptr = std::ptr::null_mut();
                let mut num_frames = 0u32;
                let mut flags = 0u32;
                let hr = capture.GetBuffer(&mut data_ptr, &mut num_frames, &mut flags, None, None);
                if hr.is_err() || num_frames == 0 {
                    break;
                }
                let total = (num_frames as usize) * (channels as usize);
                if (flags & 0x2) != 0 || data_ptr.is_null() {
                    // AUDCLNT_BUFFERFLAGS_SILENT
                    samples.resize(samples.len() + total, 0.0);
                } else {
                    let slice = std::slice::from_raw_parts(data_ptr as *const f32, total);
                    samples.extend_from_slice(slice);
                }
                let _ = capture.ReleaseBuffer(num_frames);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let _ = client.Stop();

        let snapshot = AudioSnapshot::from_pcm_f32(&samples, "windows_wasapi_loopback");
        let wav_bytes = Some(encode_wav_pcm16(&samples, sample_rate, channels));
        Ok(AudioCapture {
            sample_rate,
            channels,
            samples,
            wav_bytes,
            snapshot,
        })
    }
}

fn diag(code: DiagnosticCode, message: impl Into<String>) -> GameDiagnostic {
    GameDiagnostic {
        code,
        message: message.into(),
        target: None,
    }
}
