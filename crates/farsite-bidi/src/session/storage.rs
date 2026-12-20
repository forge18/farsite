//! Origin-scoped Firefox storage snapshots, restoration and live cookie selection.

use super::{FirefoxStorageState, FirefoxTab, SharedBidiState};
use crate::snapshot::ensure_preload_in_context;
use crate::transport::BidiError;
use base64::Engine as _;
use farsite_runtime::state::OriginStorageState;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};

static RESTORE_ID: AtomicU64 = AtomicU64::new(1);

pub(super) struct StoragePreload {
    id: String,
    marker: String,
}

pub(super) fn storage_channel(context: &str) -> String {
    format!("farsite.storage:{context}")
}

pub(super) async fn record_storage(shared: &SharedBidiState, source: &Value, data: &Value) {
    let Some(raw) = data["value"].as_str() else {
        return;
    };
    let Ok(mut entry) = serde_json::from_str::<OriginStorageState>(raw) else {
        return;
    };
    if entry.origin.is_empty() || entry.origin == "null" {
        return;
    }
    let Some(realm) = source["realm"].as_str() else {
        return;
    };
    if !shared
        .realms
        .lock()
        .await
        .get(realm)
        .is_some_and(|realm| realm["origin"] == entry.origin)
    {
        return;
    }
    if let Some(preload) = shared.storage_scripts.lock().await.get(&entry.origin) {
        entry.session_storage.remove(&preload.marker);
    }
    let mut origins = shared.origins.lock().await;
    // Pagehide delivers the synchronous storage snapshot even when a navigation
    // destroys the document before an IndexedDB transaction could finish.
    if let Some(previous) = origins.get(&entry.origin) {
        entry.indexed_db = previous.indexed_db.clone();
    }
    origins.insert(entry.origin.clone(), entry);
}

