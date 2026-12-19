//! Swappable `JsEngine` trait, `QuickJS-ng` (`rquickjs`) runtime,
//! event loop, WebIDL DOM bindings, and `fetch`/`XHR` network bridge.

pub mod canvas2d;
pub mod engine;
pub mod quickjs;

pub use canvas2d::{Canvas2dContext, Canvas2dStore, CanvasSurface};
pub use engine::{ConsoleEntry, DrainStats, EventInit, EventOutcome, JsEngine, JsError};
pub use quickjs::QuickJsEngine;
