use clap::Parser;
#[cfg(feature = "live-firefox")]
use farsite_bidi::find_firefox_binary;
#[cfg(feature = "live-chrome")]
use farsite_cdp::find_chrome_binary;
use farsite_cli::{Cli, SocketTransport, run_with_transport};
use farsite_daemon::{DaemonConfig, DaemonServer};
use farsite_net::corpus_server::CorpusServer;
use farsite_testkit::{TestSandbox, corpus_root, start_stub_server};

fn run_cli(socket: &std::path::Path, args: &[&str]) -> String {
    let mut full = vec!["farsite"];
    full.extend_from_slice(args);
    let cli = Cli::try_parse_from(full).expect("parse cli args");
    let transport = SocketTransport::new(socket, false);
    run_with_transport(&cli, &transport).expect("run cli command")
}

fn sandbox_daemon_config(sandbox: &TestSandbox) -> DaemonConfig {
    DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    }
}

async fn start_canvas_and_webgl_server() -> String {
    start_stub_server(vec![
        (
            "/webgl",
            "text/html; charset=utf-8",
            r#"<!doctype html><html><head><title>WebGL Scene</title></head><body>
                <h1>WebGL Scene</h1><canvas id="gl" width="160" height="120"></canvas>
                <button id="ok">Ready</button>
                <script>
                  const c = document.getElementById('gl');
                  const gl = c.getContext('webgl2') || c.getContext('webgl');
                  if (gl) { gl.clearColor(0.1, 0.6, 0.2, 1.0); gl.clear(gl.COLOR_BUFFER_BIT); }
                </script></body></html>"#,
        ),
        (
            "/2d",
            "text/html; charset=utf-8",
            r#"<!doctype html><html><head><title>2D Canvas</title></head><body>
                <h1>2D Canvas Scene</h1><canvas id="c2d" width="160" height="120"></canvas>
                <button id="go">Draw</button>
                <script>
                  const ctx = document.getElementById('c2d').getContext('2d');
                  ctx.fillStyle = '#2244aa'; ctx.fillRect(10, 10, 80, 60);
                </script></body></html>"#,
        ),
    ])
    .await
}

fn verify_engine_parity(
    sock: &std::path::Path,
    session: &str,
    engine: &str,
    login_url: &str,
    tmp_dir: &std::path::Path,
) {
    let open_out = run_cli(sock, &["--session", session, "--engine", engine, "open", login_url]);
    assert!(open_out.contains("Sign In"), "[{engine}] open_out: {open_out}");
    assert!(run_cli(sock, &["--session", session, "--engine", engine, "map"]).contains("Sign In"));

    let find_val: serde_json::Value = serde_json::from_str(&run_cli(
        sock,
        &[
            "--session", session, "--engine", engine, "--fields", "ref,role,name", "find",
            "sign in", "--role", "button",
        ],
    ))
    .unwrap();
    let btn_ref = find_val["value"]["hits"][0]["ref"].as_str().unwrap().to_string();
    assert_eq!(find_val["value"]["hits"][0]["role"], "button");

    let q_val: serde_json::Value = serde_json::from_str(&run_cli(
        sock,
        &["--session", session, "--engine", engine, "--json", "query", "--include", "map,perf"],
    ))
    .unwrap();
    assert!(q_val["value"]["map"].is_object() && q_val["value"]["map"].to_string().contains("Sign In"));
    assert!(q_val["value"]["perf"].is_object());

    let region_id = q_val["value"]["map"]["regions"][0]["id"].as_str().unwrap().to_string();
    assert!(run_cli(sock, &["--session", session, "--engine", engine, "zoom", &region_id]).contains(&region_id));
    assert!(!run_cli(sock, &["--session", session, "--engine", engine, "act", &btn_ref, "click"]).trim().is_empty());

    let eval_val: serde_json::Value = serde_json::from_str(&run_cli(
        sock,
        &["--session", session, "--engine", engine, "--json", "eval", "1 + 41"],
    ))
    .unwrap();
    assert!(eval_val["content"].as_str().unwrap_or("").contains("42"));
    assert!(run_cli(sock, &["--session", session, "--engine", engine, "--mask-untrusted", "map"]).contains("Sign In"));

    let _ = run_cli(sock, &["--session", session, "--engine", engine, "eval", "document.activeElement.blur()"]);
    let shot_path = tmp_dir.join(format!("{engine}-base.png"));
    let shot_str = shot_path.display().to_string();
    let shot_out: serde_json::Value = serde_json::from_str(&run_cli(
        sock,
        &["--session", session, "--engine", engine, "--json", "shot", "--out", &shot_str],
    ))
    .unwrap();
    assert!(shot_out["value"]["bytes"].as_u64().unwrap_or(0) > 0);
    assert!(std::fs::read(&shot_path).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));

    let b64_out: serde_json::Value = serde_json::from_str(&run_cli(
        sock,
        &["--session", session, "--engine", engine, "--json", "shot", "--annotate", "--base64", "--max-width", "640"],
    ))
    .unwrap();
    assert!(b64_out["value"]["data_uri"].as_str().unwrap().starts_with("data:image/jpeg;base64,"));

    let diff_out: serde_json::Value = serde_json::from_str(&run_cli(
        sock,
        &["--session", session, "--engine", engine, "--json", "diff-shot", &shot_str],
    ))
    .unwrap();
    assert_eq!(diff_out["value"]["match"], true);

    let har_path = tmp_dir.join(format!("{engine}.har"));
    let har_str = har_path.display().to_string();
    let har_out = run_cli(
        sock,
        &["--session", session, "--engine", engine, "--json", "har", &har_str],
    );
    let har_json: serde_json::Value = serde_json::from_str(&har_out).unwrap();
    assert!(har_json["value"]["entries"].is_number(), "har output: {har_out}");
    assert!(har_path.exists(), "HAR file must be written at {har_str}");

    let close_out: serde_json::Value = serde_json::from_str(&run_cli(
        sock,
        &["--session", session, "--json", "session", "close"],
    ))
    .unwrap();
    assert_eq!(close_out["value"]["closed"], true);
}

