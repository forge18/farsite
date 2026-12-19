//! `QuickJS-ng` (`rquickjs 0.15`) implementation of [`JsEngine`].
//!
//! Strict short-lived borrow discipline: every `__sim_*` host function borrows
//! `Rc<RefCell<SimDocument>>` for a single atomic read or `SimMutator` write and drops
//! the borrow immediately before returning to JS, preventing re-entrant borrow panics.

use crate::canvas2d::{Canvas2dStore, CanvasSurface};
use crate::engine::{ConsoleEntry, DrainStats, EventInit, EventOutcome, JsEngine, JsError};
use rquickjs::{CatchResultExt, Context, Function, Runtime};
use farsite_dom::{DomNodeId, SimDocument};
use farsite_net::NetClient;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc::{self, UnboundedReceiver as Receiver, UnboundedSender as Sender};
use url::Url;

const BOOTSTRAP_JS: &str = include_str!("bootstrap.js");
const DEFAULT_JS_DEADLINE_MS: u64 = 2_000;

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct DeadlineGuard {
    slot: Arc<AtomicU64>,
}

impl DeadlineGuard {
    fn arm(slot: &Arc<AtomicU64>, timeout: Duration) -> Self {
        let deadline = now_epoch_ms().saturating_add(timeout.as_millis() as u64);
        slot.store(deadline, Ordering::Relaxed);
        Self {
            slot: Arc::clone(slot),
        }
    }
}

impl Drop for DeadlineGuard {
    fn drop(&mut self) {
        self.slot.store(0, Ordering::Relaxed);
    }
}

struct CompletedFetch {
    id: u64,
    ok: bool,
    payload: String,
}

#[derive(Default)]
struct SharedRuntimeState {
    console: Vec<ConsoleEntry>,
    errors: Vec<String>,
    pending_timers: usize,
    pending_fetches: usize,
    local_storage: BTreeMap<String, String>,
    session_storage: BTreeMap<String, String>,
    canvases: Canvas2dStore,
    needs_webgl_escalation: bool,
}

pub struct QuickJsEngine {
    runtime: Runtime,
    context: Context,
    doc: Rc<RefCell<SimDocument>>,
    net: NetClient,
    state: Rc<RefCell<SharedRuntimeState>>,
    fetch_rx: Receiver<CompletedFetch>,
    eval_deadline_ms: Arc<AtomicU64>,
    eval_timeout: Duration,
}

impl QuickJsEngine {
    pub fn new(doc: Rc<RefCell<SimDocument>>, net: NetClient) -> Result<Self, JsError> {
        let runtime = Runtime::new().map_err(|e| JsError::Init(e.to_string()))?;
        runtime.set_memory_limit(64 * 1024 * 1024);
        runtime.set_max_stack_size(2 * 1024 * 1024);

        let eval_deadline_ms = Arc::new(AtomicU64::new(0));
        let deadline_for_cb = Arc::clone(&eval_deadline_ms);
        runtime.set_interrupt_handler(Some(Box::new(move || {
            let limit = deadline_for_cb.load(Ordering::Relaxed);
            limit != 0 && now_epoch_ms() >= limit
        })));

        let context = Context::full(&runtime).map_err(|e| JsError::Init(e.to_string()))?;
        let state = Rc::new(RefCell::new(SharedRuntimeState::default()));
        let (fetch_tx, fetch_rx) = mpsc::unbounded_channel::<CompletedFetch>();

        let net_handle = net.clone();
        register_host_bindings(&context, &doc, &state, net, fetch_tx)?;

        context.with(|ctx| {
            ctx.eval::<(), _>(BOOTSTRAP_JS)
                .catch(&ctx)
                .map_err(|e| JsError::Init(format!("bootstrap failed: {e}")))?;
            ctx.eval::<(), _>(farsite_runtime::COMMON_SHIMS_JS)
                .catch(&ctx)
                .map_err(|e| JsError::Init(format!("common shims failed: {e}")))
        })?;

        Ok(Self {
            runtime,
            context,
            doc,
            net: net_handle,
            state,
            fetch_rx,
            eval_deadline_ms,
            eval_timeout: Duration::from_millis(DEFAULT_JS_DEADLINE_MS),
        })
    }

