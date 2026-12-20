//! Networking, per-session cookie jars, request capture, and mocking for farsite.

pub mod asset_cache;
pub mod cassette;
pub mod client;
pub mod corpus_server;
mod digest;
pub mod intercept;

pub use asset_cache::{CachedAsset, PublicAssetCache, is_cacheable_public_asset};
pub use client::{
    CapturedExchange, MockRule, NetClient, NetError, NetResponse, NetTransportConfig,
    apply_json_merge_patch, redact_headers, redact_url_credentials, strip_ignored_query_params,
};
pub use intercept::{MutatedResponse, RouteInterceptor};
