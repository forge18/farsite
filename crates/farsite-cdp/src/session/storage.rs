//! Origin-scoped storage capture and one-shot document restoration.

use super::{ChromeStorageState, ChromeTab, SharedTabState};
use crate::snapshot::FrameRoute;
use crate::transport::{CdpConnection, CdpError};
use farsite_runtime::state::OriginStorageState;
use serde_json::json;
use std::collections::BTreeMap;

const CAPTURE_STORAGE: &str = r#"(async () => {
    if (location.origin === 'null') return null;
    const out = { origin: location.origin, local_storage: {}, session_storage: {}, indexed_db: [] };
    try { out.local_storage = Object.assign(Object.create(null), localStorage); } catch (_) {}
    try { out.session_storage = Object.assign(Object.create(null), sessionStorage); } catch (_) {}
    if (globalThis.__farsiteDumpIndexedDb) out.indexed_db = await globalThis.__farsiteDumpIndexedDb();
    return JSON.stringify(out);
})()"#;

pub(super) struct StorageRestore {
    source: String,
    scripts: BTreeMap<String, String>,
}

pub(super) async fn install_child_restore_scripts(
    cdp: &CdpConnection,
    shared: &SharedTabState,
    sid: &str,
) -> Vec<CdpError> {
    let mut errors = Vec::new();
    let mut restores = shared.storage_scripts.lock().await;
    for restore in restores.values_mut() {
        match register_restore(cdp, sid, &restore.source, true).await {
            Ok(id) => { restore.scripts.insert(sid.to_owned(), id); }
            Err(error) => errors.push(error),
        }
    }
    errors
}

pub(super) async fn detach_restore_scripts(shared: &SharedTabState, sid: &str) {
    for restore in shared.storage_scripts.lock().await.values_mut() {
        restore.scripts.remove(sid);
    }
}

async fn register_restore(
    cdp: &CdpConnection,
    sid: &str,
    source: &str,
    run_immediately: bool,
) -> Result<String, CdpError> {
    let result = cdp
        .send(
            Some(sid),
            "Page.addScriptToEvaluateOnNewDocument",
            json!({"source":source,"runImmediately":run_immediately}),
        )
        .await?;
    result["identifier"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| CdpError::Protocol {
            code: -1,
            message: "missing storage script identifier".into(),
        })
}

async fn remove_restore(cdp: &CdpConnection, restore: &mut StorageRestore) -> Result<(), CdpError> {
    while let Some((sid, id)) = restore.scripts.iter().next() {
        cdp.send(
            Some(sid),
            "Page.removeScriptToEvaluateOnNewDocument",
            json!({"identifier": id}),
        )
        .await?;
        let sid = sid.clone();
        restore.scripts.remove(&sid);
    }
    Ok(())
}

impl ChromeTab {
    pub(super) async fn capture_origins(&self) -> Result<String, CdpError> {
        let main = FrameRoute::main(&self.session_id);
        let mut origins = self.storage_origins.lock().await;
        let mut current_origin = String::new();
        for route in
            std::iter::once(&main).chain(self.frame_routes.iter().filter(|r| r.frame_idx != 0))
        {
            let result = route.evaluate(&self.cdp, CAPTURE_STORAGE, true).await?;
            if let Some(raw) = result["result"]["value"].as_str() {
                let state: OriginStorageState =
                    serde_json::from_str(raw).map_err(|err| CdpError::Protocol {
                        code: -1,
                        message: format!("invalid origin storage snapshot: {err}"),
                    })?;
                if let Some(origin) = canonical_origin(&state.origin) {
                    if route.frame_idx == 0 {
                        current_origin = origin.clone();
                    }
                    origins.insert(origin, state);
                }
            }
        }
        Ok(current_origin)
    }

    pub async fn export_storage_state(&self) -> Result<ChromeStorageState, CdpError> {
        self.save_storage_state().await
    }

    pub async fn save_storage_state(&self) -> Result<ChromeStorageState, CdpError> {
        let origin = self.capture_origins().await?;
        let cookies = self.get_cookies().await?;
        let origins = self.storage_origins.lock().await;
        let current = origins.get(&origin).cloned().unwrap_or_default();
        Ok(ChromeStorageState {
            origin,
            cookies,
            local_storage: current.local_storage,
            session_storage: current.session_storage,
            origins: origins.values().cloned().collect(),
        })
    }