    pub fn net_client(&self) -> NetClient {
        self.net.clone()
    }

    pub fn set_eval_timeout(&mut self, timeout: Duration) {
        self.eval_timeout = timeout;
    }

    /// Snapshot all painted native `<canvas>` 2D RGBA surfaces for screenshot compositing.
    pub fn canvas_surfaces(&self) -> Vec<(u64, CanvasSurface)> {
        self.state.borrow().canvases.snapshot_surfaces()
    }

    /// True if page JS requested a WebGL / WebGPU context that should escalate to Chrome.
    pub fn needs_webgl_escalation(&self) -> bool {
        self.state.borrow().needs_webgl_escalation
    }

    pub fn document(&self) -> &Rc<RefCell<SimDocument>> {
        &self.doc
    }

    pub fn local_storage_snapshot(&self) -> BTreeMap<String, String> {
        self.state.borrow().local_storage.clone()
    }

    pub fn session_storage_snapshot(&self) -> BTreeMap<String, String> {
        self.state.borrow().session_storage.clone()
    }

    pub fn set_local_storage(&mut self, key: String, value: String) {
        self.state.borrow_mut().local_storage.insert(key, value);
    }

    pub fn set_session_storage(&mut self, key: String, value: String) {
        self.state.borrow_mut().session_storage.insert(key, value);
    }

    pub fn clear_storage(&mut self, local: bool) {
        let mut st = self.state.borrow_mut();
        if local {
            st.local_storage.clear();
        } else {
            st.session_storage.clear();
        }
    }

    /// Advance the JS timer virtual clock deterministically (zero wall-clock sleeps).
    pub fn advance_timers(&mut self, delta: Duration) {
        let ms = delta.as_millis() as f64;
        let _ = self.context.with(|ctx| {
            let f: Function = ctx.globals().get("__sim_advance_ms")?;
            f.call::<_, ()>((ms,))
        });
    }

    /// Await all in-flight `fetch`/`XHR` completions event-driven (no polling sleeps).
    pub async fn wait_for_fetches(&mut self, timeout: Duration) {
        let deadline = tokio::time::Instant::now() + timeout;
        while self.pending_fetch_count() > 0 {
            self.drain(32);
            if self.pending_fetch_count() == 0 {
                break;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, self.fetch_rx.recv()).await {
                Ok(Some(done)) => {
                    {
                        let mut st = self.state.borrow_mut();
                        st.pending_fetches = st.pending_fetches.saturating_sub(1);
                    }
                    let _ = self.context.with(|ctx| {
                        let f: Function = ctx.globals().get("__sim_resolve_fetch")?;
                        f.call::<_, ()>((done.id, done.ok, done.payload))
                    });
                    self.drain(32);
                }
                _ => break,
            }
        }
    }

    /// Resolve any completed background `NetClient` fetches into their JS Promises.
    fn pump_completed_fetches(&mut self) -> usize {
        let mut resolved = 0;
        while let Ok(done) = self.fetch_rx.try_recv() {
            {
                let mut st = self.state.borrow_mut();
                st.pending_fetches = st.pending_fetches.saturating_sub(1);
            }
            let _ = self.context.with(|ctx| {
                let f: Function = ctx.globals().get("__sim_resolve_fetch")?;
                f.call::<_, ()>((done.id, done.ok, done.payload))
            });
            resolved += 1;
        }
        resolved
    }
}

impl JsEngine for QuickJsEngine {
    fn eval(&mut self, source: &str) -> Result<String, JsError> {
        let _guard = DeadlineGuard::arm(&self.eval_deadline_ms, self.eval_timeout);
        let out = self.context.with(|ctx| {
            let val: rquickjs::Value = ctx
                .eval(source)
                .catch(&ctx)
                .map_err(|e| JsError::Exception(e.to_string()))?;
            let formatted = if val.is_undefined() {
                "undefined".to_string()
            } else if val.is_null() {
                "null".to_string()
            } else if let Some(s) = val.as_string() {
                s.to_string().unwrap_or_default()
            } else {
                ctx.json_stringify(val)
                    .ok()
                    .flatten()
                    .and_then(|s| s.to_string().ok())
                    .unwrap_or_else(|| "[object]".to_string())
            };
            Ok::<_, JsError>(formatted)
        })?;
        self.drain(64);
        Ok(out)
    }

