//! Capture visited origins and remove each restore script as soon as it is used.
use super::{Page, PageState};
use crate::{pipe::transport, transport::WebKitError};
use farsite_runtime::{BrowserStorageState, state::OriginStorageState};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

static RESTORE_GENERATION: AtomicU64 = AtomicU64::new(1);

pub(super) const STORAGE_BINDING: &str = "__farsiteInspectorStorageConsumed";
const CAPTURE: &str = r#"(async () => {
    if (location.origin === 'null') return null;
    await globalThis.__farsiteStorageRestorePromise;
    const out = {origin: location.origin, local_storage: {}, session_storage: {}, indexed_db: []};
    try { out.local_storage = Object.assign(Object.create(null), localStorage); } catch (_) {}
    try { out.session_storage = Object.assign(Object.create(null), sessionStorage); } catch (_) {}
    if (globalThis.__farsiteDumpIndexedDb) out.indexed_db = await globalThis.__farsiteDumpIndexedDb();
    return JSON.stringify(out);
})()"#;

fn canonical_origin(raw: &str) -> Option<String> {
    let origin = reqwest::Url::parse(raw)
        .ok()?
        .origin()
        .ascii_serialization();
    (origin != "null").then_some(origin)
}

fn restore_entries(
    storage: &BrowserStorageState,
    initial_url: &str,
) -> BTreeMap<String, OriginStorageState> {
    let mut legacy = storage.clone();
    if legacy.origin.is_empty()
        && (!legacy.local_storage.is_empty() || !legacy.session_storage.is_empty())
    {
        legacy.origin = initial_url.to_string();
    }
    legacy.origin = canonical_origin(&legacy.origin).unwrap_or_default();
    for entry in &mut legacy.origins {
        entry.origin = canonical_origin(&entry.origin).unwrap_or_default();
    }
    legacy
        .all_origins()
        .into_iter()
        .filter(|entry| !entry.origin.is_empty())
        .map(|entry| (entry.origin.clone(), entry))
        .collect()
}

fn restore_source(entries: &BTreeMap<String, OriginStorageState>, generation: u64) -> String {
    entries.values().map(|entry| {
        let origin = json!(entry.origin);
        let entry = json!(entry);
        format!(r#"(() => {{
            if (location.origin !== {origin} || globalThis.__farsiteStorageRestoreGeneration === {generation}) return;
            globalThis.__farsiteStorageRestoreGeneration = {generation};
            globalThis.__farsiteStorageRestorePromise = (async () => {{
                const marker = '__farsite_storage_restore_{generation}';
                if (sessionStorage.getItem(marker) === 'done') return;
                sessionStorage.setItem(marker, 'done');
                globalThis.{STORAGE_BINDING}(JSON.stringify({{origin: location.origin, generation: {generation}}}));
                const entry = {entry};
                for (const [key, value] of Object.entries(entry.local_storage)) localStorage.setItem(key, value);
                for (const [key, value] of Object.entries(entry.session_storage)) sessionStorage.setItem(key, value);
                if (entry.indexed_db.length) await globalThis.__farsiteRestoreIndexedDb(entry.indexed_db);
            }})();
        }})();"#)
    }).collect::<Vec<_>>().join("\n")
}

fn bootstrap(state: &PageState) -> String {
    if state.storage_restores.is_empty() {
        return state.settings.bootstrap.clone();
    }
    let source = restore_source(&state.storage_restores, state.restore_generation);
    let base = &state.settings.bootstrap;
    let runtime = farsite_runtime::PRELOAD_SCRIPT;
    if let Some(init) = base.strip_prefix(runtime) {
        format!("{runtime}\n;{source}\n;{init}")
    } else {
        format!("{base}\n;{source}")
    }
}

impl Page {
    pub(super) fn bootstrap_source(&self) -> String {
        bootstrap(&self.state.lock().unwrap())
    }

    pub(crate) async fn install_bootstrap(&self) -> Result<(), WebKitError> {
        let _update = self.bootstrap_lock.lock().await;
        let (targets, source) = {
            let state = self.state.lock().unwrap();
            (state.targets.clone(), bootstrap(&state))
        };
        for target in targets {
            self.pipe
                .target(
                    &self.id,
                    &target,
                    "Page.setBootstrapScript",
                    json!({"source":source}),
                )
                .await?;
        }
        Ok(())
    }

