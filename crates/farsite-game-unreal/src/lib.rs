//! `farsite-game-unreal`: Zero-injection Unreal Engine 5.0 through current runtime adapter
//! using UE5's built-in `RemoteControl` HTTP API (`-RCWebControlEnable`, port 30010),
//! `SessionFrontend`/`MessageBus` UDP telemetry, ordered [`UnrealDialect`] version deltas,
//! `BufferVisualization`, and Core Providers (Slate Accessibility, OS Input, `wgpu` Filmstrip).

pub mod adapter;
pub mod client;
pub mod dialect;

pub use adapter::UnrealAdapter;
pub use client::{MessageBusUdpReceiver, RemoteControlClient, RemoteControlWsClient};
pub use dialect::{UnrealDialect, UnrealVersion};