    fn run_inline_scripts(&mut self) -> Vec<String> {
        let scripts = self.doc.borrow().inline_scripts();
        let mut errors = Vec::new();
        for src in scripts {
            if let Err(err) = self.eval(&src) {
                let msg = err.to_string();
                self.state.borrow_mut().errors.push(msg.clone());
                errors.push(msg);
            }
        }
        self.drain(64);
        self.doc.borrow_mut().resolve();
        errors
    }

    fn dispatch_event(
        &mut self,
        target: DomNodeId,
        event_type: &str,
        init: EventInit,
    ) -> Result<EventOutcome, JsError> {
        let _guard = DeadlineGuard::arm(&self.eval_deadline_ms, self.eval_timeout);
        let json = self.context.with(|ctx| {
            let dispatch: Function = ctx
                .globals()
                .get("__sim_dispatch_trusted")
                .map_err(|e| JsError::Exception(e.to_string()))?;
            let res: String = dispatch
                .call((
                    target.as_u64() as f64,
                    event_type.to_string(),
                    init.bubbles,
                    init.cancelable,
                    init.key.unwrap_or_default(),
                ))
                .catch(&ctx)
                .map_err(|e| JsError::Exception(e.to_string()))?;
            Ok::<_, JsError>(res)
        })?;

        self.drain(64);
        self.doc.borrow_mut().resolve();

        let parsed: serde_json::Value =
            serde_json::from_str(&json).unwrap_or_else(|_| serde_json::json!({}));
        Ok(EventOutcome {
            default_prevented: parsed["default_prevented"].as_bool().unwrap_or(false),
            listeners_invoked: parsed["listeners_invoked"].as_u64().unwrap_or(0) as usize,
        })
    }

    fn drain(&mut self, max_steps: usize) -> DrainStats {
        let mut stats = DrainStats::default();
        for _ in 0..max_steps {
            let fetched = self.pump_completed_fetches();
            stats.fetches_resolved += fetched;

            let mut jobs = 0;
            if self.runtime.is_job_pending() {
                let err_msg = self.context.with(|ctx| match ctx.drain_jobs() {
                    Ok(()) => None,
                    Err(err) => Some(err.to_string()),
                });
                jobs = 1;
                stats.microtasks_run += 1;
                if let Some(msg) = err_msg {
                    self.state.borrow_mut().errors.push(msg);
                }
            }

            let fired: usize = self
                .context
                .with(|ctx| {
                    let f: Function = ctx.globals().get("__sim_fire_due_timers")?;
                    f.call::<_, usize>(())
                })
                .unwrap_or(0);
            stats.timers_fired += fired;

            if fetched == 0 && jobs == 0 && fired == 0 {
                break;
            }
        }
        stats
    }

    fn has_pending_jobs(&self) -> bool {
        self.runtime.is_job_pending()
            || self.pending_fetch_count() > 0
            || self.pending_timer_count() > 0
    }

    fn pending_timer_count(&self) -> usize {
        self.state.borrow().pending_timers
    }

    fn pending_fetch_count(&self) -> usize {
        self.state.borrow().pending_fetches
    }

    fn console_logs(&self) -> Vec<ConsoleEntry> {
        self.state.borrow().console.clone()
    }

    fn js_errors(&self) -> Vec<String> {
        self.state.borrow().errors.clone()
    }
}

