//! Unified cross-engine cookies, local/session storage, emulation, dialogs, and init scripts.

use super::{EngineTab, diag};
use crate::native_tab::Tab;
use farsite_js::JsEngine;
use farsite_net::NetClient;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, DialogAction, EmulateConfig, IpcResponse, StorageOp,
    StorageScope,
};
use farsite_semantic::SemanticOptions;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::Duration;

impl<'a> EngineTab<'a> {
    pub async fn storage_op(
        &mut self,
        scope: StorageScope,
        op: &StorageOp,
        partitioned_cookies: &mut Vec<(String, String, String)>,
        session_local: &mut BTreeMap<String, String>,
        session_session: &mut BTreeMap<String, String>,
    ) -> Result<IpcResponse, ActionDiagnostic> {
        let eng = self.engine_name();
        match (self, scope) {
            (Self::Native(t), _) => Ok(native_storage_op(
                scope,
                op,
                Some(t),
                partitioned_cookies,
                session_local,
                session_session,
            )),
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
                        Self::Native(_) => unreachable!(),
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
                        Self::Native(_) => unreachable!(),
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
                        Self::Native(_) => unreachable!(),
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
                        Self::Native(_) => unreachable!(),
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
                        format!("({obj}.removeItem({k}), JSON.stringify({{ key: {k}, deleted: true }}))")
                    }
                    StorageOp::Clear => {
                        format!("({obj}.clear(), JSON.stringify({{ cleared: true }}))")
                    }
                };
                let raw = this.eval_js(&expr, None, Duration::from_millis(500)).await?;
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
                let raw = this.eval_js(&expr, None, Duration::from_millis(2000)).await?;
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
                let raw = this.eval_js(&expr, None, Duration::from_millis(2000)).await?;
                Ok(IpcResponse::Json {
                    value: serde_json::from_str(&raw).unwrap_or_else(|_| json!({ "raw": raw })),
                })
            }
        }
    }

    async fn get_cookies_raw(&mut self) -> Result<Vec<Value>, ActionDiagnostic> {
        match self {
            Self::Native(_) => Ok(Vec::new()),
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
            Self::Native(t) => {
                let url = t.doc.borrow().url().to_string();
                let cookies: Vec<Value> = t
                    .js
                    .net_client()
                    .export_cookies_for_url(&url)
                    .into_iter()
                    .map(|(name, value)| json!({ "name": name, "value": value, "url": url }))
                    .collect();
                Ok(json!({
                    "origin": farsite_runtime::url_origin(&url),
                    "cookies": cookies,
                    "local_storage": t.js.local_storage_snapshot(),
                    "session_storage": t.js.session_storage_snapshot(),
                }))
            }
            Self::Chrome(t) => t
                .export_storage_state()
                .await
                .and_then(|st| serde_json::to_value(st).map_err(|e| farsite_cdp::CdpError::Launch(e.to_string())))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t
                .export_storage_state()
                .await
                .and_then(|st| serde_json::to_value(st).map_err(|e| farsite_bidi::BidiError::Launch(e.to_string())))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => t
                .export_storage_state()
                .await
                .and_then(|st| serde_json::to_value(st).map_err(|e| farsite_webkit::WebKitError::Launch(e.to_string())))
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
        }
    }

    pub async fn emulate(
        &mut self,
        cfg: &EmulateConfig,
        net: &NetClient,
        sem_opts: SemanticOptions,
    ) -> Result<Value, ActionDiagnostic> {
        match self {
            Self::Native(t) => {
                if let Some(off) = cfg.offline {
                    net.set_offline(off);
                }
                t.apply_emulate(cfg);
                let hdrs = t.profile.http_headers();
                let vp = t.profile.viewport;
                let dpr = t.profile.dpr;
                let ua = t.profile.user_agent.clone();
                net.set_default_headers(hdrs);
                Ok(json!({
                    "viewport": vp,
                    "dpr": dpr,
                    "user_agent": ua,
                    "offline": net.is_offline(),
                    "emulated": true,
                    "engine": "native",
                }))
            }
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
            Self::Native(t) => t.set_dialog_policy(action, prompt),
            Self::Chrome(t) => t.set_dialog_policy(action, prompt).await,
            Self::Firefox(t) => t.set_dialog_policy(action, prompt).await,
            Self::WebKit(t) => t.set_dialog_policy(action, prompt),
        }
    }

    pub async fn last_dialog_message(&mut self) -> Option<String> {
        match self {
            Self::Native(t) => t
                .js
                .eval("globalThis.__simLastDialog || ''")
                .ok()
                .filter(|s| !s.is_empty()),
            Self::Chrome(t) => t.last_dialog_message().await,
            Self::Firefox(t) => t.last_dialog_message().await,
            Self::WebKit(_) => None,
        }
    }

    pub async fn add_init_script(&mut self, script: &str) {
        match self {
            Self::Native(_) => {}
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

    pub fn clear_init_scripts(&mut self) {
        if let Self::WebKit(t) = self {
            t.clear_init_scripts();
        }
    }
}

/// Execute a Native session cookie/localStorage/sessionStorage operation with or without an open tab.
pub(crate) fn native_storage_op(
    scope: StorageScope,
    op: &StorageOp,
    tab: Option<&mut Tab>,
    partitioned_cookies: &mut Vec<(String, String, String)>,
    session_local: &mut BTreeMap<String, String>,
    session_session: &mut BTreeMap<String, String>,
) -> IpcResponse {
    match scope {
        StorageScope::Cookies => match op {
            StorageOp::Set { key, value } => {
                partitioned_cookies.retain(|(k, _, pk)| !(k == key && pk.is_empty()));
                partitioned_cookies.push((key.clone(), value.clone(), String::new()));
                IpcResponse::Json {
                    value: json!({ "key": key, "value": value, "set": true }),
                }
            }
            StorageOp::Get { key } => {
                let val = partitioned_cookies
                    .iter()
                    .rev()
                    .find(|(k, _, _)| k == key)
                    .map(|(_, v, _)| v.clone());
                IpcResponse::Json {
                    value: json!({ "key": key, "value": val }),
                }
            }
            StorageOp::SetPartitioned {
                key,
                value,
                partition_key,
            } => {
                partitioned_cookies.retain(|(k, _, pk)| !(k == key && pk == partition_key));
                partitioned_cookies.push((key.clone(), value.clone(), partition_key.clone()));
                IpcResponse::Json {
                    value: json!({
                        "key": key,
                        "partition_key": partition_key,
                        "partitioned": true,
                    }),
                }
            }
            StorageOp::List => {
                let pcs: Vec<Value> = partitioned_cookies
                    .iter()
                    .map(|(k, v, pk)| json!({ "name": k, "value": v, "partitionKey": pk }))
                    .collect();
                IpcResponse::Json {
                    value: json!({
                        "cookies": pcs,
                        "partitioned_cookies": pcs,
                        "note": "cookie jar is isolated per session",
                    }),
                }
            }
            StorageOp::Delete { key } => {
                let before = partitioned_cookies.len();
                partitioned_cookies.retain(|(k, _, _)| k != key);
                IpcResponse::Json {
                    value: json!({ "key": key, "deleted": partitioned_cookies.len() < before }),
                }
            }
            StorageOp::Clear => {
                partitioned_cookies.clear();
                IpcResponse::Text {
                    content: "cleared cookies".into(),
                }
            }
        },
        StorageScope::Local | StorageScope::Session => {
            let is_local = scope == StorageScope::Local;
            let store = if is_local {
                session_local
            } else {
                session_session
            };
            match op {
                StorageOp::List => {
                    let val = match tab {
                        Some(t) if is_local => serde_json::to_value(t.js.local_storage_snapshot()),
                        Some(t) => serde_json::to_value(t.js.session_storage_snapshot()),
                        None => serde_json::to_value(store),
                    }
                    .unwrap_or_default();
                    IpcResponse::Json { value: val }
                }
                StorageOp::Get { key } => {
                    let val = match tab {
                        Some(t) if is_local => t.js.local_storage_snapshot().get(key).cloned(),
                        Some(t) => t.js.session_storage_snapshot().get(key).cloned(),
                        None => store.get(key).cloned(),
                    };
                    IpcResponse::Json {
                        value: json!({ "key": key, "value": val }),
                    }
                }
                StorageOp::Set { key, value } | StorageOp::SetPartitioned { key, value, .. } => {
                    store.insert(key.clone(), value.clone());
                    if let Some(t) = tab {
                        if is_local {
                            t.js.set_local_storage(key.clone(), value.clone());
                        } else {
                            t.js.set_session_storage(key.clone(), value.clone());
                        }
                    }
                    IpcResponse::Text {
                        content: format!("set {key}"),
                    }
                }
                StorageOp::Delete { key } => {
                    let removed = store.remove(key).is_some();
                    if let Some(t) = tab {
                        let k = serde_json::to_string(key).unwrap_or_else(|_| "\"\"".into());
                        let js_store = if is_local { "localStorage" } else { "sessionStorage" };
                        let _ = t.js.eval(&format!("{js_store}.removeItem({k})"));
                    }
                    IpcResponse::Json {
                        value: json!({ "key": key, "deleted": removed }),
                    }
                }
                StorageOp::Clear => {
                    store.clear();
                    if let Some(t) = tab {
                        t.js.clear_storage(is_local);
                    }
                    IpcResponse::Text {
                        content: "cleared storage".into(),
                    }
                }
            }
        }
        StorageScope::IndexedDb => IpcResponse::Json {
            value: json!({ "databases": [], "count": 0, "engine": "native" }),
        },
        StorageScope::CacheStorage => IpcResponse::Json {
            value: json!({ "caches": [], "count": 0, "engine": "native" }),
        },
    }
}