#[tokio::test]
async fn chrome_engine_parity_closes_browser() {
    let sandbox = TestSandbox::new("parity-default-chrome");
    let corpus = CorpusServer::start(&corpus_root()).await.unwrap();
    let sock_path = sandbox.socket("parity.sock");
    let _daemon = DaemonServer::start(&sock_path, sandbox_daemon_config(&sandbox)).await.unwrap();
    let login_url = format!("{}/02-login-form.html", corpus.base_url());
    let sock = sock_path.clone();
    let art = sandbox.dir("art");

    tokio::task::spawn_blocking(move || {
        verify_engine_parity(&sock, "par-chrome", "chrome", &login_url, &art);
        let st: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--json", "daemon", "status"])).unwrap();
        assert!(st["value"]["chrome_pid"].is_null());
        assert!(st["value"]["firefox_pid"].is_null());
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn default_chrome_supports_canvas_2d() {
    let sandbox = TestSandbox::new("parity-auto2d");
    let gl_base = start_canvas_and_webgl_server().await;
    let sock_path = sandbox.socket("auto2d.sock");
    let _daemon = DaemonServer::start(&sock_path, sandbox_daemon_config(&sandbox)).await.unwrap();
    let sock = sock_path.clone();

    tokio::task::spawn_blocking(move || {
        let _ = run_cli(&sock, &["--session", "a2d", "open", &format!("{gl_base}/2d")]);
        let st: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--json", "daemon", "status"])).unwrap();
        assert!(st["value"]["chrome_pid"].is_u64());
        let _ = run_cli(&sock, &["--session", "a2d", "session", "close"]);
    })
    .await
    .unwrap();
}

#[cfg(feature = "live-chrome")]
#[tokio::test]
async fn chrome_engine_parity_pdf_checkpoint_and_webgl() {
    assert!(find_chrome_binary().is_some(), "live-chrome enabled but no Chrome binary found");
    let sandbox = TestSandbox::new("parity-chrome");
    let corpus = CorpusServer::start(&corpus_root()).await.unwrap();
    let gl_base = start_canvas_and_webgl_server().await;
    let sock_path = sandbox.socket("chrome.sock");
    let _daemon = DaemonServer::start(&sock_path, sandbox_daemon_config(&sandbox)).await.unwrap();
    let login_url = format!("{}/02-login-form.html", corpus.base_url());
    let sock = sock_path.clone();
    let art = sandbox.dir("art");

    tokio::task::spawn_blocking(move || {
        let inst: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--json", "install", "chrome"])).unwrap();
        assert!(!inst["value"]["executable_path"].as_str().unwrap_or("").is_empty());

        let gl_out = run_cli(&sock, &["--session", "agl", "open", &format!("{gl_base}/webgl")]);
        assert!(gl_out.contains("WebGL Scene"));
        let st: serde_json::Value =
            serde_json::from_str(&run_cli(&sock, &["--json", "daemon", "status"])).unwrap();
        assert!(st["value"]["chrome_pid"].is_u64());
        let _ = run_cli(&sock, &["--session", "agl", "session", "close"]);

        verify_engine_parity(&sock, "par-chrome", "chrome", &login_url, &art);

        // Verify Chromium PDF + isolated BrowserContext checkpoint/fork (ported from chrome_e2e)
        let _ = run_cli(&sock, &["--session", "pdf", "--engine", "chrome", "open", &login_url]);
        let pdf_path = art.join("page.pdf");
        let pdf_str = pdf_path.display().to_string();
        let pdf_res: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "pdf", "--engine", "chrome", "--json", "pdf", &pdf_str],
        ))
        .unwrap();
        assert!(pdf_res["value"]["bytes"].as_u64().unwrap() > 500);
        assert!(std::fs::read(&pdf_path).unwrap().starts_with(b"%PDF-"));

        let cp: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "pdf", "--engine", "chrome", "--json", "checkpoint", "c1"],
        ))
        .unwrap();
        assert_eq!(cp["value"]["engine"], "chrome");
        let fork: serde_json::Value = serde_json::from_str(&run_cli(
            &sock,
            &["--session", "pdf", "--engine", "chrome", "--json", "fork", "c1"],
        ))
        .unwrap();
        assert_eq!(fork["value"]["forked_from"], "c1");
        let _ = run_cli(&sock, &["daemon", "stop"]);
    })
    .await
    .unwrap();
}

#[cfg(feature = "live-firefox")]
#[tokio::test]
async fn firefox_engine_cli_parity() {
    assert!(find_firefox_binary().is_some(), "live-firefox enabled but no Firefox binary found");
    let sandbox = TestSandbox::new("parity-firefox");
    let corpus = CorpusServer::start(&corpus_root()).await.unwrap();
    let sock_path = sandbox.socket("ff.sock");
    let _daemon = DaemonServer::start(&sock_path, sandbox_daemon_config(&sandbox)).await.unwrap();
    let login_url = format!("{}/02-login-form.html", corpus.base_url());
    let sock = sock_path.clone();
    let art = sandbox.dir("art");

    tokio::task::spawn_blocking(move || {
        verify_engine_parity(&sock, "par-firefox", "firefox", &login_url, &art);
        let _ = run_cli(&sock, &["daemon", "stop"]);
    })
    .await
    .unwrap();
}
