//! `farsite-game-godot`: Zero-injection Godot 4.0 through current runtime adapter
//! using Godot's built-in `--remote-debug` TCP protocol (`EngineDebugger` / `SceneDebugger`),
//! ordered [`GodotDialect`] version deltas, `--write-movie`, and Core Providers.

pub mod adapter;
pub mod protocol;
pub mod variant;

pub use adapter::GodotAdapter;
pub use protocol::{DebuggerMessage, EnvelopeFormat, GodotDialect, GodotVersion};
pub use variant::GodotVariant;
