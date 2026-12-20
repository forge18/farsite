//! Safe public static-asset HTTP cache (never caches authenticated, `Set-Cookie`,
//! `private`, or `no-store` responses).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CachedAsset {
    pub content_type: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

struct CacheInner {
    entries: HashMap<String, CachedAsset>,
    order: Vec<String>,
    total_bytes: usize,
}

/// Bounded in-memory shared cache for immutable/public static assets (JS, CSS, fonts, images).
pub struct PublicAssetCache {
    inner: RwLock<CacheInner>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl Default for PublicAssetCache {
    fn default() -> Self {
        Self::new()
    }
}

impl PublicAssetCache {
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(CacheInner {
                entries: HashMap::new(),
                order: Vec::new(),
                total_bytes: 0,
            }),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    pub fn global() -> &'static Self {
        static GLOBAL: OnceLock<PublicAssetCache> = OnceLock::new();
        GLOBAL.get_or_init(Self::new)
    }

    pub fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    /// Look up a public static asset when the request carries no credentials/cookies.
    pub fn get(&self, method: &str, url: &str, req_headers: &[(String, String)]) -> Option<CachedAsset> {
        if !method.eq_ignore_ascii_case("GET") || request_has_credentials(req_headers) {
            return None;
        }
        let guard = self.inner.read().ok()?;
        if let Some(hit) = guard.entries.get(url) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Some(hit.clone());
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        None
    }

    /// Store a response only if it is provably public and free of auth/cookie state.
    #[allow(clippy::too_many_arguments)]
    pub fn maybe_store(
        &self,
        method: &str,
        url: &str,
        status: u16,
        req_headers: &[(String, String)],
        resp_headers: &[(String, String)],
        content_type: Option<String>,
        body: &[u8],
    ) {
        if !is_cacheable_public_asset(method, url, status, req_headers, resp_headers, body.len()) {
            return;
        }
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        if let Some(prev) = guard.entries.remove(url) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.body.len());
            guard.order.retain(|k| k != url);
        }
        while (guard.entries.len() >= MAX_CACHE_ENTRIES
            || guard.total_bytes.saturating_add(body.len()) > MAX_TOTAL_BYTES)
            && !guard.order.is_empty()
        {
            let oldest = guard.order.remove(0);
            if let Some(evicted) = guard.entries.remove(&oldest) {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.body.len());
            }
        }
        guard.total_bytes += body.len();
        guard.order.push(url.to_string());
        guard.entries.insert(
            url.to_string(),
            CachedAsset {
                content_type,
                headers: resp_headers.to_vec(),
                body: body.to_vec(),
            },
        );
    }

    pub fn clear(&self) {
        if let Ok(mut guard) = self.inner.write() {
            guard.entries.clear();
            guard.order.clear();
            guard.total_bytes = 0;
        }
    }
}

fn request_has_credentials(headers: &[(String, String)]) -> bool {
    headers.iter().any(|(k, _)| {
        let low = k.to_ascii_lowercase();
        // Only known non-credential headers can participate in URL-only caching.
        !matches!(
            low.as_str(),
            "accept"
                | "accept-encoding"
                | "accept-language"
                | "user-agent"
                | "referer"
                | "origin"
                | "connection"
                | "host"
                | "upgrade-insecure-requests"
                | "sec-fetch-dest"
                | "sec-fetch-mode"
                | "sec-fetch-site"
                | "sec-fetch-user"
                | "sec-ch-ua"
                | "sec-ch-ua-mobile"
                | "sec-ch-ua-platform"
        )
    })
}

pub fn is_cacheable_public_asset(
    method: &str,
    url: &str,
    status: u16,
    req_headers: &[(String, String)],
    resp_headers: &[(String, String)],
    body_len: usize,
) -> bool {
    if !method.eq_ignore_ascii_case("GET") || status != 200 || body_len == 0 || body_len > MAX_ENTRY_BYTES {
        return false;
    }
    if request_has_credentials(req_headers)
        || url::Url::parse(url)
            .is_ok_and(|url| !url.username().is_empty() || url.password().is_some())
    {
        return false;
    }

    let mut cache_control = String::new();
    for (k, v) in resp_headers {
        let low = k.to_ascii_lowercase();
        if low == "set-cookie" {
            return false;
        }
        if low == "vary"
            && v.split(',')
                .any(|name| !name.trim().eq_ignore_ascii_case("accept-encoding"))
        {
            return false;
        }
        if low == "cache-control" {
            cache_control = v.to_ascii_lowercase();
        }
    }

    if cache_control.contains("no-store")
        || cache_control.contains("private")
        || cache_control.contains("no-cache")
        || cache_control.contains("max-age=0")
    {
        return false;
    }

    // Explicitly marked public or immutable -> safe to cache.
    if cache_control.contains("immutable") || cache_control.contains("public") {
        return true;
    }

    // Also allow static asset extensions when Cache-Control has a positive max-age.
    let has_max_age = cache_control.contains("max-age=");
    let path_only = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    let is_static_ext = [
        ".js", ".mjs", ".css", ".woff", ".woff2", ".ttf", ".png", ".jpg", ".jpeg", ".webp", ".svg",
        ".ico",
    ]
    .iter()
    .any(|ext| path_only.ends_with(ext));

    has_max_age && is_static_ext
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_headers_and_response_variants_exclude_assets() {
        let cache = PublicAssetCache::new();
        let url = "https://x.test/app.js";
        let public = vec![("cache-control".into(), "public".into())];
        for name in ["X-API-Key", "Authorization", "Cookie", "X-Custom-Auth"] {
            let headers = vec![(name.into(), "example".into())];
            cache.maybe_store("GET", url, 200, &headers, &public, None, b"private");
            assert!(cache.get("GET", url, &[]).is_none());
        }
        for vary in ["Accept-Language", "*", "Accept-Encoding, X-Custom-Auth"] {
            let mut headers = public.clone();
            headers.push(("Vary".into(), vary.into()));
            cache.maybe_store("GET", url, 200, &[], &headers, None, b"variant");
            assert!(cache.get("GET", url, &[]).is_none());
        }
        let mut headers = public;
        headers.push(("Vary".into(), "Accept-Encoding".into()));
        cache.maybe_store("GET", url, 200, &[], &headers, None, b"public");
        assert_eq!(cache.get("GET", url, &[]).unwrap().body, b"public");
        assert!(
            cache
                .get("GET", url, &[("X-API-Key".into(), "example".into())])
                .is_none()
        );
    }
}
