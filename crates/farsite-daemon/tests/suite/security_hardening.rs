//! Positive & negative security regression tests covering all 7 `security-review` findings
//! (IPC permissions/auth, STT/TTS command & arg injection, vault CSPRNG & `--dry-run` redaction,
//! `HttpPolicy` 3xx redirect SSRF & WebKit enforcement, and origin-scoped `--http-auth` / redaction).


use crate::common::{assert_owner_only, shared_daemon};
use farsite_daemon::guardrails::check_snapshot_action_guardrail;
use farsite_daemon::listen::parse_stt_command_argv;
use farsite_daemon::speech::synthesize_speech_wav;
use farsite_daemon::vault::{vault_resolve_secret, vault_set};
use farsite_daemon::{DaemonConfig, DaemonServer, default_socket_path, ipc::WireRequest};
use farsite_net::{NetClient, NetError, NetTransportConfig};
use farsite_proto::{
    ActionOp, DiagnosticCode, EngineKind, HttpPolicy, IpcCommand, IpcRequest, IpcResponse, NetOp,
    PageSnapshot, RawNode, RequestOptions, SnapshotRef, VaultOp,
};
use farsite_testkit::TestSandbox;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use std::io::{BufRead, BufReader, Write};

async fn spawn_http_server(
    handler: impl Fn(String, String) -> String + Send + Sync + 'static,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handler = Arc::new(handler);
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let h = Arc::clone(&handler);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                let raw = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = raw
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/")
                    .to_string();
                let resp = h(path, raw);
                let _ = stream.write_all(resp.as_bytes()).await;
            });
        }
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn ipc_socket_permissions_and_stt_command_injection_guard() {
    // Positive: reject shell metacharacters and shell interpreters in STT commands.
    assert!(parse_stt_command_argv("whisper; id", "a.wav").is_err());
    assert!(parse_stt_command_argv("whisper | cat", "a.wav").is_err());
    assert!(parse_stt_command_argv("whisper $(whoami)", "a.wav").is_err());
    assert!(parse_stt_command_argv("sh -c 'echo pwn'", "a.wav").is_err());
    assert!(parse_stt_command_argv("cmd.exe /C whoami", "a.wav").is_err());

    // Negative: safe direct executable + literal WAV path (even with single quote) parses cleanly.
    let (prog, args) = parse_stt_command_argv("echo STT:{wav}", "o'reilly;id.wav").unwrap();
    assert_eq!(prog, "echo");
    assert_eq!(args, vec!["STT:o'reilly;id.wav"]);

    // Default socket lives under user cache dir (`run/`), never world-shared temp dir.
    let def_sock = default_socket_path();
    assert!(def_sock.to_string_lossy().contains("farsite-daemon.sock"));

    let sb = TestSandbox::new("sec_ipc_perms");
    let sock = sb.path().join("daemon.sock");
    let cfg = DaemonConfig {
        runtime_dir: Some(sb.path().join("runtime")),
        ..DaemonConfig::default()
    };
    let server = DaemonServer::start(&sock, cfg).await.unwrap();
    assert_owner_only(&sock);
    drop(server);
}

#[test]
fn tts_blocks_flag_injection_from_untrusted_speech() {
    let sb = TestSandbox::new("sec_tts_arg_inject");
    // Positive: leading `-f<path>` must be treated as literal speech text, not an input-file flag.
    let out_flag = sb.path().join("flag_text.wav");
    synthesize_speech_wav("-f/nonexistent_farsite_security_probe", &out_flag).unwrap();
    let bytes = std::fs::read(&out_flag).unwrap();
    assert!(bytes.len() > 44 && &bytes[0..4] == b"RIFF");

    // Negative: normal speech text still produces a valid RIFF WAV.
    let out_ok = sb.path().join("normal.wav");
    synthesize_speech_wav("hello farsite", &out_ok).unwrap();
    let ok_bytes = std::fs::read(&out_ok).unwrap();
    assert!(ok_bytes.len() > 44 && &ok_bytes[0..4] == b"RIFF");
}

