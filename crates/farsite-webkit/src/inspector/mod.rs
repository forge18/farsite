//! Browser contexts and per-page inspector state.

mod events;
mod network;
mod storage;
mod upstream;
mod workers;
pub(crate) use upstream::cookie_matches;

use crate::pipe::{Pipe, transport};
use crate::session::WebKitNetworkEntry;
use crate::transport::WebKitError;
use farsite_net::RouteInterceptor;
use farsite_proto::{DialogAction, EmulateConfig, HttpPolicy};
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Mutex as AsyncMutex, Notify};

static WORKER_EVAL_ID: AtomicU64 = AtomicU64::new(1);

#[derive(Clone)]
pub(crate) struct PageSettings {
    pub viewport: (u32, u32),
    pub bootstrap: String,
    pub policy: HttpPolicy,
    pub routes: RouteInterceptor,
    pub headers: Vec<(String, String)>,
    pub auth_origin: Option<String>,
    pub upstream: reqwest::Client,
    pub dialog: (DialogAction, Option<String>),
    pub emulation: EmulateConfig,
}

impl std::fmt::Debug for PageSettings {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let header_names = self
            .headers
            .iter()
            .map(|(name, _)| name)
            .collect::<Vec<_>>();
        formatter
            .debug_struct("PageSettings")
            .field("viewport", &self.viewport)
            .field("bootstrap", &self.bootstrap)
            .field("policy", &self.policy)
            .field("routes", &self.routes)
            .field("headers", &header_names)
            .field("auth_origin", &self.auth_origin)
            .field("upstream", &"[configured]")
            .field("dialog", &self.dialog)
            .field("emulation", &self.emulation)
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct PageState {
    pub settings: PageSettings,
    pub target: String,
    pub ready: bool,
    pub error: Option<String>,
    pub targets: HashSet<String>,
    pub frame_targets: HashSet<String>,
    pub storage_origins: BTreeMap<String, farsite_runtime::state::OriginStorageState>,
    pub storage_restores: BTreeMap<String, farsite_runtime::state::OriginStorageState>,
    pub restore_generation: u64,
    workers: BTreeMap<String, workers::Worker>,
    pub contexts: HashMap<(String, String), i64>,
    pub frame_ids: HashMap<String, u64>,
    pub epoch: u64,
    pub loader: String,
    pub document_url: String,
    pub request_documents: HashMap<(String, String), String>,
    pub navigation_error: Option<(String, String)>,
    pub last_dialog: Option<String>,
    pub popups: Vec<String>,
    pub pending_window: bool,
    pub requests: BTreeMap<u64, WebKitNetworkEntry>,
    pub request_ids: HashMap<(String, String), u64>,
    pub next_request: u64,
    pub in_flight: HashSet<(String, String)>,
    pub effective_requests: HashMap<(String, String), Value>,
    pub response_bypassed: HashSet<(String, String)>,
    pub chooser: Option<(String, String)>,
    pub mouse: (i32, i32),
    pub buttons: u8,
    pub modifiers: u8,
    pub downloads: Vec<Value>,
}

impl PageState {
    pub fn context_for_frame(&self, frame: &str) -> Option<(String, i64)> {
        self.contexts
            .get(&(self.target.clone(), frame.to_string()))
            .map(|context| (self.target.clone(), *context))
            .or_else(|| {
                self.contexts
                    .iter()
                    .find(|((target, id), _)| self.frame_targets.contains(target) && id == frame)
                    .map(|((target, _), context)| (target.clone(), *context))
            })
    }
}

#[derive(Debug)]
pub(crate) struct Page {
    pub id: String,
    pub context: String,
    pub pipe: Arc<Pipe>,
    pub state: Mutex<PageState>,
    pub changed: Notify,
    bootstrap_lock: AsyncMutex<()>,
}

impl Page {
    fn new(id: String, context: String, pipe: Arc<Pipe>, settings: PageSettings) -> Self {
        Self {
            id,
            context,
            pipe,
            changed: Notify::new(),
            bootstrap_lock: AsyncMutex::new(()),
            state: Mutex::new(PageState {
                settings,
                target: String::new(),
                ready: false,
                error: None,
                targets: HashSet::new(),
                frame_targets: HashSet::new(),
                storage_origins: BTreeMap::new(),
                storage_restores: BTreeMap::new(),
                restore_generation: 0,
                workers: BTreeMap::new(),
                contexts: HashMap::new(),
                frame_ids: HashMap::new(),
                epoch: 1,
                loader: String::new(),
                document_url: String::new(),
                request_documents: HashMap::new(),
                navigation_error: None,
                last_dialog: None,
                popups: Vec::new(),
                pending_window: false,
                requests: BTreeMap::new(),
                request_ids: HashMap::new(),
                next_request: 1,
                in_flight: HashSet::new(),
                effective_requests: HashMap::new(),
                response_bypassed: HashSet::new(),
                chooser: None,
                mouse: (0, 0),
                buttons: 0,
                modifiers: 0,
                downloads: Vec::new(),
            }),
        }
    }

