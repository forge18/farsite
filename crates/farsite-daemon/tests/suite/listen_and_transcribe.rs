use crate::common::shared_daemon;
use farsite_daemon::listen::{analyze_pcm_i16, wrap_pcm_i16_as_wav};
use farsite_proto::EngineKind;
use farsite_proto::{
    ActionOp, FindQuery, IpcCommand, IpcRequest, IpcResponse, ListenOptions, RequestOptions,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn stt_echo_cmd(sandbox: &TestSandbox, prefix: &str) -> String {
    if cfg!(windows) {
        let stub = sandbox.file(&format!("stt-stub-{prefix}.cmd"));
        std::fs::write(&stub, format!("@echo off\r\necho {prefix}:%~1\r\n")).unwrap();
        format!("\"{}\" {{wav}}", stub.display())
    } else {
        format!("echo {prefix}:{{wav}}")
    }
}

async fn start_audio_test_server() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let _ = stream.read(&mut buf).await;
                let html = r#"<!doctype html>
<html>
<head><title>Audio Agent Test</title></head>
<body>
  <main>
    <h1>Voice Output Page</h1>
    <button id="speak">Speak Reply</button>
    <button id="tone">Play WebAudio Tone</button>
  </main>
  <script>
    document.getElementById('speak').addEventListener('click', () => {
      speechSynthesis.speak(new SpeechSynthesisUtterance('Order confirmed'));
      new Audio('/chime.mp3').play();
      setTimeout(() => {
        speechSynthesis.speak(new SpeechSynthesisUtterance('Arriving tomorrow'));
      }, 80);
    });
    document.getElementById('tone').addEventListener('click', () => {
      speechSynthesis.speak(new SpeechSynthesisUtterance('Beep ready'));
      const Ctx = window.AudioContext || window.webkitAudioContext;
      if (Ctx) {
        const ctx = new Ctx();
        if (ctx.state === 'suspended') ctx.resume();
        const osc = ctx.createOscillator();
        const gain = ctx.createGain();
        osc.frequency.value = 440;
        gain.gain.value = 0.4;
        osc.connect(gain);
        gain.connect(ctx.destination);
        osc.start();
        setTimeout(() => { try { osc.stop(); } catch (_) {} }, 350);
      }
    });
  </script>
</body>
</html>"#;
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    html.len(),
                    html
                );
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[test]
fn wav_wrapper_and_silence_analyzer_work() {
    let silent = vec![0u8; 3200];
    let (db_s, has_s, count_s) = analyze_pcm_i16(&silent);
    assert!(!has_s);
    assert!(db_s <= -60.0);
    assert_eq!(count_s, 1600);

    let mut tone = Vec::with_capacity(3200);
    for i in 0..1600 {
        let t = i as f32 / 16_000.0;
        let sample = ((2.0 * std::f32::consts::PI * 440.0 * t).sin() * 12_000.0) as i16;
        tone.extend_from_slice(&sample.to_le_bytes());
    }
    let (db_t, has_t, count_t) = analyze_pcm_i16(&tone);
    assert!(has_t);
    assert!(db_t > -20.0);
    assert_eq!(count_t, 1600);

    let wav = wrap_pcm_i16_as_wav(&tone, 16_000);
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert_eq!(wav.len(), 44 + tone.len());
}

fn session_options(engine: Option<EngineKind>) -> RequestOptions {
    let mut opts = RequestOptions {
        session: Some("listen-chrome".into()),
        ..Default::default()
    };
    if let Some(engine) = engine {
        opts.engine = engine;
    }
    opts
}

async fn open_audio_session(
    engine: Option<EngineKind>,
) -> (TestSandbox, crate::common::SessionGuard) {
    let sandbox = TestSandbox::new("listen-chrome");
    let base = start_audio_test_server().await;
    let mut state = shared_daemon("listen-chrome").await;
    let _ = state
        .handle_request(IpcRequest {
            options: session_options(engine),
            command: IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
        })
        .await;
    (sandbox, state)
}

async fn find_audio_button(
    state: &mut crate::common::SessionGuard,
    query: &str,
    engine: Option<EngineKind>,
) -> farsite_proto::SnapshotRef {
    let IpcResponse::Json { value } = state
        .handle_request(IpcRequest {
            options: session_options(engine),
            command: IpcCommand::Find(FindQuery {
                query: query.into(),
                role: Some("button".into()),
                region: None,
                limit: 3,
                ..FindQuery::default()
            }),
        })
        .await
    else {
        panic!("expected audio button find response");
    };
    value["hits"][0]["ref"].as_str().unwrap().parse().unwrap()
}

async fn click_and_listen(
    state: &mut crate::common::SessionGuard,
    sandbox: &TestSandbox,
    target: farsite_proto::SnapshotRef,
    file_name: &str,
    duration_ms: u64,
    stt_prefix: &str,
    engine: Option<EngineKind>,
) -> (serde_json::Value, std::path::PathBuf) {
    let wav = sandbox.file(file_name);
    let mut options = session_options(engine);
    options.listen = Some(ListenOptions {
        duration_ms: Some(duration_ms),
        out: Some(wav.display().to_string()),
        base64: false,
        transcribe: true,
        transcribe_cmd: Some(stt_echo_cmd(sandbox, stt_prefix)),
    });
    let response = state
        .handle_request(IpcRequest {
            options,
            command: IpcCommand::Act {
                target,
                action: ActionOp::Click {
                    modifiers: vec![],
                    force: false,
                    trial: false,
                    button: None,
                    click_count: None,
                },
                adaptive_key: None,
            },
        })
        .await;
    let IpcResponse::Json { value } = response else {
        panic!("expected Json response with listen payload, got: {response:?}");
    };
    (value, wav)
}

