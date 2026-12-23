//! Zero-injection Bevy framework adapter for `farsite-game` (`--framework bevy`).
//!
//! Speaks Bevy's official HTTP JSON-RPC **Bevy Remote Protocol (BRP)** (`bevy_remote`, default
//! `http://127.0.0.1:15702`, supporting Bevy 0.15 and 0.16+ component paths) when enabled for full
//! ECS entity, transform, camera, and component inspection/mutation, and falls back gracefully to
//! out-of-process OS graphics/input/audio/AccessKit (`bevy_a11y`) + Bevy `tracing` log parsing +
//! same-PID Rust Language SDK composition on stock Bevy binaries without `RemotePlugin`.

pub mod adapter;
pub mod brp;

pub use adapter::BevyAdapter;
pub use brp::{BrpClient, BrpEndpoint, parse_loopback_brp_url};