    pub async fn proxy(&self, method: &str, params: Value) -> Result<Value, WebKitError> {
        self.pipe.proxy(&self.id, method, params).await
    }

    pub async fn target(&self, method: &str, params: Value) -> Result<Value, WebKitError> {
        let target = self.state.lock().unwrap().target.clone();
        self.pipe.target(&self.id, &target, method, params).await
    }

    pub async fn context_call(
        &self,
        method: &str,
        mut params: Value,
    ) -> Result<Value, WebKitError> {
        params["browserContextId"] = json!(self.context);
        self.pipe.root(method, params).await
    }

    pub async fn evaluate(
        &self,
        expr: &str,
        context: Option<i64>,
        by_value: bool,
    ) -> Result<Value, WebKitError> {
        let target = self.state.lock().unwrap().target.clone();
        self.evaluate_on_target(&target, expr, context, by_value)
            .await
    }

    pub(crate) async fn eval_worker_value(
        &self,
        id: &str,
        expression: &str,
    ) -> Result<String, WebKitError> {
        let worker = self
            .state
            .lock()
            .unwrap()
            .workers
            .get(id)
            .cloned()
            .ok_or_else(|| transport(format!("unknown worker {id}")))?;
        if worker.worker_id == worker.target {
            return self.eval_worker(id, expression).await;
        }
        let slot = format!(
            "__farsite_worker_eval_{}",
            WORKER_EVAL_ID.fetch_add(1, Ordering::Relaxed)
        );
        let slot_js = json!(slot);
        let source = format!(
            "(()=>{{const stringify=r=>typeof r==='string'?r:r===undefined?'undefined':JSON.stringify(r);const r=(0,eval)({});if(r&&typeof r.then==='function'){{globalThis[{slot_js}]=Promise.resolve(r).then(stringify);return {{promise:true}}}}return {{value:stringify(r)}}}})()",
            json!(expression)
        );
        let result = self
            .pipe
            .worker(
                &self.id,
                &worker.target,
                &worker.worker_id,
                "Runtime.evaluate",
                json!({"expression":source,"returnByValue":true,"awaitPromise":true}),
            )
            .await?;
        if result["wasThrown"] == true {
            return Err(transport(format!(
                "JavaScript: {}",
                result["result"]["description"]
            )));
        }
        if result["result"]["value"]["promise"] == true {
            let promise = self
                .pipe
                .worker(
                    &self.id,
                    &worker.target,
                    &worker.worker_id,
                    "Runtime.evaluate",
                    json!({"expression":format!("globalThis[{slot_js}]"),"returnByValue":false}),
                )
                .await;
            let awaited = match promise {
                Ok(promise) => match promise["result"]["objectId"].as_str() {
                    Some(object_id) => {
                        self.pipe
                            .worker(
                                &self.id,
                                &worker.target,
                                &worker.worker_id,
                                "Runtime.awaitPromise",
                                json!({"promiseObjectId":object_id,"returnByValue":true}),
                            )
                            .await
                    }
                    None => Err(transport("worker promise handle is unavailable")),
                },
                Err(error) => Err(error),
            };
            let _ = self
                .pipe
                .worker(
                    &self.id,
                    &worker.target,
                    &worker.worker_id,
                    "Runtime.evaluate",
                    json!({"expression":format!("delete globalThis[{slot_js}]"),"returnByValue":true}),
                )
                .await;
            let result = awaited?;
            if result["wasThrown"] == true {
                return Err(transport(format!(
                    "JavaScript: {}",
                    result["result"]["description"]
                )));
            }
            return Ok(result["result"]["value"]
                .as_str()
                .unwrap_or("undefined")
                .to_string());
        }
        Ok(result["result"]["value"]["value"]
            .as_str()
            .unwrap_or("undefined")
            .to_string())
    }

