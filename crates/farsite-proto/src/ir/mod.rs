//! Shared cross-engine `PageSnapshot` IR, `HttpPolicy` (*ceLLMate*),
//! emulation profiles, Shadow-API descriptors, and visual diff contracts.

pub mod capture;
pub mod ops;
pub mod policy;
pub mod snapshot;

pub use capture::*;
pub use ops::*;
pub use policy::*;
pub use snapshot::*;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineKind {
    #[default]
    Native,
    Chrome,
    Firefox,
    Webkit,
    Auto,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserProfile {
    Chrome,
    Firefox,
    Webkit,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShotFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
}