fn register_host_bindings(
    context: &Context,
    doc: &Rc<RefCell<SimDocument>>,
    state: &Rc<RefCell<SharedRuntimeState>>,
    net: NetClient,
    fetch_tx: Sender<CompletedFetch>,
) -> Result<(), JsError> {
    let start_time = Instant::now();

    context.with(|ctx| {
        let g = ctx.globals();

        // Time
        let t0 = start_time;
        g.set(
            "__sim_now_ms",
            Function::new(ctx.clone(), move || t0.elapsed().as_millis() as f64)
                .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        // Console & errors
        let st = Rc::clone(state);
        g.set(
            "__sim_console",
            Function::new(ctx.clone(), move |level: String, message: String| {
                st.borrow_mut()
                    .console
                    .push(ConsoleEntry { level, message });
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let st = Rc::clone(state);
        g.set(
            "__sim_record_error",
            Function::new(ctx.clone(), move |msg: String| {
                st.borrow_mut().errors.push(msg);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let st = Rc::clone(state);
        g.set(
            "__sim_set_pending_timers",
            Function::new(ctx.clone(), move |count: usize| {
                st.borrow_mut().pending_timers = count;
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        // Document queries
        let d = Rc::clone(doc);
        g.set(
            "__sim_get_title",
            Function::new(ctx.clone(), move || d.borrow().title())
                .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_get_url",
            Function::new(ctx.clone(), move || d.borrow().url().to_string())
                .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_history_push",
            Function::new(ctx.clone(), move |raw: String| {
                let mut doc_mut = d.borrow_mut();
                let next = Url::parse(doc_mut.url())
                    .ok()
                    .and_then(|base| base.join(&raw).ok())
                    .map(|u| u.to_string())
                    .unwrap_or(raw);
                doc_mut.set_url(next);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_get_element_by_id",
            Function::new(ctx.clone(), move |id: String| {
                d.borrow()
                    .get_element_by_id(&id)
                    .map(|n| n.as_u64() as f64)
                    .unwrap_or(-1.0)
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_query_selector",
            Function::new(ctx.clone(), move |sel: String| {
                d.borrow()
                    .query_selector(&sel)
                    .ok()
                    .flatten()
                    .map(|n| n.as_u64() as f64)
                    .unwrap_or(-1.0)
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_query_selector_all",
            Function::new(ctx.clone(), move |sel: String| {
                let ids: Vec<u64> = d
                    .borrow()
                    .query_selector_all(&sel)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|n| n.as_u64())
                    .collect();
                serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into())
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_query_selector_in",
            Function::new(ctx.clone(), move |root: f64, sel: String| {
                let rid = DomNodeId::from_u64(root as u64);
                d.borrow()
                    .base()
                    .query_selector_in(rid, &sel)
                    .ok()
                    .flatten()
                    .map(|n| n.as_u64() as f64)
                    .unwrap_or(-1.0)
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_query_selector_all_in",
            Function::new(ctx.clone(), move |root: f64, sel: String| {
                let rid = DomNodeId::from_u64(root as u64);
                let ids: Vec<u64> = d
                    .borrow()
                    .base()
                    .query_selector_all_in(rid, &sel)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|n| n.as_u64())
                    .collect();
                serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into())
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        // Node inspection & mutation
        let d = Rc::clone(doc);
        g.set(
            "__sim_tag_name",
            Function::new(ctx.clone(), move |id: f64| {
                d.borrow()
                    .tag_name(DomNodeId::from_u64(id as u64))
                    .unwrap_or_default()
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_parent_id",
            Function::new(ctx.clone(), move |id: f64| {
                d.borrow()
                    .parent_id(DomNodeId::from_u64(id as u64))
                    .map(|p| p.as_u64() as f64)
                    .unwrap_or(-1.0)
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_child_ids",
            Function::new(ctx.clone(), move |id: f64| {
                let ids: Vec<u64> = d
                    .borrow()
                    .child_ids(DomNodeId::from_u64(id as u64))
                    .into_iter()
                    .map(|c| c.as_u64())
                    .collect();
                serde_json::to_string(&ids).unwrap_or_else(|_| "[]".into())
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_get_attr",
            Function::new(ctx.clone(), move |id: f64, name: String| {
                d.borrow()
                    .attr_value(DomNodeId::from_u64(id as u64), &name)
                    .map(ToString::to_string)
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_set_attr",
            Function::new(ctx.clone(), move |id: f64, name: String, value: String| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.set_attribute(DomNodeId::from_u64(id as u64), &name, &value);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_remove_attr",
            Function::new(ctx.clone(), move |id: f64, name: String| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.clear_attribute(DomNodeId::from_u64(id as u64), &name);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_set_style",
            Function::new(ctx.clone(), move |id: f64, name: String, value: String| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.set_style_property(DomNodeId::from_u64(id as u64), &name, &value);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_get_text",
            Function::new(ctx.clone(), move |id: f64| {
                d.borrow().text_content(DomNodeId::from_u64(id as u64))
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_set_text",
            Function::new(ctx.clone(), move |id: f64, value: String| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.set_element_text_content(DomNodeId::from_u64(id as u64), &value);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_set_inner_html",
            Function::new(ctx.clone(), move |id: f64, html: String| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.set_inner_html(DomNodeId::from_u64(id as u64), &html);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_create_element",
            Function::new(ctx.clone(), move |tag: String| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.create_element(&tag, Vec::new()).as_u64() as f64
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_create_text_node",
            Function::new(ctx.clone(), move |text: String| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.create_text_node(&text).as_u64() as f64
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_append_child",
            Function::new(ctx.clone(), move |parent: f64, child: f64| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.append_children(
                    DomNodeId::from_u64(parent as u64),
                    &[DomNodeId::from_u64(child as u64)],
                );
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_remove_node",
            Function::new(ctx.clone(), move |id: f64| {
                let mut doc_mut = d.borrow_mut();
                let mut m = doc_mut.mutate();
                m.remove_node(DomNodeId::from_u64(id as u64));
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_register_listener",
            Function::new(ctx.clone(), move |id: f64, ev: String| {
                d.borrow_mut()
                    .register_listener(DomNodeId::from_u64(id as u64), &ev);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_unregister_listener",
            Function::new(ctx.clone(), move |id: f64, ev: String| {
                d.borrow_mut()
                    .unregister_listener(DomNodeId::from_u64(id as u64), &ev);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_focus",
            Function::new(ctx.clone(), move |id: f64| {
                d.borrow_mut()
                    .base_mut()
                    .set_focus_to(DomNodeId::from_u64(id as u64));
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_get_focus",
            Function::new(ctx.clone(), move || -> f64 {
                d.borrow()
                    .base()
                    .get_focussed_node_id()
                    .map(|id| id.as_u64() as f64)
                    .unwrap_or(-1.0)
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let d = Rc::clone(doc);
        g.set(
            "__sim_clear_focus",
            Function::new(ctx.clone(), move || {
                d.borrow_mut().base_mut().clear_focus();
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        // Storage
        let st = Rc::clone(state);
        g.set(
            "__sim_storage_get",
            Function::new(ctx.clone(), move |kind: String, key: String| {
                let guard = st.borrow();
                let map = if kind == "local" {
                    &guard.local_storage
                } else {
                    &guard.session_storage
                };
                map.get(&key).cloned()
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let st = Rc::clone(state);
        g.set(
            "__sim_storage_set",
            Function::new(ctx.clone(), move |kind: String, key: String, val: String| {
                let mut guard = st.borrow_mut();
                let map = if kind == "local" {
                    &mut guard.local_storage
                } else {
                    &mut guard.session_storage
                };
                map.insert(key, val);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let st = Rc::clone(state);
        g.set(
            "__sim_storage_remove",
            Function::new(ctx.clone(), move |kind: String, key: String| {
                let mut guard = st.borrow_mut();
                let map = if kind == "local" {
                    &mut guard.local_storage
                } else {
                    &mut guard.session_storage
                };
                map.remove(&key);
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let st = Rc::clone(state);
        g.set(
            "__sim_storage_clear",
            Function::new(ctx.clone(), move |kind: String| {
                let mut guard = st.borrow_mut();
                let map = if kind == "local" {
                    &mut guard.local_storage
                } else {
                    &mut guard.session_storage
                };
                map.clear();
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        let st = Rc::clone(state);
        g.set(
            "__sim_storage_len",
            Function::new(ctx.clone(), move |kind: String| {
                let guard = st.borrow();
                if kind == "local" {
                    guard.local_storage.len()
                } else {
                    guard.session_storage.len()
                }
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        // URL parsing
        g.set(
            "__sim_parse_url",
            Function::new(ctx.clone(), move |input: String, base: String| {
                let parsed = if base.is_empty() {
                    Url::parse(&input)
                } else {
                    Url::parse(&base).and_then(|b| b.join(&input))
                };
                match parsed {
                    Ok(u) => serde_json::json!({
                        "href": u.as_str(),
                        "protocol": format!("{}:", u.scheme()),
                        "host": u.host_str().unwrap_or(""),
                        "hostname": u.host_str().unwrap_or(""),
                        "port": u.port().map(|p| p.to_string()).unwrap_or_default(),
                        "pathname": u.path(),
                        "search": u.query().map(|q| format!("?{q}")).unwrap_or_default(),
                        "hash": u.fragment().map(|f| format!("#{f}")).unwrap_or_default(),
                        "origin": u.origin().ascii_serialization(),
                    })
                    .to_string(),
                    Err(e) => serde_json::json!({ "error": e.to_string() }).to_string(),
                }
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        // Async Fetch bridge to `farsite-net::NetClient`
        let d = Rc::clone(doc);
        let st = Rc::clone(state);
        g.set(
            "__sim_fetch_start",
            Function::new(
                ctx.clone(),
                move |id: f64, method: String, raw_url: String, headers_json: String, body: String| {
                    let fetch_id = id as u64;
                    let resolved_url = Url::parse(d.borrow().url())
                        .ok()
                        .and_then(|base| base.join(&raw_url).ok())
                        .map(|u| u.to_string())
                        .unwrap_or(raw_url);
                    let headers: Vec<(String, String)> = serde_json::from_str::<
                        serde_json::Map<String, serde_json::Value>,
                    >(&headers_json)
                    .map(|m| {
                        m.into_iter()
                            .map(|(k, v)| (k, v.as_str().unwrap_or("").to_string()))
                            .collect()
                    })
                    .unwrap_or_default();
                    let body_opt = if body.is_empty() {
                        None
                    } else {
                        Some(body.into_bytes())
                    };

                    st.borrow_mut().pending_fetches += 1;
                    let net_clone = net.clone();
                    let tx = fetch_tx.clone();

                    if let Ok(handle) = tokio::runtime::Handle::try_current() {
                        handle.spawn(async move {
                            let res = net_clone
                                .fetch(&method, &resolved_url, &headers, body_opt)
                                .await;
                            let done = match res {
                                Ok(resp) => CompletedFetch {
                                    id: fetch_id,
                                    ok: true,
                                    payload: serde_json::json!({
                                        "status": resp.status,
                                        "url": resp.final_url,
                                        "body": resp.text(),
                                        "headers": resp.headers,
                                    })
                                    .to_string(),
                                },
                                Err(err) => CompletedFetch {
                                    id: fetch_id,
                                    ok: false,
                                    payload: err.to_string(),
                                },
                            };
                            let _ = tx.send(done);
                        });
                    } else {
                        // Fallback for synchronous unit tests without an active Tokio runtime
                        std::thread::spawn(move || {
                            let rt = tokio::runtime::Builder::new_current_thread()
                                .enable_all()
                                .build()
                                .expect("temp fetch rt");
                            let res = rt.block_on(net_clone.fetch(
                                &method,
                                &resolved_url,
                                &headers,
                                body_opt,
                            ));
                            let done = match res {
                                Ok(resp) => CompletedFetch {
                                    id: fetch_id,
                                    ok: true,
                                    payload: serde_json::json!({
                                        "status": resp.status,
                                        "url": resp.final_url,
                                        "body": resp.text(),
                                        "headers": resp.headers,
                                    })
                                    .to_string(),
                                },
                                Err(err) => CompletedFetch {
                                    id: fetch_id,
                                    ok: false,
                                    payload: err.to_string(),
                                },
                            };
                            let _ = tx.send(done);
                        });
                    }
                },
            )
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        // Canvas 2D host bridge & WebGL escalation detector
        let st_canvas = Rc::clone(state);
        g.set(
            "__sim_canvas_op",
            Function::new(ctx.clone(), move |id: f64, op_json: String| -> String {
                let node_id = id as u64;
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&op_json) else {
                    return String::new();
                };
                let op = v["op"].as_str().unwrap_or("");
                let mut st = st_canvas.borrow_mut();
                if op == "webglRequested" {
                    st.needs_webgl_escalation = true;
                    return "null".to_string();
                }
                let def_w = v["w"].as_u64().unwrap_or(300) as u32;
                let def_h = v["h"].as_u64().unwrap_or(150) as u32;
                let canvas = st.canvases.get_or_create(node_id, def_w, def_h);
                match op {
                    "init" => {}
                    "resize" => canvas.resize(def_w, def_h),
                    "fillStyle" => canvas.set_fill_style(v["v"].as_str().unwrap_or("#000")),
                    "strokeStyle" => canvas.set_stroke_style(v["v"].as_str().unwrap_or("#000")),
                    "lineWidth" => canvas.set_line_width(v["v"].as_f64().unwrap_or(1.0) as f32),
                    "globalAlpha" => {
                        canvas.set_global_alpha(v["v"].as_f64().unwrap_or(1.0) as f32)
                    }
                    "save" => canvas.save(),
                    "restore" => canvas.restore(),
                    "translate" => canvas.translate(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "clearRect" => canvas.clear_rect(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                        v["rw"].as_f64().unwrap_or(0.0) as f32,
                        v["rh"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "fillRect" => canvas.fill_rect(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                        v["rw"].as_f64().unwrap_or(0.0) as f32,
                        v["rh"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "strokeRect" => canvas.stroke_rect(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                        v["rw"].as_f64().unwrap_or(0.0) as f32,
                        v["rh"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "beginPath" => canvas.begin_path(),
                    "moveTo" => canvas.move_to(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "lineTo" => canvas.line_to(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "rect" => canvas.rect(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                        v["rw"].as_f64().unwrap_or(0.0) as f32,
                        v["rh"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "arc" => canvas.arc(
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                        v["r"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "fill" => canvas.fill(),
                    "stroke" => canvas.stroke(),
                    "fillText" => canvas.fill_text(
                        v["text"].as_str().unwrap_or(""),
                        v["x"].as_f64().unwrap_or(0.0) as f32,
                        v["y"].as_f64().unwrap_or(0.0) as f32,
                    ),
                    "getImageData" => {
                        let data = canvas.get_image_data(
                            v["x"].as_i64().unwrap_or(0) as i32,
                            v["y"].as_i64().unwrap_or(0) as i32,
                            v["rw"].as_u64().unwrap_or(1) as u32,
                            v["rh"].as_u64().unwrap_or(1) as u32,
                        );
                        return serde_json::to_string(&data).unwrap_or_else(|_| "[]".into());
                    }
                    "putImageData" => {
                        let bytes: Vec<u8> = v["data"]
                            .as_array()
                            .map(|arr| {
                                arr.iter()
                                    .map(|x| x.as_u64().unwrap_or(0).min(255) as u8)
                                    .collect()
                            })
                            .unwrap_or_default();
                        canvas.put_image_data(
                            &bytes,
                            v["rw"].as_u64().unwrap_or(1) as u32,
                            v["rh"].as_u64().unwrap_or(1) as u32,
                            v["x"].as_i64().unwrap_or(0) as i32,
                            v["y"].as_i64().unwrap_or(0) as i32,
                        );
                    }
                    "toDataURL" => {
                        return canvas.to_png_data_url().unwrap_or_default();
                    }
                    _ => {}
                }
                String::new()
            })
            .map_err(|e| JsError::Init(e.to_string()))?,
        )
        .map_err(|e| JsError::Init(e.to_string()))?;

        Ok(())
    })
}