    pub async fn evaluate_on_target(
        &self,
        target: &str,
        expr: &str,
        context: Option<i64>,
        by_value: bool,
    ) -> Result<Value, WebKitError> {
        let mut params = json!({"expression":expr,"returnByValue":false,"emulateUserGesture":true});
        if let Some(id) = context {
            params["contextId"] = json!(id);
        }
        let mut value = self
            .pipe
            .target(&self.id, target, "Runtime.evaluate", params)
            .await?;
        if value["result"]["className"] == "Promise" || value["result"]["subtype"] == "promise" {
            value = self
                .pipe
                .target(
                    &self.id,
                    target,
                    "Runtime.awaitPromise",
                    json!({
                        "promiseObjectId":value["result"]["objectId"],"returnByValue":by_value
                    }),
                )
                .await?;
        }
        if value["wasThrown"] == true {
            return Err(transport(format!(
                "JavaScript: {}",
                value["result"]["description"]
            )));
        }
        let obj = &value["result"];
        if !by_value {
            return Ok(obj.clone());
        }
        if let Some(v) = obj.get("value") {
            return Ok(v.clone());
        }
        if let Some(id) = obj["objectId"].as_str() {
            let result = self.pipe.target(&self.id, target, "Runtime.callFunctionOn", json!({
                "objectId":id,"functionDeclaration":"function(){return this}","returnByValue":true
            })).await?;
            let _ = self
                .pipe
                .target(
                    &self.id,
                    target,
                    "Runtime.releaseObject",
                    json!({"objectId":id}),
                )
                .await;
            return Ok(result["result"]["value"].clone());
        }
        Ok(Value::Null)
    }

    pub async fn wait_ready(&self) -> Result<(), WebKitError> {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let notified = self.changed.notified();
                {
                    let state = self.state.lock().unwrap();
                    if let Some(e) = &state.error {
                        return Err(transport(e.clone()));
                    }
                    if state.ready {
                        return Ok(());
                    }
                }
                notified.await;
            }
        })
        .await
        .map_err(|_| transport("timed out waiting for inspector target"))?
    }

    pub async fn set_files(
        &self,
        target: &str,
        object: &str,
        paths: &[String],
    ) -> Result<(), WebKitError> {
        let mut normalized = Vec::new();
        for path in paths {
            let p = farsite_proto::normalize_os_path(path);
            let p = std::fs::canonicalize(p).map_err(|e| transport(format!("{path}: {e}")))?;
            std::fs::File::open(&p).map_err(|e| transport(format!("{path}: {e}")))?;
            if !p.is_file() {
                return Err(transport(format!("{path} is not a file")));
            }
            normalized.push(farsite_proto::format_display_path(&p));
        }
        self.pipe
            .root(
                "Playwright.grantFileReadAccess",
                json!({"pageProxyId":self.id,"paths":normalized}),
            )
            .await?;
        self.pipe
            .target(
                &self.id,
                target,
                "DOM.setInputFiles",
                json!({"objectId":object,"paths":normalized}),
            )
            .await?;
        Ok(())
    }
}