    pub(crate) fn notify_bootstrap(&self) {
        let state = self.state.lock().unwrap();
        let source = bootstrap(&state);
        for target in &state.targets {
            self.pipe.notify_target(
                &self.id,
                target,
                "Page.setBootstrapScript",
                json!({"source":source}),
            );
        }
    }

    pub(crate) async fn prepare_storage_restore(
        &self,
        storage: &BrowserStorageState,
        url: &str,
    ) -> Result<(), WebKitError> {
        {
            let mut state = self.state.lock().unwrap();
            state.restore_generation = RESTORE_GENERATION.fetch_add(1, Ordering::Relaxed);
            state.storage_restores = restore_entries(storage, url);
            state.storage_origins = state.storage_restores.clone();
        }
        self.install_bootstrap().await
    }

    pub(super) async fn storage_consumed(&self, params: &Value) {
        if params["name"] != STORAGE_BINDING {
            return;
        }
        let Some(message) = params["argument"]
            .as_str()
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
        else {
            return;
        };
        let removed = {
            let mut state = self.state.lock().unwrap();
            if message["generation"].as_u64() != Some(state.restore_generation) {
                return;
            }
            message["origin"]
                .as_str()
                .and_then(|origin| state.storage_restores.remove(origin))
                .is_some()
        };
        if removed && let Err(e) = self.install_bootstrap().await {
            self.state.lock().unwrap().error = Some(e.to_string());
        }
    }

    fn storage_contexts(&self) -> Vec<(String, Option<i64>)> {
        let state = self.state.lock().unwrap();
        let mut contexts = vec![(state.target.clone(), None)];
        contexts.extend(
            state
                .contexts
                .iter()
                .filter(|((target, _), _)| {
                    *target == state.target || state.frame_targets.contains(target)
                })
                .map(|((target, _), context)| (target.clone(), Some(*context))),
        );
        contexts
    }

    pub(crate) async fn capture_origins(&self) -> Result<String, WebKitError> {
        let mut active = String::new();
        for (target, context) in self.storage_contexts() {
            let result = self
                .evaluate_on_target(&target, CAPTURE, context, true)
                .await?;
            let Some(raw) = result.as_str() else { continue };
            let mut entry: OriginStorageState =
                serde_json::from_str(raw).map_err(|e| transport(e.to_string()))?;
            let Some(origin) = canonical_origin(&entry.origin) else {
                continue;
            };
            if context.is_none() {
                active = origin.clone()
            }
            let mut state = self.state.lock().unwrap();
            entry
                .session_storage
                .retain(|key, _| !key.starts_with("__farsite_storage_restore_"));
            state.storage_origins.insert(origin, entry);
        }
        Ok(active)
    }

    pub(crate) async fn restore_current_origins(&self) -> Result<(), WebKitError> {
        for (target, context) in self.storage_contexts() {
            let source = {
                let state = self.state.lock().unwrap();
                restore_source(&state.storage_restores, state.restore_generation)
            };
            self.evaluate_on_target(&target, &source, context, true)
                .await?;
        }
        Ok(())
    }

    pub(crate) async fn finish_storage_restore(&self) -> Result<(), WebKitError> {
        if self.state.lock().unwrap().restore_generation == 0 {
            return Ok(());
        }
        let mut completed = Vec::new();
        let generation = self.state.lock().unwrap().restore_generation;
        for (target, context) in self.storage_contexts() {
            let result = self.evaluate_on_target(&target,
                &format!("(async () => {{ await globalThis.__farsiteStorageRestorePromise; return globalThis.__farsiteStorageRestoreGeneration === {generation} ? location.origin : null; }})()"),
                context, true).await?;
            if let Some(origin) = result.as_str() {
                let mut state = self.state.lock().unwrap();
                if state.restore_generation == generation {
                    state.storage_restores.remove(origin);
                }
                completed.push((target, context));
            }
        }
        if !completed.is_empty() {
            self.install_bootstrap().await?;
            for (target, context) in completed {
                self.evaluate_on_target(
                    &target,
                    &format!("sessionStorage.removeItem('__farsite_storage_restore_{generation}')"),
                    context,
                    true,
                )
                .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
