//! Unified cross-engine cookies, local/session storage, emulation, dialogs, and init scripts.

use super::{EngineTab, diag};
use base64::Engine as _;
use farsite_proto::{
    ActionDiagnostic, CacheStorageOp, DiagnosticCode, DialogAction, EmulateConfig, IndexedDbOp,
    IpcResponse, StorageOp, StorageScope,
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
        match (scope, op) {
            (StorageScope::IndexedDb, StorageOp::IndexedDb { operation }) => {
                return self.indexed_db_op(operation).await;
            }
            (StorageScope::CacheStorage, StorageOp::CacheStorage { operation }) => {
                return self.cache_storage_op(operation).await;
            }
            (_, StorageOp::IndexedDb { .. } | StorageOp::CacheStorage { .. }) => {
                return Err(diag(
                    DiagnosticCode::Detached,
                    "storage operation does not match scope",
                ));
            }
            _ => {}
        }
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
                        .map(|cookie| decode_cookie_value(&cookie["value"])).transpose()?.flatten();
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
                            .set_partitioned_cookie(key, value, partition_key, true)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::Firefox(t) => t
                            .set_partitioned_cookie(key, value, partition_key)
                            .await
                            .map_err(|e| diag(DiagnosticCode::Detached, e.to_string()))?,
                        Self::WebKit(_) => return Err(diag(DiagnosticCode::Detached,
                            "partitioned cookies are unsupported on WebKit")),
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
                StorageOp::IndexedDb { .. } | StorageOp::CacheStorage { .. } => unreachable!(),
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
                    StorageOp::IndexedDb { .. } | StorageOp::CacheStorage { .. } => unreachable!(),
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
                            await new Promise((res, rej) => {{ const r = indexedDB.deleteDatabase({k}); r.onsuccess = () => res(); r.onerror = () => rej(r.error); r.onblocked = () => rej(new Error(\"IndexedDB delete blocked\")); }}); \
                            return JSON.stringify({{ database: {k}, deleted: true }}); \
                        }})()")
                    }
                    StorageOp::Clear => "(async () => { \
                        if (!globalThis.indexedDB || typeof indexedDB.databases !== 'function') return JSON.stringify({ cleared: 0 }); \
                        const dbs = await indexedDB.databases(); \
                        let cleared = 0; \
                        for (const d of dbs) { \
                            if (!d.name) continue; \
                            await new Promise((res, rej) => { const r = indexedDB.deleteDatabase(d.name); r.onsuccess = () => res(); r.onerror = () => rej(r.error); r.onblocked = () => rej(new Error(\"IndexedDB delete blocked\")); }); \
                            cleared++; \
                        } \
                        return JSON.stringify({ cleared }); \
                    })()".to_string(),
                    _ => return Err(diag(DiagnosticCode::Detached, "use the indexeddb record operations for get/set; generic operations are unsupported")),
                };
                let raw = this
                    .eval_js(&expr, None, Duration::from_millis(2000))
                    .await?;
                Ok(IpcResponse::Json {
                    value: serde_json::from_str(&raw)
                        .map_err(|_| diag(DiagnosticCode::Detached, raw))?,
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
                    _ => return Err(diag(DiagnosticCode::Detached, "generic cache storage get/set is unsupported; use cache inspection")),
                };
                let raw = this
                    .eval_js(&expr, None, Duration::from_millis(2000))
                    .await?;
                Ok(IpcResponse::Json {
                    value: serde_json::from_str(&raw)
                        .map_err(|_| diag(DiagnosticCode::Detached, raw))?,
                })
            }
        }
    }

    async fn storage_eval(&mut self, expression: &str) -> Result<IpcResponse, ActionDiagnostic> {
        let raw = self
            .eval_js(expression, None, Duration::from_secs(5))
            .await?;
        let result: Value =
            serde_json::from_str(&raw).map_err(|_| diag(DiagnosticCode::Detached, raw))?;
        if let Some(error) = result["error"].as_str() {
            return Err(diag(DiagnosticCode::Detached, error));
        }
        Ok(IpcResponse::Json { value: result })
    }

    async fn indexed_db_op(
        &mut self,
        operation: &IndexedDbOp,
    ) -> Result<IpcResponse, ActionDiagnostic> {
        let op = serde_json::to_string(operation).expect("serializable indexeddb operation");
        let expression = format!(
            r#"(async () => {{
            try {{
                const op = {op};
                const db = await new Promise((resolve, reject) => {{
                    const r = indexedDB.open(op.database);
                    let blocked = false;
                    r.onblocked = () => {{ blocked = true; reject(new Error('IndexedDB open blocked')); }};
                    r.onerror = () => reject(r.error);
                    r.onupgradeneeded = () => {{ r.transaction.abort(); reject(new Error('Database not found: ' + op.database)); }};
                    r.onsuccess = () => {{ if (blocked) r.result.close(); else resolve(r.result); }};
                }});
                try {{
                    const write = op.op === 'put' || op.op === 'delete_key';
                    const result = await new Promise((resolve, reject) => {{
                        const tx = db.transaction(op.store, write ? 'readwrite' : 'readonly');
                        const store = tx.objectStore(op.store);
                        let value;
                        tx.oncomplete = () => resolve(value);
                        tx.onerror = () => reject(tx.error || new Error('IndexedDB transaction failed'));
                        tx.onabort = () => reject(tx.error || new Error('IndexedDB transaction aborted'));
                        if (op.op === 'inspect') {{
                            const records = [];
                            value = {{key_path: store.keyPath, auto_increment: store.autoIncrement, records}};
                            const cursor = store.openCursor();
                            cursor.onsuccess = () => {{
                                const c = cursor.result;
                                if (c) {{ records.push({{key: c.key, value: c.value}}); c.continue(); }}
                            }};
                        }} else {{
                            const r = op.op === 'get' ? store.get(op.key)
                                : op.op === 'put' ? (op.key == null ? store.put(op.value) : store.put(op.value, op.key))
                                : store.delete(op.key);
                            r.onsuccess = () => {{
                                value = op.op === 'get' ? {{key: op.key, found: r.result !== undefined, value: r.result ?? null}}
                                    : op.op === 'put' ? {{key: r.result, put: true}}
                                    : {{key: op.key, deleted: true}};
                            }};
                        }}
                    }});
                    return JSON.stringify({{database: op.database, store: op.store, ...result}});
                }} finally {{ db.close(); }}
            }} catch (e) {{ return JSON.stringify({{error: String(e)}}); }}
        }})()"#
        );
        self.storage_eval(&expression).await
    }

    async fn cache_storage_op(
        &mut self,
        operation: &CacheStorageOp,
    ) -> Result<IpcResponse, ActionDiagnostic> {
        let CacheStorageOp::Inspect { cache, url } = operation;
        let cache = json!(cache);
        let url = json!(url);
        let expression = format!(
            r#"(async () => {{
            try {{
                const name = {cache}, url = {url};
                if (!(await caches.has(name))) throw new Error('Cache not found: ' + name);
                const cache = await caches.open(name);
                const requests = url ? [new Request(url)] : await cache.keys();
                const entries = [];
                for (const request of requests) {{
                    const response = await cache.match(request);
                    if (!response) continue;
                    entries.push({{url: request.url, status: response.status,
                        headers: Object.fromEntries(response.headers),
                        preview: (await response.text()).slice(0, 400)}});
                }}
                return JSON.stringify({{cache: name, count: entries.length, entries}});
            }} catch (e) {{ return JSON.stringify({{error: String(e)}}); }}
        }})()"#
        );
        self.storage_eval(&expression).await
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
        let _ = self.add_init_script_checked(script).await;
    }

    pub(crate) async fn add_init_script_checked(&mut self, script: &str) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t.add_init_script(script).await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t.add_init_script(script).await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => {
                t.add_init_script(script.to_string()).await;
                Ok(())
            }
        }
    }

    pub async fn clear_init_scripts(&mut self) {
        let _ = self.clear_init_scripts_checked().await;
    }

    pub(crate) async fn clear_init_scripts_checked(&mut self) -> Result<(), ActionDiagnostic> {
        match self {
            Self::Chrome(t) => t.clear_init_scripts().await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::Firefox(t) => t.clear_init_scripts().await
                .map_err(|e| diag(DiagnosticCode::Detached, e.to_string())),
            Self::WebKit(t) => {
                t.clear_init_scripts();
                Ok(())
            }
        }
    }
}

fn decode_cookie_value(value: &Value) -> Result<Option<String>, ActionDiagnostic> {
    if let Some(value) = value.as_str() {
        return Ok(Some(value.to_owned()));
    }
    if let Some(raw) = value["value"].as_str() {
        if value["type"] == "base64" {
            let bytes = base64::engine::general_purpose::STANDARD.decode(raw)
                .map_err(|e| diag(DiagnosticCode::Detached, format!("invalid base64 cookie: {e}")))?;
            return String::from_utf8(bytes).map(Some)
                .map_err(|e| diag(DiagnosticCode::Detached, format!("cookie is not UTF-8: {e}")));
        }
        if value["type"] == "string" {
            return Ok(Some(raw.to_owned()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    //! Typed protocol cookie values must survive browser storage reads.

    use super::*;

    #[test]
    fn cookie_value_decodes_bidi_bytes() {
        assert_eq!(decode_cookie_value(&json!({"type":"base64","value":"aGk="})).unwrap(), Some("hi".into()));
        assert_eq!(decode_cookie_value(&json!({"type":"string","value":""})).unwrap(), Some(String::new()));
        assert!(decode_cookie_value(&json!({"type":"base64","value":"!"})).is_err());
    }
}