#[test]
fn vault_uses_random_nonces_owner_perms_and_detects_tampering() {
    let sb = TestSandbox::new("sec_vault_crypto");
    let vp = sb.path().join("vault.json");
    vault_set(&vp, "db_pass", "S3cr3t!VaultValue").unwrap();
    let raw1: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&vp).unwrap()).unwrap();
    assert_eq!(raw1["version"], 3);
    let nonce1 = raw1["entries"]["db_pass"]["nonce_b64"]
        .as_str()
        .unwrap()
        .to_string();

    // Immediate second write must generate a fresh CSPRNG nonce (never collide on same tick).
    vault_set(&vp, "db_pass", "S3cr3t!VaultValue").unwrap();
    let raw2: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&vp).unwrap()).unwrap();
    let nonce2 = raw2["entries"]["db_pass"]["nonce_b64"].as_str().unwrap();
    assert_ne!(nonce1, nonce2);
    assert_eq!(vault_resolve_secret(&vp, "db_pass").unwrap(), "S3cr3t!VaultValue");

    assert_owner_only(&vp.with_extension("key"));

    // Tampered ciphertext must fail HMAC verification.
    let mut tampered = raw2.clone();
    tampered["entries"]["db_pass"]["ciphertext_b64"] = serde_json::json!("AAAA");
    std::fs::write(&vp, serde_json::to_string(&tampered).unwrap()).unwrap();
    assert!(vault_resolve_secret(&vp, "db_pass").is_err());
}

fn password_snapshot() -> PageSnapshot {
    // Positive: `--dry-run` on `ActionOp::Type` and `VaultOp::Fill` never echoes plaintext secrets.
    PageSnapshot {
        engine: EngineKind::Chrome,
        url: "https://app.test".into(),
        title: "Login".into(),
        generation: 1, tab_id: 0, doc_epoch: 0,
        viewport: (800, 600),
        frames: vec![],
        nodes: vec![RawNode {
            id: 5,
            parent_id: None,
            frame_id: 0,
            tag: "input".into(),
            role: "textbox".into(),
            name: Some("Password".into()),
            value: None,
            attrs: vec![("type".into(), "password".into())],
            text: String::new(),
            states: vec![],
            rect: None,
            occluded_by: None,
            listeners: vec![],
            opacity: 1.0,
            offscreen: false,
            untrusted_content: false,
            aria_level: None, aria_controls: None, aria_owns: None, aria_activedescendant: None,
            aria_describedby: None, aria_errormessage: None, is_modal_top_layer: false,
            is_popover_open: false, is_content_editable: false,
        }],
        dirty_ids: vec![],
        removed_refs: vec![],
        active_dialog: None,
    }
}

#[test]
fn dry_run_type_redacts_plaintext() {
    let snap = password_snapshot();
    let dry = RequestOptions {
        dry_run: true,
        ..RequestOptions::default()
    };
    let diag = check_snapshot_action_guardrail(
        &snap,
        SnapshotRef::new(1, 5),
        &ActionOp::Type {
            text: "TopSecretPwd99".into(),
            clear: true,
        },
        &dry,
    )
    .expect("dry run diagnostic");
    assert!(diag.message.contains("[REDACTED]"));
    assert!(!diag.message.contains("TopSecretPwd99"));
}

#[tokio::test]
async fn dry_run_vault_fill_redacts_plaintext() {
    let dry = RequestOptions { dry_run: true, ..RequestOptions::default() };
    let mut daemon = shared_daemon("sec_vault_crypto").await;
    let resp = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Vault {
                op: VaultOp::Fill {
                    name: "db_pass".into(),
                    target: SnapshotRef::new(1, 5),
                },
            },
            options: dry,
        })
        .await;
    let IpcResponse::Error { diagnostic } = resp else {
        panic!("expected BlockedByGuardrail for dry-run vault fill");
    };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);
    assert!(diagnostic.message.contains("DRY_RUN"));
    assert!(!diagnostic.message.contains("S3cr3t!VaultValue"));
}

