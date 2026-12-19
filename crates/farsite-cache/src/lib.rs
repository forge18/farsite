//! PII-free structural region hashing, route-template memory, verified recipe resolution,
//! and standalone adaptive self-healing locators.

pub mod adaptive;
pub mod region_hash;
pub mod route_cache;

pub use adaptive::{AdaptiveEntry, AdaptiveStore};
pub use region_hash::{RegionHashCache, RegionHashDiff};
pub use route_cache::{
    CacheError, RecipeMatch, RouteCache, RouteEntry, normalize_route, resolve_target_fingerprint,
};
