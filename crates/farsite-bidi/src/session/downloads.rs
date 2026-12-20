//! Download event history with a managed-directory fallback for older Firefox versions.

use super::FirefoxTab;
use farsite_proto::format_display_path;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) struct DownloadState {
    dir: Option<PathBuf>,
    known_files: BTreeSet<PathBuf>,
    records: BTreeMap<String, Value>,
    changed: BTreeSet<String>,
}

impl DownloadState {
    pub(super) fn new(dir: Option<&Path>) -> Self {
        Self {
            dir: dir.map(Path::to_path_buf),
            known_files: dir.map(files).unwrap_or_default(),
            records: BTreeMap::new(),
            changed: BTreeSet::new(),
        }
    }

    pub(super) fn contains(&self, params: &Value) -> bool {
        params["download"]
            .as_str()
            .or_else(|| params["navigation"].as_str())
            .is_some_and(|id| self.records.contains_key(id))
    }

    pub(super) fn event(&mut self, method: &str, params: &Value) {
        let Some(id) = params["download"]
            .as_str()
            .or_else(|| params["navigation"].as_str())
        else {
            return;
        };
        // A filesystem scan can discover a finished file before the event arrives.
        if let Some(filepath) = params["filepath"].as_str() {
            let display = format_display_path(&farsite_proto::normalize_os_path(filepath));
            let synthetic = format!("file:{display}");
            if let Some(mut record) = self.records.remove(&synthetic) {
                self.changed.remove(&synthetic);
                record["id"] = json!(id);
                self.records.entry(id.to_owned()).or_insert(record);
            }
        }
        let record = self
            .records
            .entry(id.to_owned())
            .or_insert_with(|| json!({"id": id}));
        for key in [
            "url",
            "suggestedFilename",
            "filepath",
            "context",
            "navigation",
        ] {
            if let Some(value) = params.get(key) {
                record[key] = value.clone();
            }
        }
        record["status"] = if method == "browsingContext.downloadWillBegin" {
            json!("pending")
        } else {
            params["status"].clone()
        };
        if let Some(path) = record["filepath"].as_str() {
            let path = farsite_proto::normalize_os_path(path);
            self.known_files.insert(path.clone());
            record["filepath"] = json!(format_display_path(&path));
        }
        self.changed.insert(id.to_owned());
    }

    fn scan(&mut self) {
        let Some(dir) = &self.dir else {
            return;
        };
        for path in files(dir)
            .difference(&self.known_files)
            .cloned()
            .collect::<Vec<_>>()
        {
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            // Gecko creates a randomly named staging file before renaming the
            // completed download. Give the rename time to settle when events
            // are unavailable; an explicit downloadEnd needs no such delay.
            if name.ends_with(".part")
                || path.with_file_name(format!("{name}.part")).exists()
                || !path
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age >= Duration::from_millis(200))
            {
                continue;
            }
            let display = format_display_path(&path);
            let id = self
                .records
                .iter()
                .find(|(_, record)| {
                    record["filepath"] == display
                        || (record["status"] != "canceled"
                            && record["filepath"].is_null()
                            && record["suggestedFilename"] == name)
                })
                .map(|(id, _)| id.clone())
                .unwrap_or_else(|| format!("file:{display}"));
            let record = self.records.entry(id.clone()).or_insert_with(|| {
                json!({
                    "id": id, "suggestedFilename": name
                })
            });
            record["status"] = json!("complete");
            record["filepath"] = json!(display);
            self.known_files.insert(path);
            self.changed.insert(id);
        }
    }
}

fn files(dir: &Path) -> BTreeSet<PathBuf> {
    std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .collect()
}

impl FirefoxTab {
    pub(super) async fn configure_downloads(&self) {
        let Some(base) = self.bidi.download_dir() else {
            return;
        };
        // A browser profile can host several isolated UserContexts. Keep their
        // directory fallback scoped whenever the browser supports the command.
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        self.user_context.hash(&mut hash);
        let dir = base.join(format!("context-{:016x}", hash.finish()));
        if std::fs::create_dir_all(&dir).is_ok()
            && self.bidi.send("browser.setDownloadBehavior", json!({
                "downloadBehavior": {"type": "allowed", "destinationFolder": format_display_path(&dir)},
                "userContexts": [self.user_context]
            })).await.is_ok() {
            *self.shared.downloads.lock().await = DownloadState::new(Some(&dir));
        }
    }

    pub async fn list_downloads(&self) -> Vec<Value> {
        let mut downloads = self.shared.downloads.lock().await;
        downloads.scan();
        downloads.records.values().cloned().collect()
    }

    pub async fn drain_downloads(&self) -> Vec<Value> {
        let mut downloads = self.shared.downloads.lock().await;
        downloads.scan();
        let changed = std::mem::take(&mut downloads.changed);
        changed
            .iter()
            .filter_map(|id| downloads.records.get(id).cloned())
            .collect()
    }
}