impl FirefoxTab {
    pub(super) async fn install_storage_observer(&self) {
        let _ = self.bidi.send("script.addPreloadScript", json!({
            "contexts": [self.context_id],
            "arguments": [{"type": "channel", "value": {"channel": storage_channel(&self.context_id)}}],
            "functionDeclaration": r#"(send) => {
                addEventListener("pagehide", () => {
                    try {
                        if (window.origin !== "null") send(JSON.stringify({
                            origin: window.location.origin,
                            local_storage: Object.assign({}, localStorage),
                            session_storage: Object.assign({}, sessionStorage)
                        }));
                    } catch (_) {}
                });
            }"#
        })).await;
    }

    pub(super) async fn install_storage_preload(
        &self,
        state: &FirefoxStorageState,
    ) -> Result<(), BidiError> {
        for entry in state.all_origins() {
            if entry.origin.is_empty() || entry.origin == "null" {
                continue;
            }
            let marker = format!(
                "__farsite_storage_{}_{}",
                std::process::id(),
                RESTORE_ID.fetch_add(1, Ordering::Relaxed)
            );
            let entry_json = json!(entry);
            let marker_json = json!(marker);
            let script = format!(
                r#"() => {{
                const entry = {entry_json}, marker = {marker_json};
                if (window.location.origin !== entry.origin || window.origin === "null" ||
                    globalThis.__farsiteStorageRestored || sessionStorage.getItem(marker) === "done") return;
                globalThis.__farsiteStorageRestored = (async () => {{
                    for (const [k,v] of Object.entries(entry.local_storage)) localStorage.setItem(k,v);
                    for (const [k,v] of Object.entries(entry.session_storage)) sessionStorage.setItem(k,v);
                    if (entry.indexed_db.length) await window.__farsiteRestoreIndexedDb(entry.indexed_db);
                    sessionStorage.setItem(marker, "done");
                    return true;
                }})();
            }}"#
            );
            let id = self.register_preload_script(&script).await?;
            self.shared
                .storage_scripts
                .lock()
                .await
                .insert(entry.origin.clone(), StoragePreload { id, marker });
            self.shared
                .origins
                .lock()
                .await
                .insert(entry.origin.clone(), entry);
        }
        Ok(())
    }

    pub(super) async fn finish_storage_restore(&self) -> Result<(), BidiError> {
        if self.shared.storage_scripts.lock().await.is_empty() {
            return Ok(());
        }
        let mut contexts = vec![self.context_id.clone()];
        contexts.extend(self.child_frames.iter().map(|f| f.context_id.clone()));
        for context in contexts {
            let origin = self
                .eval_in_context(&context, "window.location.origin")
                .await?;
            let mut scripts = self.shared.storage_scripts.lock().await;
            if let Some(preload) = scripts.get(&origin) {
                let marker = json!(preload.marker);
                let restored = self.eval_in_context(&context, &format!(
                    "(async () => {{ await globalThis.__farsiteStorageRestored; return sessionStorage.getItem({marker}) === 'done'; }})()"
                )).await?;
                if restored == "true" {
                    self.bidi
                        .send("script.removePreloadScript", json!({"script": preload.id}))
                        .await?;
                    scripts.remove(&origin);
                    self.eval_in_context(
                        &context,
                        &format!("sessionStorage.removeItem({marker}); true"),
                    )
                    .await?;
                }
            }
        }
        Ok(())
    }

    async fn capture_live_origins(&self) -> Result<String, BidiError> {
        let mut contexts = vec![self.context_id.clone()];
        contexts.extend(self.child_frames.iter().map(|f| f.context_id.clone()));
        let mut active = String::new();
        for context in contexts {
            ensure_preload_in_context(&self.bidi, &context).await?;
            let raw = self.eval_in_context(&context, r#"(async () => {
                const origin = window.location.origin;
                if (window.origin === "null") return JSON.stringify({origin: "null"});
                await globalThis.__farsiteStorageRestored;
                return JSON.stringify({origin, local_storage: Object.assign({}, localStorage),
                    session_storage: Object.assign({}, sessionStorage), indexed_db: await window.__farsiteDumpIndexedDb()});
            })()"#).await;
            let mut entry: OriginStorageState =
                serde_json::from_str(&raw?).map_err(|e| BidiError::Protocol {
                    error: "invalid storage state".into(),
                    message: e.to_string(),
                })?;
            if context == self.context_id {
                active = entry.origin.clone();
            }
            if !entry.origin.is_empty() && entry.origin != "null" {
                let current_origin = self
                    .eval_in_context(&context, "window.location.origin")
                    .await?;
                if current_origin != entry.origin {
                    return Err(BidiError::Protocol {
                        error: "invalid storage state".into(),
                        message: "Storage snapshot origin changed during capture".into(),
                    });
                }
                if let Some(preload) = self.shared.storage_scripts.lock().await.get(&entry.origin) {
                    entry.session_storage.remove(&preload.marker);
                }
                self.shared
                    .origins
                    .lock()
                    .await
                    .insert(entry.origin.clone(), entry);
            }
        }
        Ok(active)
    }

    pub(super) async fn capture_before_navigation(&self) {
        let _ = self.capture_live_origins().await;
        self.capture_preload_bodies().await;
    }

    pub async fn export_storage_state(&self) -> Result<FirefoxStorageState, BidiError> {
        let cookies = self.get_cookies().await?;
        let origin = self.capture_live_origins().await?;
        let origins = self.shared.origins.lock().await;
        let current = origins.get(&origin).cloned().unwrap_or_default();
        Ok(FirefoxStorageState {
            origin,
            cookies,
            local_storage: current.local_storage,
            session_storage: current.session_storage,
            origins: origins.values().cloned().collect(),
        })
    }

    /// Return live cookies applicable to an HTTP(S) URL, including HttpOnly cookies.
    pub async fn cookies_for_url(&self, url: &str) -> Result<Vec<(String, String)>, BidiError> {
        let url = url::Url::parse(url).map_err(|e| BidiError::Protocol {
            error: "invalid argument".into(),
            message: e.to_string(),
        })?;
        let host = url.host_str().unwrap_or("");
        if !matches!(url.scheme(), "http" | "https") || host.is_empty() {
            return Ok(Vec::new());
        }
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs_f64();
        let mut cookies = self.get_cookies().await?;
        cookies.retain(|cookie| {
            let domain = cookie["domain"].as_str().unwrap_or("");
            let path = cookie["path"].as_str().unwrap_or("/");
            let request_path = url.path();
            (host.eq_ignore_ascii_case(domain.trim_start_matches('.'))
                || domain.starts_with('.')
                    && host
                        .to_ascii_lowercase()
                        .ends_with(&domain.to_ascii_lowercase()))
                && (request_path == path
                    || request_path
                        .strip_prefix(path)
                        .is_some_and(|suffix| path.ends_with('/') || suffix.starts_with('/')))
                && (cookie["secure"] != true || url.scheme() == "https")
                && cookie["expiry"].as_f64().is_none_or(|expiry| expiry > now)
                && cookie.get("partitionKey").is_none()
        });
        cookies
            .sort_by_key(|cookie| std::cmp::Reverse(cookie["path"].as_str().unwrap_or("/").len()));
        Ok(cookies
            .iter()
            .filter_map(|cookie| {
                let name = cookie["name"].as_str()?.to_owned();
                let value = cookie["value"].as_str().map(str::to_owned).or_else(|| {
                    let value = cookie["value"]["value"].as_str()?;
                    if cookie["value"]["type"] == "base64" {
                        String::from_utf8(
                            base64::engine::general_purpose::STANDARD
                                .decode(value)
                                .ok()?,
                        )
                        .ok()
                    } else {
                        Some(value.to_owned())
                    }
                })?;
                Some((name, value))
            })
            .collect())
    }
}
