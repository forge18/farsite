//! Dual-tree semantic `map`/`zoom`/`find`, bookend state diffing,
//! geometric UI/a11y audits, and wiring health checks for `farsite-game`.

pub mod audit;
pub mod diff;
pub mod find;
pub mod map;

#[cfg(test)]
mod tests;

pub use audit::{audit_ui, audit_wiring};
pub use diff::{compare_value, diff_snapshots, format_diff_compact};
pub use find::find_targets;
pub use map::{build_world_map, format_map_compact, format_zoom_compact, zoom_snapshot};
