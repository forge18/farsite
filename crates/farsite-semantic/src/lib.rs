//! Skeleton-and-drill semantic graph, fail-closed ref validation,
//! structured extraction, page-hint ingestion, and DevTools node inspection.

pub mod a11y;
pub mod diff;
pub mod extract;
pub mod find;
pub mod graph;
pub mod health;
pub mod readability;
pub mod schema;
pub mod validate;

pub use a11y::{A11yDiff, A11yReport, A11ySeverity, A11yViolation, audit_snapshot, diff_a11y_reports};
pub use diff::{LoopDetector, compute_causal_diff, compute_diff_from_snapshot};
pub use extract::{
    DomInspection, ExtractedContent, FormFieldHint, FormToolHint, PageHints, SemanticError,
    extract_page_hints, extract_region, inspect_dom_node,
};
pub use find::find_targets;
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
pub use validate::{validate_action_target, validate_target_in_snapshot};
