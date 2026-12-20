//! `farsite-game-unity`: Zero-injection Unity 2022.3 LTS through Unity 6.x+ runtime adapter
//! using Mono/IL2CPP Soft Debugger (`SDB` TCP with serialized `VM_SUSPEND`/`VM_RESUME` lock),
//! `PlayerConnection` TCP (Console, Profiler, `FrameDebugger` render targets), ordered
//! [`UnityDialect`] version deltas, and Core Providers (OS Input, `wgpu` Compositor Filmstrip).

pub mod adapter;
pub mod client;
pub mod dialect;
pub mod reflection;

pub use adapter::UnityAdapter;
pub use client::{PlayerConnectionClient, SdbClient};
pub use dialect::{UnityDialect, UnityVersion};
