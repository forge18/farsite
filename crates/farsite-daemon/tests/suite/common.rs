//! Process-wide browser/corpus fixtures and per-test session isolation.

use farsite_daemon::{DaemonConfig, DaemonServer, DaemonState};
use farsite_net::corpus_server::CorpusServer;
use farsite_proto::{FindQuery, IpcCommand, IpcRequest, IpcResponse, RequestOptions, SnapshotRef};
use farsite_testkit::{TestSandbox, corpus_root};
use std::collections::HashSet;
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::runtime::Runtime;
use tokio::sync::{OnceCell, OwnedSemaphorePermit, Semaphore};

// The production actor owns one Arc<DaemonState> and dispatches concurrently on its
// dedicated engine runtime. The fixture runtime keeps its IPC and corpus listeners alive
// after individual #[tokio::test] runtimes exit.
struct SharedFixture {
    daemon: Arc<DaemonServer>,
    corpus: CorpusServer,
    warm: OnceCell<()>,
    slots: Arc<Semaphore>,
    runtime: Runtime,
    _sandbox: TestSandbox,
}

static FIXTURE: OnceLock<Mutex<Option<Arc<SharedFixture>>>> = OnceLock::new();
static NEXT_SESSION: AtomicU64 = AtomicU64::new(1);

impl SharedFixture {
    fn start() -> Self {
        let sandbox = TestSandbox::new("pool");
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("shared fixture runtime");
        let (corpus, daemon) = runtime.block_on(async {
            let corpus = CorpusServer::start(corpus_root())
                .await
                .expect("shared corpus server");
            let daemon = DaemonServer::start(
                sandbox.socket("d.sock"),
                DaemonConfig {
                    runtime_dir: Some(sandbox.runtime_dir()),
                    chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
                    session_ttl: Duration::from_secs(24 * 60 * 60),
                    daemon_idle_timeout: None,
                    ..DaemonConfig::default()
                },
            )
            .await
            .expect("shared daemon");
            (corpus, Arc::new(daemon))
        });
        Self {
            daemon,
            corpus,
            warm: OnceCell::new(),
            slots: Arc::new(Semaphore::new(4)),
            runtime,
            _sandbox: sandbox,
        }
    }

    async fn keep_chrome_warm(&self) {
        self.warm
            .get_or_init(|| async {
                // SessionClose reaps unused hosts. Keeping this isolated tab open preserves
                // the default headless host even when every test session has been closed.
                assert!(
                    farsite_cdp::find_chrome_binary().is_some(),
                    "Chrome is required"
                );
                let response = self
                    .daemon
                    .send(session_req(
                        "pool-anchor",
                        RequestOptions::default(),
                        IpcCommand::Open {
                            url: format!("{}/01-static-article.html", self.corpus.base_url()),
                            headed: false,
                        },
                    ))
                    .await;
                assert!(
                    matches!(response, IpcResponse::Map(_)),
                    "warm Chrome: {response:?}"
                );
            })
            .await;
    }
}

// libtest has no suite teardown hook and static values are never dropped by Rust.
// Register one C-runtime exit callback so the actor joins, Chrome shuts down, and
// the sandbox is removed even when the suite is filtered or assertions fail.
#[allow(unsafe_code)]
fn register_teardown() {
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> std::ffi::c_int;
    }
    // SAFETY: the callback has static lifetime, uses the C ABI, and is called once
    // during normal process exit. It takes ownership of the fixture before dropping it.
    assert_eq!(unsafe { atexit(teardown) }, 0, "register fixture teardown");
}

extern "C" fn teardown() {
    if let Some(fixture) = FIXTURE.get() {
        let fixture = fixture.lock().unwrap_or_else(|err| err.into_inner()).take();
        // SharedFixture drops its DaemonServer (which joins the actor and calls
        // DaemonState::shutdown), then its server, runtime, and sandbox in order.
        drop(fixture);
    }
}

fn shared_fixture() -> Arc<SharedFixture> {
    let fixture = FIXTURE.get_or_init(|| {
        register_teardown();
        // Starting/blocking a runtime from a test's Tokio runtime would panic.
        let fixture = std::thread::spawn(SharedFixture::start)
            .join()
            .expect("start shared fixture");
        Mutex::new(Some(Arc::new(fixture)))
    });
    Arc::clone(
        fixture
            .lock()
            .unwrap()
            .as_ref()
            .expect("shared fixture is active"),
    )
}

pub fn shared_corpus_url() -> String {
    shared_fixture().corpus.base_url()
}

pub fn unique_session(prefix: &str) -> String {
    format!("{}-{prefix}", NEXT_SESSION.fetch_add(1, Ordering::Relaxed))
}

