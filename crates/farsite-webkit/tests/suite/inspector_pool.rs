//! Keep the inspector event dispatcher and its browser alive across tests.

use farsite_testkit::TestSandbox;
use farsite_webkit::{WebDriverClient, WebKitLaunchOptions, WebKitProcess, find_webkit_binary};
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;
use tokio::sync::{OnceCell, oneshot};

struct InspectorPool {
    client: WebDriverClient,
    stop: mpsc::Sender<()>,
    owner: JoinHandle<()>,
}

static POOL: OnceCell<Mutex<Option<InspectorPool>>> = OnceCell::const_new();

pub async fn isolated_client() -> Option<WebDriverClient> {
    if find_webkit_binary(false).is_none() {
        eprintln!("No Playwright WebKit installed; inspector tests require farsite install webkit");
        return None;
    }
    let pool = POOL
        .get_or_init(|| async {
            register_shutdown();
            let (ready, client) = oneshot::channel();
            let (stop, shutdown) = mpsc::channel();
            let owner = std::thread::spawn(move || {
                let sandbox = TestSandbox::new("webkit-pool");
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                let process = runtime
                    .block_on(WebKitProcess::launch_with_download_dir(
                        WebKitLaunchOptions::default(),
                        sandbox.dir("downloads"),
                    ))
                    .expect("launch pooled inspector");
                let client = WebDriverClient::new(process.base_url()).expect("pipe client");
                if ready.send(client.clone()).is_ok() {
                    let _ = shutdown.recv();
                }
                drop(process);
                assert!(
                    runtime.block_on(client.status()).is_err(),
                    "pipe must close with process"
                );
            });
            let client = client.await.expect("pooled inspector startup");
            Mutex::new(Some(InspectorPool {
                client,
                stop,
                owner,
            }))
        })
        .await;
    Some(pool.lock().unwrap().as_ref().unwrap().client.isolated())
}

// Join the owning thread at harness exit so process and sandbox teardown run
// even if a test panics or only a filtered subset of tests runs.
#[allow(unsafe_code)]
fn register_shutdown() {
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }
    // SAFETY: the callback has C ABI, lives for the whole process, and does not unwind.
    assert_eq!(
        unsafe { atexit(shutdown_pool) },
        0,
        "register inspector shutdown"
    );
}

extern "C" fn shutdown_pool() {
    if let Some(pool) = POOL.get() {
        let pooled = pool.lock().unwrap_or_else(|err| err.into_inner()).take();
        if let Some(InspectorPool {
            client,
            stop,
            owner,
        }) = pooled
        {
            drop(client);
            drop(stop);
            if owner.join().is_err() {
                std::process::abort();
            }
        }
    }
}
