//! Engine-agnostic `JsEngine` trait so `QuickJS-ng` can later be swapped for any JS engine.

use farsite_dom::DomNodeId;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum JsError {
    #[error("JS runtime initialization failed: {0}")]
    Init(String),
    #[error("JS exception: {0}")]
    Exception(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleEntry {
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Default)]
pub struct EventInit {
    pub bubbles: bool,
    pub cancelable: bool,
    pub trusted: bool,
    pub key: Option<String>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EventOutcome {
    pub default_prevented: bool,
    pub listeners_invoked: usize,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DrainStats {
    pub microtasks_run: usize,
    pub timers_fired: usize,
    pub fetches_resolved: usize,
}

/// Engine-agnostic JavaScript runtime interface for a single tab/frame.
pub trait JsEngine {
    fn eval(&mut self, source: &str) -> Result<String, JsError>;
    fn run_inline_scripts(&mut self) -> Vec<String>;
    fn dispatch_event(
        &mut self,
        target: DomNodeId,
        event_type: &str,
        init: EventInit,
    ) -> Result<EventOutcome, JsError>;
    fn drain(&mut self, max_steps: usize) -> DrainStats;
    fn has_pending_jobs(&self) -> bool;
    fn pending_timer_count(&self) -> usize;
    fn pending_fetch_count(&self) -> usize;
    fn console_logs(&self) -> Vec<ConsoleEntry>;
    fn js_errors(&self) -> Vec<String>;
}