/// Namespaces every request, including tests with multiple logical sessions.
/// The guard closes all sessions before releasing its fixture slot, even on panic.
pub struct SessionGuard {
    fixture: Arc<SharedFixture>,
    prefix: String,
    sessions: HashSet<String>,
    _slot: OwnedSemaphorePermit,
}

pub async fn shared_daemon(prefix: &str) -> SessionGuard {
    let fixture = shared_fixture();
    // Limit concurrent browser work to avoid starving renderer/media tests.
    let slot = Arc::clone(&fixture.slots)
        .acquire_owned()
        .await
        .expect("fixture slot");
    SessionGuard {
        fixture,
        prefix: unique_session(prefix),
        sessions: HashSet::new(),
        _slot: slot,
    }
}

impl SessionGuard {
    pub async fn handle_request(&mut self, mut request: IpcRequest) -> IpcResponse {
        assert!(
            !matches!(
                request.command,
                IpcCommand::SessionCloseAll
                    | IpcCommand::SessionList { .. }
                    | IpcCommand::DaemonStop
                    | IpcCommand::DaemonStatus
                    | IpcCommand::SessionDetach { .. }
            ),
            "daemon-wide operations require a standalone daemon"
        );
        if request.options.engine == farsite_proto::EngineKind::Chrome
            && matches!(
                request.command,
                IpcCommand::Open { .. }
                    | IpcCommand::SetContent { .. }
                    | IpcCommand::Batch { .. }
                    | IpcCommand::Tab { .. }
            )
        {
            self.fixture.keep_chrome_warm().await;
        }
        let session = format!(
            "{}-{}",
            self.prefix,
            request.options.session.as_deref().unwrap_or("default")
        );
        self.sessions.insert(session.clone());
        request.options.session = Some(session);
        if let IpcCommand::SessionClose { name: Some(name) } = &mut request.command {
            *name = format!("{}-{name}", self.prefix);
            self.sessions.insert(name.clone());
        }
        self.fixture.daemon.send(request).await
    }
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        let sessions = std::mem::take(&mut self.sessions);
        let daemon = Arc::clone(&self.fixture.daemon);
        // Use the persistent runtime so cleanup completes before this test's runtime
        // or on-disk sandbox drops. This also works while unwinding a failed assertion.
        let (done, finished) = std::sync::mpsc::sync_channel(1);
        self.fixture.runtime.spawn(async move {
            let mut clean = true;
            for session in sessions {
                let response = daemon
                    .send(session_req(
                        &session,
                        RequestOptions::default(),
                        IpcCommand::SessionClose { name: None },
                    ))
                    .await;
                clean &= matches!(response, IpcResponse::Json { .. });
            }
            let _ = done.send(clean);
        });
        let clean = finished.recv().unwrap_or(false);
        if !std::thread::panicking() {
            assert!(clean, "close all test sessions");
        }
    }
}

#[cfg(unix)]
pub fn assert_owner_only(path: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[cfg(not(unix))]
pub fn assert_owner_only(path: &std::path::Path) {
    // Unix mode bits do not exist on Windows; still verify the endpoint/key exists.
    assert!(path.exists());
}

pub fn standalone_daemon(sandbox: &TestSandbox) -> DaemonState {
    DaemonState::new(DaemonConfig {
        runtime_dir: Some(sandbox.runtime_dir()),
        chrome_disk_cache_dir: Some(sandbox.chrome_cache_dir()),
        ..DaemonConfig::default()
    })
}

pub fn req(command: IpcCommand, options: RequestOptions) -> IpcRequest {
    IpcRequest { command, options }
}

pub fn session_req(session: &str, options: RequestOptions, command: IpcCommand) -> IpcRequest {
    IpcRequest {
        options: RequestOptions {
            session: Some(session.to_string()),
            ..options
        },
        command,
    }
}

pub async fn find_first_ref(
    daemon: &mut SessionGuard,
    opts: &RequestOptions,
    query: &str,
) -> SnapshotRef {
    let resp = daemon
        .handle_request(IpcRequest {
            command: IpcCommand::Find(FindQuery {
                query: query.into(),
                role: None,
                region: None,
                limit: 1,
                ..FindQuery::default()
            }),
            options: opts.clone(),
        })
        .await;
    match resp {
        IpcResponse::Json { value } => {
            let s = value["hits"][0]["ref"].as_str().expect("hit ref string");
            s.parse().expect("valid SnapshotRef")
        }
        other => panic!("expected Json from Find('{query}'), got {other:?}"),
    }
}

pub async fn eval_text(daemon: &mut SessionGuard, opts: &RequestOptions, expr: &str) -> String {
    match daemon
        .handle_request(req(
            IpcCommand::Eval {
                expression: expr.into(),
            },
            opts.clone(),
        ))
        .await
    {
        IpcResponse::Text { content } => content,
        other => panic!("expected Eval Text for `{expr}`, got {other:?}"),
    }
}
