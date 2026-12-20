//! Keep Chrome and its CDP transport alive across per-test Tokio runtimes.

use farsite_cdp::{CdpConnection, ChromeLaunchOptions, ChromeProcess, find_chrome_binary};
use farsite_testkit::TestSandbox;
use std::sync::{Mutex, mpsc};
use std::thread::JoinHandle;
use tokio::sync::{OnceCell, oneshot};

struct ChromePool {
    cdp: CdpConnection,
    stop: mpsc::Sender<()>,
    owner: JoinHandle<()>,
}

static POOL: OnceCell<Mutex<Option<ChromePool>>> = OnceCell::const_new();

pub async fn pooled_chrome() -> CdpConnection {
    assert!(
        find_chrome_binary().is_some(),
        "live-chrome requires Chrome"
    );
    let pool = POOL
        .get_or_init(|| async {
            register_shutdown();
            let (ready, client) = oneshot::channel();
            let (stop, shutdown) = mpsc::channel();
            let owner = std::thread::spawn(move || {
                let sandbox = TestSandbox::new("chrome-pool");
                let runtime = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .unwrap();
                let chrome = runtime
                    .block_on(ChromeProcess::launch(ChromeLaunchOptions {
                        profile_dir: Some(sandbox.dir("profile")),
                        disk_cache_dir: Some(sandbox.chrome_cache_dir()),
                        ..Default::default()
                    }))
                    .expect("launch pooled Chrome");
                if ready.send(chrome.cdp().clone()).is_ok() {
                    let _ = shutdown.recv();
                }
                runtime.block_on(chrome.close());
            });
            let cdp = client.await.expect("pooled Chrome startup");
            Mutex::new(Some(ChromePool { cdp, stop, owner }))
        })
        .await;
    pool.lock().unwrap().as_ref().unwrap().cdp.clone()
}

// Static fixtures are not dropped by libtest. Register teardown for every
// normal harness exit, including filtered runs and failed test assertions.
#[allow(unsafe_code)]
fn register_shutdown() {
    unsafe extern "C" {
        fn atexit(callback: extern "C" fn()) -> i32;
    }
    // SAFETY: the callback has C ABI, lives for the whole process, and does not unwind.
    assert_eq!(
        unsafe { atexit(shutdown_pool) },
        0,
        "register Chrome shutdown"
    );
}

extern "C" fn shutdown_pool() {
    if let Some(pool) = POOL.get() {
        let pooled = pool.lock().unwrap_or_else(|err| err.into_inner()).take();
        if let Some(ChromePool { cdp, stop, owner }) = pooled {
            drop(cdp);
            drop(stop);
            if owner.join().is_err() {
                std::process::abort();
            }
        }
    }
}
