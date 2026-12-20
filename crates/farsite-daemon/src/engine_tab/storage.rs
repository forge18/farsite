//! Unified cross-engine cookies, local/session storage, emulation, dialogs, and init scripts.

use super::{EngineTab, diag};
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, IpcResponse, StorageOp,
    StorageScope,
};
use farsite_semantic::SemanticOptions;
use serde_json::{Value, json};
use std::time::Duration;

impl<'a> EngineTab<'a> {
    pub async fn storage_op(
        &mut self,
        scope: StorageScope,
        op: &StorageOp,
    ) -> Result<IpcResponse, ActionDiagnostic> {
        let eng = self.engine_name();
        match (self, scope) {
            (this, StorageScope::Cookies) => match op {
                StorageOp::List => {
                    let cookies = this.get_cookies_raw().await?;
                    Ok(IpcResponse::Json {
                        value: json!({ "cookies": cookies }),
                    })
                }
                StorageOp::Get { key } => {
                    let cookies = this.get_cookies_raw().await?;
                    let val = cookies
                        .iter()
                        .find(|c| c["name"].as_str() == Some(key.as_str()))
                        .and_then(|c| c["value"].as_str())
                        .map(ToString::to_string);
                    Ok(IpcResponse::Json {
                        value: json!({ "key": key, "value": val, "engine": eng }),
                    })
                }
                StorageOp::Set { key, value } => {
                    match this {
                        Self::Chrome(t) => t
                            .set_cookie(key, value)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::Firefox(t) => t
                            .set_cookie(key, value)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::WebKit(t) => t
                            .set_cookie(key, value)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                    }
                    Ok(IpcResponse::Json {
                        value: json!({ "key": key, "value": value, "set": true, "engine": eng }),
                    })
                }
                StorageOp::SetPartitioned {
                    key,
                    value,
                    partition_key,
                } => {
                    match this {
                        Self::Chrome(t) => t
                            .set_partitioned_cookie(key, value, partition_key)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::Firefox(t) => t
                            .set_partitioned_cookie(key, value, partition_key)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::WebKit(t) => t
                            .set_cookie(key, value)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                    }
                    Ok(IpcResponse::Json {
                        value: json!({
                            "key": key,
                            "partition_key": partition_key,
                            "partitioned": true,
                            "engine": eng,
                        }),
                    })
                }
                StorageOp::Delete { key } => {
                    match this {
                        Self::Chrome(t) => t
                            .delete_cookie(key)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::Firefox(t) => t
                            .delete_cookie(key)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::WebKit(t) => t
                            .delete_cookie(key)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                    }
                    Ok(IpcResponse::Json {
                        value: json!({ "key": key, "deleted": true, "engine": eng }),
                    })
                }
                StorageOp::Clear => {
                    match this {
                        Self::Chrome(t) => t
                            .clear_cookies()
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::Firefox(t) => t
                            .clear_cookies()
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::WebKit(t) => t
                            .clear_cookies()
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                    }
                    Ok(IpcResponse::Json {
                        value: json!({ "cleared": true, "engine": eng }),
                    })
                }
            },
            (this, StorageScope::Local | StorageScope::Session) => {
                let obj = if scope == StorageScope::Local {
                    "localStorage"
                } else {
                    "sessionStorage"
                };
                let expr = match op {
                    StorageOp::List => format!("JSON.stringify(Object.assign({{}}, {obj}))"),
                    StorageOp::Get { key } => {
                        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
                        format!("JSON.stringify({{ key: {k}, value: {obj}.getItem({k}) }})")
                    }
                    StorageOp::Set { key, value }
                    | StorageOp::SetPartitioned { key, value, .. } => {
                        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
                        let v = serde_json::to_string(value).unwrap_or_else(|_| "\"\"".into());
                        format!("({obj}.setItem({k}, {v}), JSON.stringify({{ set: {k} }}))")
                    }
                    StorageOp::Delete { key } => {
                        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
                        format!(
                            "({obj}.removeItem({k}), JSON.stringify({{ key: {k}, deleted: true }}))"
                        )
                    }
                    StorageOp::Clear => {
                        format!("({obj}.clear(), JSON.stringify({{ cleared: true }}))")
                    }
                };
                let raw = this
                    .eval_js(&expr, None, Duration::from_millis(500))
                    .await?;
                Ok(IpcResponse::Json {
                    value: serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw })),
                })
            }
            (this, StorageScope::IndexedDb) => {
                let expr = match op {
                    StorageOp::List => "(async () => { \
                        if (!globalThis.indexedDB) return JSON.stringify({ databases: [], supported: false }); \
                        if (typeof indexedDB.databases === 'function') { \
                            const dbs = await indexedDB.databases(); \
                            return JSON.stringify({ databases: dbs.map(d => ({ name: d.name, version: d.version })), count: dbs.length }); \
                        } \
                        return JSON.stringify({ databases: [], note: 'indexedDB.databases() unsupported in this engine' }); \
                    })()".to_string(),
                    StorageOp::Delete { key } => {
                        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
                        format!("(async () => {{ \
                            if (!globalThis.indexedDB) return JSON.stringify({{ deleted: false }}); \
                            await new Promise((res) => {{ const r = indexedDB.deleteDatabase({k}); r.onsuccess = r.onerror = r.onblocked = () => res(); }}); \
                            return JSON.stringify({{ database: {k}, deleted: true }}); \
                        }})()")
                    }
                    StorageOp::Clear => "(async () => { \
                        if (!globalThis.indexedDB || typeof indexedDB.databases !== 'function') return JSON.stringify({ cleared: 0 }); \
                        const dbs = await indexedDB.databases(); \
                        let cleared = 0; \
                        for (const d of dbs) { \
                            if (!d.name) continue; \
                            await new Promise((res) => { const r = indexedDB.deleteDatabase(d.name); r.onsuccess = r.onerror = r.onblocked = () => res(); }); \
                            cleared++; \
                        } \
                        return JSON.stringify({ cleared }); \
                    })()".to_string(),
                    _ => "JSON.stringify({ note: 'use list, delete <db>, or clear for indexeddb' })".to_string(),
                };
                let raw = this
                    .eval_js(&expr, None, Duration::from_millis(2000))
                    .await?;
                Ok(IpcResponse::Json {
                    value: serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw })),
                })
            }
            (this, StorageScope::CacheStorage) => {
                let expr = match op {
                    StorageOp::List => "(async () => { \
                        if (!globalThis.caches) return JSON.stringify({ caches: [], supported: false }); \
                        const names = await caches.keys(); \
                        const out = []; \
                        for (const n of names) { \
                            const c = await caches.open(n); \
                            const reqs = await c.keys(); \
                            out.push({ name: n, entries: reqs.length, urls: reqs.slice(0, 20).map(r => r.url) }); \
                        } \
                        return JSON.stringify({ caches: out, count: out.length }); \
                    })()".to_string(),
                    StorageOp::Delete { key } => {
                        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
                        format!("(async () => {{ \
                            const ok = globalThis.caches ? await caches.delete({k}) : false; \
                            return JSON.stringify({{ cache: {k}, deleted: ok }}); \
                        }})()")
                    }
                    StorageOp::Clear => "(async () => { \
                        if (!globalThis.caches) return JSON.stringify({ cleared: 0 }); \
                        const names = await caches.keys(); \
                        let cleared = 0; \
                        for (const n of names) { if (await caches.delete(n)) cleared++; } \
                        return JSON.stringify({ cleared }); \
                    })()".to_string(),
                    _ => "JSON.stringify({ note: 'use list, delete <cache>, or clear for cache storage' })".to_string(),
                };
                let raw = this
                    .eval_js(&expr, None, Duration::from_millis(2000))
                    .await?;
                Ok(IpcResponse::Json {
                    value: serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw })),
                })
            }
        }
    }

    pub(crate) async fn get_cookies_raw(&mut self) -> Result<Vec<Value>, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .export_storage_state()
                .await
                .map(|st| st.cookies)
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .export_storage_state()
                .await
                .map(|st| st.cookies)
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .get_cookies()
                .await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn export_storage_state_json(&mut self) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .export_storage_state()
                .await
                .and_then(|st| {
                    serde_json::to_value(st)
                        .map_err(|e| farsite_cdp::CdpError::Launch(e.to_string()))
                })
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .export_storage_state()
                .await
                .and_then(|st| {
                    serde_json::to_value(st)
                        .map_err(|e| farsite_bidi::BidiError::Launch(e.to_string()))
                })
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .export_storage_state()
                .await
                .and_then(|st| {
                    serde_json::to_value(st)
                        .map_err(|e| farsite_webkit::WebKitError::Launch(e.to_string()))
                })
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn emulate(
        &mut self,
        cfg: &EmulateConfig,
        sem_opts: SemanticOptions,
    ) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t
                .emulate(cfg)
                .await
                .map(|()| json!({ "emulated": true, "engine": "chrome" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .emulate(cfg)
                .await
                .map(|()| json!({ "emulated": true, "engine": "firefox" }))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => {
                t.emulate(cfg)
                    .await
                    .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?;
                let _ = t.refresh_snapshot(sem_opts).await;
                Ok(json!({ "emulated": true, "engine": "webkit" }))
            }
        }
    }

    pub async fn set_dialog_policy(&mut self, action: DialogAction, prompt: Option<String>) {
        match self {
            Self::Chrome(t) => t.set_dialog_policy(action, prompt).await,
            Self::Firefox(t) => t.set_dialog_policy(action, prompt).await,
            Self::WebKit(t) => t.set_dialog_policy(action, prompt),
        }
    }

    pub async fn last_dialog_message(&mut self) -> Option<String> {
        match self {
            Self::Chrome(t) => t.last_dialog_message().await,
            Self::Firefox(t) => t.last_dialog_message().await,
            Self::WebKit(t) => t.last_dialog_message().await,
        }
    }

    pub async fn add_init_script(&mut self, script: &str) {
        match self {
            Self::Chrome(t) => {
                let _ = t.add_init_script(script).await;
            }
            Self::Firefox(t) => {
                let _ = t.add_init_script(script).await;
            }
            Self::WebKit(t) => {
                t.add_init_script(script.to_string()).await;
            }
        }
    }

    pub async fn clear_init_scripts(&mut self) {
        match self {
            Self::Chrome(t) => {
                let _ = t.clear_init_scripts().await;
            }
            Self::Firefox(t) => {
                let _ = t.clear_init_scripts().await;
            }
            Self::WebKit(t) => {
                t.clear_init_scripts();
            }
        }
    }
}
