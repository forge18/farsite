//! Skeleton-and-drill semantic graph, fail-closed ref validation,
//! structured extraction, page-hint ingestion, and DevTools node inspection.

pub mod a11y;
pub mod diff;
pub mod find;
pub mod graph;
pub mod health;
pub mod readability;
pub mod schema;
pub mod ui_audit;
pub mod validate;

pub use a11y::{
    A11yDiff, A11yReport, A11ySeverity, A11yViolation, audit_keyboard_navigation, audit_snapshot,
    diff_a11y_reports,
};
pub use diff::compute_diff_from_snapshot;
pub use readability::extract_region;

/// Compatibility module for structured extraction.
pub mod extract {
    pub use crate::readability::extract_region;
}
pub use find::{find_targets, find_targets_strict};
pub use graph::{MASKED_PLACEHOLDER, RegionEntry, SemanticGraph, SemanticOptions};
pub use health::classify_page_health;
pub use readability::{
    ExtractedLink, ReadabilityReport, extract_html_readability_and_links,
    extract_links_from_snapshot, extract_readability, resolve_url, url_origin,
};
pub use schema::{
    AriaSnapshotDiff, SchemaExtractionReport, diff_aria_snapshots, extract_with_schema,
    render_aria_snapshot_yaml,
};
pub use ui_audit::{LiveUiProbe, UiAuditReport, UiViolation, audit_ui};
pub use validate::{
    find_dismiss_in_snapshot, validate_action_target_in_snapshot, validate_target_in_snapshot,
};
pub use find::TextMatcher;

#[cfg(test)]
mod locator_tests;
