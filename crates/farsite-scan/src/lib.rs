//! Static JavaScript endpoint discovery and engine-agnostic HTTP action synthesis.

mod ast;
mod synth;

pub use ast::{DiscoveredEndpoint, JsScanReport, ast_scan_cache_stats, scan_js_sources};
pub use synth::{
    CapturedApiExchange, scan_page_and_exchanges, scan_page_and_network, synthesize_api_actions,
    synthesize_api_actions_from_exchanges,
};
