//! Shared dev-only test fixtures for `farsite-game`:
//! in-memory `MockEngineAdapter`, synthetic RGBA frame sequences (flicker, motion, stall),
//! and workspace dependency-isolation invariants.

pub mod frames;
pub mod mock_adapter;
pub mod sandbox;

#[cfg(test)]
mod isolation;

pub use frames::{flicker_sequence, motion_sequence, rect_frame, solid_frame, stall_sequence};
pub use mock_adapter::MockEngineAdapter;
pub use sandbox::GameSandbox;
