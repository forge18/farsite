//! Zero-injection CDP web-engine and web-framework adapters for `farsite-game`:
//! - **RPG Maker** (`--engine rpgmaker`, MV/MZ via shared loopback CDP + OS fallback for VX Ace/XP)
//! - **GDevelop** (`--engine gdevelop`, GDevelop 5 `gdjs` via shared loopback CDP + OS fallback)
//! - **Phaser** (`--framework phaser`, Phaser 3/4 via shared loopback CDP + OS fallback)
//! - Shared [`WebCdpEngineAdapter`] + [`WebEngineProfile`] with private `0o700` browser lifecycle.

pub mod browser;
pub mod gdevelop;
pub mod phaser;
pub mod rpgmaker;
pub mod snapshot;
pub mod web_cdp;

pub use gdevelop::GDevelopAdapter;
pub use phaser::PhaserAdapter;
pub use rpgmaker::RpgMakerAdapter;
pub use snapshot::{CachedWebSnapshot, parse_web_snapshot};
pub use web_cdp::{WebCdpEngineAdapter, WebEngineProfile};
