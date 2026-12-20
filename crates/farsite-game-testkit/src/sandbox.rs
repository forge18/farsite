//! RAII temporary sandbox directory for `farsite-game` tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static SANDBOX_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug)]
pub struct GameSandbox {
    root: PathBuf,
}

impl GameSandbox {
    pub fn new(prefix: &str) -> Self {
        let seq = SANDBOX_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "fg-{prefix}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create GameSandbox dir");
        Self { root }
    }

    pub fn path(&self) -> &Path {
        &self.root
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub fn dir(&self, name: &str) -> PathBuf {
        let p = self.root.join(name);
        std::fs::create_dir_all(&p).expect("create GameSandbox subdir");
        p
    }

    pub fn socket(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }
}

impl Drop for GameSandbox {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}