async fn start_policy_servers() -> (String, String, Arc<AtomicBool>, Arc<AtomicBool>) {
    let internal_hit = Arc::new(AtomicBool::new(false));
    let hit_c = Arc::clone(&internal_hit);
    let saw_auth_on_other = Arc::new(AtomicBool::new(false));
    let auth_c = Arc::clone(&saw_auth_on_other);

    let blocked_server = spawn_http_server(move |_path, raw| {
        hit_c.store(true, Ordering::SeqCst);
        if raw.to_ascii_lowercase().contains("authorization:") {
            auth_c.store(true, Ordering::SeqCst);
        }
        "HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret".into()
    })
    .await;

    let blocked_target = format!("{blocked_server}/meta");
    let allowed_server = spawn_http_server(move |path, raw| {
        if path == "/redir-internal" {
            return format!(
                "HTTP/1.1 302 Found\r\nLocation: {blocked_target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
        }
        if path == "/redir-local" {
            return "HTTP/1.1 302 Found\r\nLocation: /ok\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".into();
        }
        let body = if raw.to_ascii_lowercase().contains("authorization: basic ") {
            "authed"
        } else {
            "anon"
        };
        format!(
            "HTTP/1.1 200 OK\r\nSet-Cookie: sid=topsecretcookie\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    })
    .await;

    (allowed_server, blocked_server, internal_hit, saw_auth_on_other)
}

#[tokio::test]
async fn http_policy_blocks_cross_origin_redirects() {
    let (allowed_server, _, internal_hit, _) = start_policy_servers().await;
    // Positive: 3xx redirect from allowed origin to disallowed origin is blocked before hitting target.
    let policy = HttpPolicy {
        allow_origins: vec![allowed_server.clone()],
        ..HttpPolicy::default()
    };
    assert!(policy.check("GET", "not a valid url").is_err());
    assert!(policy.check("GET", "file:///etc/passwd").is_err());

    let net = NetClient::new().unwrap();
    net.set_policy(policy.clone());
    let err = net
        .get(&format!("{allowed_server}/redir-internal"))
        .await
        .expect_err("cross-origin redirect must be blocked");
    assert!(matches!(err, NetError::PolicyBlocked(_)));
    assert!(!internal_hit.load(Ordering::SeqCst));

    // Negative: same-origin redirect succeeds cleanly.
    let ok = net.get(&format!("{allowed_server}/redir-local")).await.unwrap();
    assert_eq!(ok.status, 200);

}

#[tokio::test]
async fn webkit_open_enforces_http_policy_before_launch() {
    let (allowed_server, blocked_server, _, _) = start_policy_servers().await;
    let policy = HttpPolicy { allow_origins: vec![allowed_server], ..HttpPolicy::default() };
    // Positive: WebKit Open enforces HttpPolicy and fails closed before launching driver.
    let mut daemon = shared_daemon("sec_webkit_policy").await;
    let wk_resp = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Open {
                url: blocked_server.clone(),
                headed: false,
            },
            options: RequestOptions {
                session: Some("wk".into()),
                engine: EngineKind::Webkit,
                http_policy: policy,
                ..RequestOptions::default()
            },
        })
        .await;
    let IpcResponse::Error { diagnostic } = wk_resp else {
        panic!("expected WebKit HttpPolicy block");
    };
    assert_eq!(diagnostic.code, DiagnosticCode::BlockedByGuardrail);

}

#[tokio::test]
async fn http_auth_stays_on_pinned_origin_and_net_inspect_redacts_headers() {
    let (allowed_server, blocked_server, _, saw_auth_on_other) = start_policy_servers().await;
    let mut daemon = shared_daemon("sec_http_auth").await;
    // Positive + Negative: `--http-auth` is sent to pinned origin only, never to a second origin.
    let auth_net = NetClient::with_config(NetTransportConfig {
        http_auth: Some("alice:supersecret".into()),
        ..NetTransportConfig::default()
    })
    .unwrap();
    let r1 = auth_net.get(&format!("{allowed_server}/ok")).await.unwrap();
    assert_eq!(r1.text(), "authed");
    let _ = auth_net.get(&format!("{blocked_server}/cross")).await.unwrap();
    assert!(
        !saw_auth_on_other.load(Ordering::SeqCst),
        "Basic auth must never leak to cross-origin host"
    );

    // Positive: `net inspect` redacts both Authorization and Set-Cookie headers.
    let IpcResponse::Json { value: req_json } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Req {
                method: "GET".into(),
                url: format!("{allowed_server}/ok"),
                headers: vec![("Authorization".into(), "Bearer leak-check-99".into())],
                data: None,
                assertions: vec![],
            },
            options: RequestOptions {
                session: Some("inspect".into()),
                ..RequestOptions::default()
            },
        })
        .await
    else {
        panic!("expected req json");
    };
    let rid = req_json["id"].as_u64().unwrap();
    let IpcResponse::Json { value: insp } = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Net {
                op: NetOp::Inspect { request_id: rid },
            },
            options: RequestOptions {
                session: Some("inspect".into()),
                ..RequestOptions::default()
            },
        })
        .await
    else {
        panic!("expected inspect json");
    };
    let dumped = insp.to_string();
    assert!(!dumped.contains("leak-check-99"));
    assert!(!dumped.contains("topsecretcookie"));
    assert!(dumped.contains("[REDACTED]"));
}