    pub async fn restore_storage_state(&self, state: &ChromeStorageState) -> Result<(), CdpError> {
        self.restore_storage_for_url(state, self.url()).await
    }

    pub(super) async fn restore_storage_for_url(
        &self,
        state: &ChromeStorageState,
        initial_url: &str,
    ) -> Result<(), CdpError> {
        if !state.cookies.is_empty() {
            self.raw_cdp("Network.setCookies", json!({"cookies": state.cookies}))
                .await?;
        }
        let mut legacy = state.clone();
        if legacy.origin.is_empty()
            && (!legacy.local_storage.is_empty() || !legacy.session_storage.is_empty())
        {
            legacy.origin = initial_url.to_owned();
        }
        if let Some(origin) = canonical_origin(&legacy.origin) {
            legacy.origin = origin;
        }
        for entry in &mut legacy.origins {
            if let Some(origin) = canonical_origin(&entry.origin) {
                entry.origin = origin;
            }
        }
        let mut scripts = self.shared.storage_scripts.lock().await;
        for mut entry in legacy.all_origins() {
            let Some(origin) = canonical_origin(&entry.origin) else {
                continue;
            };
            entry.origin = origin.clone();
            if entry.local_storage.is_empty()
                && entry.session_storage.is_empty()
                && entry.indexed_db.is_empty()
            {
                continue;
            }
            if let Some(old) = scripts.get_mut(&origin) {
                remove_restore(&self.cdp, old).await?;
                scripts.remove(&origin);
            }
            let source = storage_restore_script(&entry);
            let id = self.register_document_script(&source).await?;
            let mut restore = StorageRestore {
                source,
                scripts: BTreeMap::from([(self.session_id.clone(), id)]),
            };
            for child in self.shared.child_frames.lock().await.iter() {
                let id =
                    register_restore(&self.cdp, &child.session_id, &restore.source, false).await?;
                restore.scripts.insert(child.session_id.clone(), id);
            }
            scripts.insert(origin, restore);
        }
        Ok(())
    }

    pub(super) async fn finish_storage_restore(&self) -> Result<(), CdpError> {
        let mut scripts = self.shared.storage_scripts.lock().await;
        if scripts.is_empty() {
            return Ok(());
        }
        let main = FrameRoute::main(&self.session_id);
        for route in
            std::iter::once(&main).chain(self.frame_routes.iter().filter(|r| r.frame_idx != 0))
        {
            let result = route.evaluate(&self.cdp, "(async () => { if (!globalThis.__farsiteStorageRestored) return null; await globalThis.__farsiteStorageRestorePromise; return location.origin; })()", true).await?;
            if let Some(origin) = result["result"]["value"].as_str()
                && let Some(restore) = scripts.get_mut(origin)
            {
                remove_restore(&self.cdp, restore).await?;
                scripts.remove(origin);
            }
        }
        Ok(())
    }
}

fn canonical_origin(raw: &str) -> Option<String> {
    let origin = url::Url::parse(raw).ok()?.origin();
    matches!(origin, url::Origin::Tuple(..)).then(|| origin.ascii_serialization())
}

fn storage_restore_script(entry: &OriginStorageState) -> String {
    let expected_origin = json!(entry.origin);
    let ls = json!(entry.local_storage);
    let ss = json!(entry.session_storage);
    let dbs = json!(entry.indexed_db);
    format!(
        "(function(){{\
           if (window.location.origin === {expected_origin} && !globalThis.__farsiteStorageRestored) {{\
             globalThis.__farsiteStorageRestored = true;\
             try {{ const ls = {ls}; for (const [k,v] of Object.entries(ls)) localStorage.setItem(k,v); }} catch(_){{}}\
             try {{ const ss = {ss}; for (const [k,v] of Object.entries(ss)) sessionStorage.setItem(k,v); }} catch(_){{}}\
             globalThis.__farsiteStorageRestorePromise = {dbs}.length ? window.__farsiteRestoreIndexedDb({dbs}) : Promise.resolve();\
           }}\
         }})();"
    )
}