#[derive(Debug)]
pub(crate) struct Browser {
    pub pipe: Arc<Pipe>,
    pages: Mutex<HashMap<String, Arc<Page>>>,
    pending_page: Mutex<Option<(String, PageSettings)>>,
    create_lock: AsyncMutex<()>,
    changed: Notify,
    pub download_dir: PathBuf,
}

impl Browser {
    pub fn new(
        pipe: Arc<Pipe>,
        events: tokio::sync::mpsc::UnboundedReceiver<Value>,
        download_dir: PathBuf,
    ) -> Arc<Self> {
        let browser = Arc::new(Self {
            pipe,
            pages: Mutex::default(),
            pending_page: Mutex::default(),
            create_lock: AsyncMutex::default(),
            changed: Notify::new(),
            download_dir,
        });
        tokio::spawn(events::run(Arc::downgrade(&browser), events));
        browser
    }

    pub async fn create_context(
        &self,
        ignore: bool,
        proxy: Option<&str>,
    ) -> Result<String, WebKitError> {
        let mut params = json!({});
        if let Some(proxy) = proxy {
            params["proxyServer"] = json!(proxy);
        }
        let context = self.pipe.root("Playwright.createContext", params).await?["browserContextId"]
            .as_str()
            .ok_or_else(|| transport("missing browser context id"))?
            .to_string();
        let result = async {
            self.pipe
                .root(
                    "Playwright.setIgnoreCertificateErrors",
                    json!({"browserContextId":context,"ignore":ignore}),
                )
                .await?;
            self.pipe.root("Playwright.setDownloadBehavior", json!({
                "browserContextId":context,"behavior":"allow","downloadPath":self.download_dir
            })).await?;
            Ok::<_, WebKitError>(())
        }
        .await;
        if let Err(e) = result {
            let _ = self
                .pipe
                .root(
                    "Playwright.deleteContext",
                    json!({"browserContextId":context}),
                )
                .await;
            return Err(e);
        }
        Ok(context)
    }

    pub async fn create_page(
        &self,
        context: &str,
        settings: PageSettings,
    ) -> Result<Arc<Page>, WebKitError> {
        let _lock = self.create_lock.lock().await;
        *self.pending_page.lock().unwrap() = Some((context.to_string(), settings));
        let result = self
            .pipe
            .root("Playwright.createPage", json!({"browserContextId":context}))
            .await;
        if result.is_err() {
            *self.pending_page.lock().unwrap() = None;
        }
        let id = result?["pageProxyId"]
            .as_str()
            .ok_or_else(|| transport("missing page proxy id"))?
            .to_string();
        let page = tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let notified = self.changed.notified();
                if let Some(page) = self.page(&id) {
                    break page;
                }
                notified.await;
            }
        })
        .await
        .map_err(|_| transport("page proxy creation timed out"))?;
        *self.pending_page.lock().unwrap() = None;
        if let Err(e) = page.wait_ready().await {
            let _ = self.close_page(&id).await;
            return Err(e);
        }
        Ok(page)
    }

    pub fn page(&self, id: &str) -> Option<Arc<Page>> {
        self.pages.lock().unwrap().get(id).cloned()
    }

    pub async fn close_page(&self, id: &str) -> Result<(), WebKitError> {
        self.pipe
            .root("Playwright.closePage", json!({"pageProxyId":id}))
            .await?;
        self.pages.lock().unwrap().remove(id);
        Ok(())
    }
}

static BROWSERS: Mutex<Option<HashMap<String, Weak<Browser>>>> = Mutex::new(None);

pub(crate) fn register(key: String, browser: &Arc<Browser>) {
    BROWSERS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(key, Arc::downgrade(browser));
}

pub(crate) fn lookup(key: &str) -> Option<Arc<Browser>> {
    BROWSERS.lock().unwrap().as_ref()?.get(key)?.upgrade()
}

pub(crate) fn unregister(key: &str) {
    if let Some(browsers) = BROWSERS.lock().unwrap().as_mut() {
        browsers.remove(key);
    }
}

#[cfg(test)]
mod test_support;