#[tokio::test]
async fn live_ipc_socket_recovers_from_malformed_wire_and_rejects_version_mismatch() {
    let sandbox = TestSandbox::new("sec_ipc_wire");
    let socket = sandbox.path().join("daemon.sock");
    let server = DaemonServer::start(&socket, DaemonConfig::default()).await.unwrap();
    let socket_for_client = socket.clone();
    let (malformed, status, mismatch) = tokio::task::spawn_blocking(move || {
        #[cfg(unix)]
        let stream = std::os::unix::net::UnixStream::connect(&socket_for_client).unwrap();
        #[cfg(not(unix))]
        let stream = { let raw = std::fs::read_to_string(&socket_for_client).unwrap(); let mut parts = raw.split_whitespace(); let addr = parts.next().unwrap(); let token = parts.next().unwrap(); let mut stream = std::net::TcpStream::connect(addr).unwrap(); writeln!(stream, "AUTH {token}").unwrap(); stream };
        let mut reader = BufReader::new(stream);
        let mut exchange = |line: &[u8]| { reader.get_mut().write_all(line).unwrap(); let mut response = String::new(); reader.read_line(&mut response).unwrap(); serde_json::from_str::<IpcResponse>(&response).unwrap() };
        let malformed = exchange(b"{bad json}\n");
        let status = exchange(format!("{}\n", serde_json::to_string(&WireRequest::from(IpcRequest { command: IpcCommand::DaemonStatus, options: Default::default() })).unwrap()).as_bytes());
        let mut wire = WireRequest::from(IpcRequest { command: IpcCommand::Map, options: Default::default() });
        wire.protocol_version = Some(farsite_proto::IPC_PROTOCOL_VERSION + 1);
        let mismatch = exchange(format!("{}\n", serde_json::to_string(&wire).unwrap()).as_bytes());
        (malformed, status, mismatch)
    }).await.unwrap();
    assert!(matches!(malformed, IpcResponse::Error { .. }));
    let IpcResponse::Json { value } = status else { panic!("expected daemon status") };
    assert_eq!(value["protocol_version"], farsite_proto::IPC_PROTOCOL_VERSION);
    assert!(value["daemon_version"].as_str().is_some());
    assert!(matches!(mismatch, IpcResponse::Error { diagnostic } if diagnostic.code == DiagnosticCode::InvalidQuery));
    drop(server);
}
