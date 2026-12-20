use crate::common::{SessionGuard, shared_daemon};
use farsite_proto::EngineKind;
use farsite_proto::{
    ActionOp, FindQuery, IpcCommand, IpcRequest, IpcResponse, RequestOptions,
};
use farsite_testkit::TestSandbox;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

async fn spawn_voice_page() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let html = r#"<!doctype html><html><head><title>Voice Search</title></head><body>
        <main>
            <input id="q" type="text" placeholder="Speak to search" />
            <button id="mic">Start Voice</button>
            <div id="status">idle</div>
        </main>
        <script>
            document.getElementById('mic').addEventListener('click', () => {
                const SR = window.SpeechRecognition || window.webkitSpeechRecognition;
                const rec = new SR();
                rec.onstart = () => { document.getElementById('status').textContent = 'listening'; };
                rec.onresult = (ev) => {
                    const text = ev.results[0][0].transcript;
                    document.getElementById('q').value = text;
                    document.getElementById('status').textContent = 'heard:' + text;
                };
                rec.start();
            });
        </script>
    </body></html>"#;

    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf).await;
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

fn req(session: &str, opts: RequestOptions, command: IpcCommand) -> IpcRequest {
    IpcRequest {
        options: RequestOptions {
            session: Some(session.into()),
            ..opts
        },
        command,
    }
}

async fn open_voice_recognition(opts: &RequestOptions) -> SessionGuard {
    let base = spawn_voice_page().await;
    let mut state = shared_daemon("speech-chrome").await;
    let open = state
        .handle_request(req(
            "voice-chrome",
            opts.clone(),
            IpcCommand::Open {
                url: format!("{base}/"),
                headed: false,
            },
        ))
        .await;
    assert!(matches!(open, IpcResponse::Map(_)));

    let IpcResponse::Json { value: found } = state
        .handle_request(req(
            "voice-chrome",
            opts.clone(),
            IpcCommand::Find(FindQuery {
                query: "start voice".into(),
                role: Some("button".into()),
                region: None,
                limit: 2, ..FindQuery::default() }),
        ))
        .await
    else {
        panic!("expected Find");
    };
    let mic_ref = found["hits"][0]["ref"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();

    let _ = state
        .handle_request(req(
            "voice-chrome",
            opts.clone(),
            IpcCommand::Act {
                target: mic_ref,
                action: ActionOp::Click { modifiers: vec![], force: false, trial: false, button: None, click_count: None },
                adaptive_key: None,
            },
        ))
        .await;

    state
}

async fn deliver_synthesized_speech(state: &mut SessionGuard, wav_str: String) -> farsite_proto::SemanticDiff {
    let IpcResponse::Diff { diff, .. } = state
        .handle_request(req(
            "voice-chrome",
            RequestOptions::default(),
            IpcCommand::Speech {
                transcript: "flights to tokyo".into(),
                interim: false,
                confidence: 0.96,
                lang: Some("en-US".into()),
                wav_out: Some(wav_str),
            },
        ))
        .await
    else {
        panic!("expected Diff from speech");
    };
    assert!(!diff.no_effect);

    diff
}

#[tokio::test]
async fn speech_mimic_delivers_transcript_on_chrome() {
    let sandbox = TestSandbox::new("speech-chrome");
    let wav_path = sandbox.file("speech.wav");
    let mut state = open_voice_recognition(&RequestOptions::default()).await;
    let diff = deliver_synthesized_speech(&mut state, wav_path.display().to_string()).await;
    assert!(!diff.no_effect);

    let IpcResponse::Text { content: heard } = state
        .handle_request(req(
            "voice-chrome",
            RequestOptions::default(),
            IpcCommand::Eval {
                expression: "document.getElementById('q').value + '|' + document.getElementById('status').textContent".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(heard, "flights to tokyo|heard:flights to tokyo");
}

#[tokio::test]
async fn speech_mimic_synthesizes_valid_wav_on_chrome() {
    let sandbox = TestSandbox::new("speech-chrome");
    let wav_path = sandbox.file("speech.wav");
    let mut state = open_voice_recognition(&RequestOptions::default()).await;
    let diff = deliver_synthesized_speech(&mut state, wav_path.display().to_string()).await;
    assert!(!diff.no_effect);

    // Verify synthesized WAV header is genuine RIFF WAVE
    let wav_bytes = std::fs::read(&wav_path).unwrap();
    assert!(wav_bytes.len() > 44);
    assert_eq!(&wav_bytes[0..4], b"RIFF");
    assert_eq!(&wav_bytes[8..12], b"WAVE");
}

async fn open_fake_audio_recognition(sandbox: &TestSandbox) -> (SessionGuard, RequestOptions) {
    let wav_path = sandbox.file("fake-mic.wav");
    farsite_daemon::speech::synthesize_speech_wav("book hotel", &wav_path).unwrap();
    let wav_str = wav_path.display().to_string();

    let chrome_opts = RequestOptions {
        engine: EngineKind::Chrome,
        fake_audio: Some(wav_str),
        ..Default::default()
    };
    let mut state = open_voice_recognition(&chrome_opts).await;
    let _ = state
        .handle_request(req(
            "voice-chrome",
            chrome_opts.clone(),
            IpcCommand::Speech {
                transcript: "book hotel".into(),
                interim: false,
                confidence: 0.99,
                lang: None,
                wav_out: None,
            },
        ))
        .await;

    (state, chrome_opts)
}

#[tokio::test]
async fn speech_mimic_with_fake_audio_delivers_transcript() {
    let sandbox = TestSandbox::new("speech-chrome");
    let (mut state, chrome_opts) = open_fake_audio_recognition(&sandbox).await;
    let IpcResponse::Text { content: c_heard } = state
        .handle_request(req(
            "voice-chrome",
            chrome_opts.clone(),
            IpcCommand::Eval {
                expression: "document.getElementById('q').value".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(c_heard, "book hotel");
}

#[tokio::test]
async fn speech_fake_audio_exposes_microphone_track() {
    let sandbox = TestSandbox::new("speech-chrome");
    let (mut state, chrome_opts) = open_fake_audio_recognition(&sandbox).await;
    let IpcResponse::Text { content: tracks } = state
        .handle_request(req(
            "voice-chrome",
            chrome_opts,
            IpcCommand::Eval {
                expression: "navigator.mediaDevices.getUserMedia({ audio: true }).then(s => { const n = s.getAudioTracks().length; s.getTracks().forEach(t => t.stop()); return String(n); })".into(),
            },
        ))
        .await
    else {
        panic!("expected Text");
    };
    assert_eq!(tracks, "1");
}