#[tokio::test]
async fn inline_listen_captures_speech_audio_and_custom_stt() {
    let (sandbox, mut state) = open_audio_session(None).await;
    let speak_ref = find_audio_button(&mut state, "speak reply", None).await;
    let (value, chrome_wav) = click_and_listen(
        &mut state,
        &sandbox,
        speak_ref,
        "chrome-reply.wav",
        220,
        "STT_CUSTOM_OK",
        None,
    )
    .await;
    let listen = &value["listen"];
    assert_eq!(listen["engine"], "chrome");
    assert_eq!(listen["has_speech_metadata"], true);
    assert!(
        listen["has_measured_audio"] == true || listen["synthesized_fallback"] == true,
        "expected captured PCM or synthesized WAV fallback, got: {listen}"
    );
    assert_eq!(listen["speech_synthesis"].as_array().unwrap().len(), 2);
    assert_eq!(listen["audio_events"].as_array().unwrap().len(), 1);
    let stt_str = listen["stt_transcript"].as_str().unwrap();
    assert!(
        stt_str.starts_with("STT_CUSTOM_OK:") && stt_str.contains("chrome-reply.wav"),
        "stt_transcript: {stt_str}"
    );
    let transcript = listen["transcript"].as_str().unwrap();
    assert!(
        transcript.contains("Order confirmed"),
        "transcript: {transcript}"
    );
    assert!(
        transcript.contains("Arriving tomorrow"),
        "transcript: {transcript}"
    );
    let wav_bytes = std::fs::read(&chrome_wav).unwrap();
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
}

#[tokio::test]
async fn standalone_listen_captures_only_fresh_speech() {
    let (sandbox, mut state) = open_audio_session(None).await;
    let speak_ref = find_audio_button(&mut state, "speak reply", None).await;
    let _ = click_and_listen(
        &mut state,
        &sandbox,
        speak_ref,
        "chrome-reply.wav",
        220,
        "STT_CUSTOM_OK",
        None,
    )
    .await;
    let _ = state
        .handle_request(IpcRequest {
            options: session_options(None),
            command: IpcCommand::Eval {
                expression:
                    "speechSynthesis.speak(new SpeechSynthesisUtterance('Standalone ping'))".into(),
            },
        })
        .await;
    let IpcResponse::Json { value } = state
        .handle_request(IpcRequest {
            options: session_options(None),
            command: IpcCommand::Listen(ListenOptions {
                duration_ms: Some(80),
                out: None,
                base64: true,
                transcribe: false,
                transcribe_cmd: None,
            }),
        })
        .await
    else {
        panic!("expected standalone listen response");
    };
    assert_eq!(value["transcript"], "Standalone ping");
    assert!(
        value["wav_data_uri"]
            .as_str()
            .unwrap()
            .starts_with("data:audio/wav;base64,")
    );
}

async fn capture_webaudio_tone() -> (TestSandbox, serde_json::Value, std::path::PathBuf) {
    let (sandbox, mut state) = open_audio_session(Some(EngineKind::Chrome)).await;
    let tone_ref =
        find_audio_button(&mut state, "play webaudio tone", Some(EngineKind::Chrome)).await;
    let (value, wav) = click_and_listen(
        &mut state,
        &sandbox,
        tone_ref,
        "chrome-tone.wav",
        450,
        "CHROME_VOICE_OK",
        Some(EngineKind::Chrome),
    )
    .await;
    (sandbox, value, wav)
}

#[tokio::test]
async fn webaudio_listen_reports_pcm_sound_and_stt() {
    let (_sandbox, value, _) = capture_webaudio_tone().await;
    let listen = &value["listen"];
    assert_eq!(listen["engine"], "chrome");
    assert_eq!(listen["has_sound"], true);
    assert!(
        listen["pcm_samples"].as_u64().unwrap() > 1000,
        "expected real WebAudio PCM samples from Chrome, got: {listen}"
    );
    assert!(
        listen["rms_db"].as_f64().unwrap() > -30.0,
        "expected audible 440Hz tone RMS, got: {listen}"
    );
    let stt = listen["stt_transcript"].as_str().unwrap();
    assert!(
        stt.starts_with("CHROME_VOICE_OK:") && stt.contains("chrome-tone.wav"),
        "chr_stt: {stt}"
    );
    assert!(
        listen["transcript"]
            .as_str()
            .unwrap()
            .contains("Beep ready")
    );
}

#[tokio::test]
async fn webaudio_listen_writes_valid_wav_output() {
    let (_sandbox, _, wav_path) = capture_webaudio_tone().await;
    let wav = std::fs::read(&wav_path).unwrap();
    assert_eq!(&wav[0..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");
    assert!(wav.len() > 2000);
}
