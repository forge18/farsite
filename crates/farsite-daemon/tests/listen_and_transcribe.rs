#[cfg(feature = "live-chrome")]
use farsite_cdp::find_chrome_binary;
use farsite_daemon::listen::{analyze_pcm_i16, wrap_pcm_i16_as_wav};
use farsite_daemon::{DaemonConfig, DaemonState};
#[cfg(feature = "live-chrome")]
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

#[tokio::test]
async fn listen_captures_speech_audio_and_stt_on_chrome() {
    let sandbox = TestSandbox::new("listen-chrome");
    let base = start_audio_test_server().await;
    let url = format!("{base}/");
    let mut state = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    });
    let tmp_dir = sandbox.path();

    // 1. Chrome: open + inline `act click --listen` + custom STT command
    let _ = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                ..Default::default()
            },
            command: IpcCommand::Open {
                url: url.clone(),
                headed: false,
            },
        })
        .await;

    let IpcResponse::Json { value: fv } = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                ..Default::default()
            },
            command: IpcCommand::Find(FindQuery {
                query: "speak reply".into(),
                role: Some("button".into()),
                region: None,
                limit: 3, ..FindQuery::default() }),
        })
        .await
    else {
        panic!("expected find response");
    };
    let speak_ref = fv["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    let chrome_wav = tmp_dir.join("chrome-reply.wav");
    let act_resp = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                listen: Some(ListenOptions {
                    duration_ms: Some(220),
                    out: Some(chrome_wav.display().to_string()),
                    base64: false,
                    transcribe: true,
                    transcribe_cmd: Some(stt_echo_cmd(&sandbox, "STT_CUSTOM_OK")),
                }),
                ..Default::default()
            },
            command: IpcCommand::Act {
                target: speak_ref,
                action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None },
                adaptive_key: None,
            },
        })
        .await;
    let IpcResponse::Json { value: av } = act_resp else {
        panic!("expected Json response with listen payload, got: {act_resp:?}");
    };
    let listen = &av["listen"];
    assert_eq!(listen["engine"], "chrome");
    assert_eq!(listen["has_sound"], true);
    assert_eq!(listen["speech_synthesis"].as_array().unwrap().len(), 2);
    assert_eq!(listen["audio_events"].as_array().unwrap().len(), 1);
    let stt_str = listen["stt_transcript"].as_str().unwrap();
    assert!(
        stt_str.starts_with("STT_CUSTOM_OK:") && stt_str.contains("chrome-reply.wav"),
        "stt_transcript: {stt_str}"
    );
    let transcript = listen["transcript"].as_str().unwrap();
    assert!(transcript.contains("Order confirmed"), "transcript: {transcript}");
    assert!(transcript.contains("Arriving tomorrow"), "transcript: {transcript}");
    let wav_bytes = std::fs::read(&chrome_wav).unwrap();
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");

    // 2. Standalone `farsite listen` captures fresh utterances without repeating old ones
    let _ = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                ..Default::default()
            },
            command: IpcCommand::Eval {
                expression: "speechSynthesis.speak(new SpeechSynthesisUtterance('Standalone ping'))"
                    .into(),
            },
        })
        .await;

    let IpcResponse::Json { value: sv } = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                ..Default::default()
            },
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
    assert_eq!(sv["transcript"], "Standalone ping");
    assert!(
        sv["wav_data_uri"]
            .as_str()
            .unwrap()
            .starts_with("data:audio/wav;base64,")
    );
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn listen_captures_webaudio_pcm_speech_and_stt_on_live_chrome() {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome enabled but no Chrome binary found"
    );
    let sandbox = TestSandbox::new("listen-chrome");
    let base = start_audio_test_server().await;
    let url = format!("{base}/");
    let mut state = DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    });

    let _ = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                engine: EngineKind::Chrome,
                ..Default::default()
            },
            command: IpcCommand::Open {
                url: url.clone(),
                headed: false,
            },
        })
        .await;

    let IpcResponse::Json { value: cfv } = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                engine: EngineKind::Chrome,
                ..Default::default()
            },
            command: IpcCommand::Find(FindQuery {
                query: "play webaudio tone".into(),
                role: Some("button".into()),
                region: None,
                limit: 3, ..FindQuery::default() }),
        })
        .await
    else {
        panic!("expected chrome find response");
    };
    let tone_ref = cfv["hits"][0]["ref"].as_str().unwrap().parse().unwrap();

    let chrome_wav = sandbox.file("chrome-tone.wav");
    let chr_act = state
        .handle_request(IpcRequest {
            options: RequestOptions {
                session: Some("listen-chrome".into()),
                engine: EngineKind::Chrome,
                listen: Some(ListenOptions {
                    duration_ms: Some(450),
                    out: Some(chrome_wav.display().to_string()),
                    base64: false,
                    transcribe: true,
                    transcribe_cmd: Some(stt_echo_cmd(&sandbox, "CHROME_VOICE_OK")),
                }),
                ..Default::default()
            },
            command: IpcCommand::Act {
                target: tone_ref,
                action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None },
                adaptive_key: None,
            },
        })
        .await;
    let IpcResponse::Json { value: cav } = chr_act else {
        panic!("expected chrome listen response, got: {chr_act:?}");
    };
    let cl = &cav["listen"];
    assert_eq!(cl["engine"], "chrome");
    assert_eq!(cl["has_sound"], true);
    assert!(
        cl["pcm_samples"].as_u64().unwrap() > 1000,
        "expected real WebAudio PCM samples from Chrome, got: {cl}"
    );
    assert!(
        cl["rms_db"].as_f64().unwrap() > -30.0,
        "expected audible 440Hz tone RMS, got: {cl}"
    );
    let chr_stt = cl["stt_transcript"].as_str().unwrap();
    assert!(
        chr_stt.starts_with("CHROME_VOICE_OK:") && chr_stt.contains("chrome-tone.wav"),
        "chr_stt: {chr_stt}"
    );
    assert!(cl["transcript"].as_str().unwrap().contains("Beep ready"));
    let cwav = std::fs::read(&chrome_wav).unwrap();
    assert_eq!(&cwav[0..4], b"RIFF");
    assert_eq!(&cwav[8..12], b"WAVE");
    assert!(cwav.len() > 2000);

    state.shutdown().await;
}
