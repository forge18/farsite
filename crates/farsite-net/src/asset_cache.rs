//! Safe public static-asset HTTP cache (never caches authenticated, `Set-Cookie`,
//! `private`, or `no-store` responses).

use std::collections::HashMap;
use std::sync::RwLock;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_CACHE_ENTRIES: usize = 256;
const MAX_ENTRY_BYTES: usize = 2 * 1024 * 1024;
const MAX_TOTAL_BYTES: usize = 32 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct CachedAsset {
    pub content_type: Option<String>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

struct CacheEntry {
    asset: CachedAsset,
    stored_at: Instant,
    max_age: Duration,
}

struct CacheInner {
    entries: HashMap<String, CacheEntry>,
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

    pub fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    /// Look up a public static asset when the request carries no credentials/cookies.
    pub fn get(
        &self,
        method: &str,
        url: &str,
        req_headers: &[(String, String)],
    ) -> Option<CachedAsset> {
        if !method.eq_ignore_ascii_case("GET") || request_has_credentials(req_headers) {
            return None;
        }
        let guard = self.inner.read().ok()?;
        if let Some(hit) = guard.entries.get(url)
            && hit.stored_at.elapsed() < hit.max_age
        {
            self.hits.fetch_add(1, Ordering::Relaxed);
            return Some(hit.asset.clone());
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
        let Some(max_age) = freshness_lifetime(resp_headers, SystemTime::now()) else {
            return;
        };
        let Ok(mut guard) = self.inner.write() else {
            return;
        };
        if let Some(prev) = guard.entries.remove(url) {
            guard.total_bytes = guard.total_bytes.saturating_sub(prev.asset.body.len());
            guard.order.retain(|k| k != url);
        }
        while (guard.entries.len() >= MAX_CACHE_ENTRIES
            || guard.total_bytes.saturating_add(body.len()) > MAX_TOTAL_BYTES)
            && !guard.order.is_empty()
        {
            let oldest = guard.order.remove(0);
            if let Some(evicted) = guard.entries.remove(&oldest) {
                guard.total_bytes = guard.total_bytes.saturating_sub(evicted.asset.body.len());
            }
        }
        guard.total_bytes += body.len();
        guard.order.push(url.to_string());
        guard.entries.insert(
            url.to_string(),
            CacheEntry {
                asset: CachedAsset {
                    content_type,
                    headers: resp_headers.to_vec(),
                    body: body.to_vec(),
                },
                stored_at: Instant::now(),
                max_age,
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
    if !method.eq_ignore_ascii_case("GET")
        || status != 200
        || body_len == 0
        || body_len > MAX_ENTRY_BYTES
    {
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
            cache_control.push_str(&v.to_ascii_lowercase());
            cache_control.push(',');
        }
    }

    let has_directive = |name: &str| {
        cache_control.split(',').any(|directive| {
            directive
                .split('=')
                .next()
                .is_some_and(|value| value.trim() == name)
        })
    };
    if has_directive("no-store")
        || has_directive("private")
        || has_directive("no-cache")
        || freshness_lifetime(resp_headers, SystemTime::now()).is_none()
    {
        return false;
    }

    // Explicitly marked public or immutable -> safe to cache.
    if has_directive("immutable") || has_directive("public") {
        return true;
    }

    // Also allow static asset extensions when Cache-Control has a positive max-age.
    let has_max_age = has_directive("max-age")
        || resp_headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("expires"));
    let path_only = url.split('?').next().unwrap_or(url).to_ascii_lowercase();
    let is_static_ext = [
        ".js", ".mjs", ".css", ".woff", ".woff2", ".ttf", ".png", ".jpg", ".jpeg", ".webp", ".svg",
        ".ico",
    ]
    .iter()
    .any(|ext| path_only.ends_with(ext));

    has_max_age && is_static_ext
}

// Parse the HTTP-date IMF-fixdate format. Invalid dates are treated as stale.
fn http_date(value: &str) -> Option<SystemTime> {
    let (_, date) = value.split_once(", ")?;
    let fields: Vec<_> = date.split_ascii_whitespace().collect();
    let [day, month, year, clock, "GMT"] = fields.as_slice() else {
        return None;
    };
    let year: u64 = year.parse().ok()?;
    if !(1970..=9999).contains(&year) {
        return None;
    }
    let leap = |y: u64| y.is_multiple_of(4) && (!y.is_multiple_of(100) || y.is_multiple_of(400));
    let months = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let month = months.iter().position(|m| m == month)?;
    let lengths = [
        31,
        if leap(year) { 29 } else { 28 },
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ];
    let day: u64 = day.parse().ok()?;
    if day == 0 || day > lengths[month] {
        return None;
    }
    let clock: Vec<u64> = clock
        .split(':')
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    let [hour, minute, second] = clock.as_slice() else {
        return None;
    };
    if *hour >= 24 || *minute >= 60 || *second >= 60 {
        return None;
    }
    let days = (1970..year)
        .map(|y| if leap(y) { 366 } else { 365 })
        .sum::<u64>()
        + lengths[..month].iter().sum::<u64>()
        + day
        - 1;
    UNIX_EPOCH.checked_add(Duration::from_secs(
        days * 86400 + hour * 3600 + minute * 60 + second,
    ))
}

fn freshness_lifetime(headers: &[(String, String)], now: SystemTime) -> Option<Duration> {
    let header = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    };
    let mut max_age = None;
    for (_, value) in headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("cache-control"))
    {
        for directive in value.split(',') {
            if let Some((name, value)) = directive.trim().split_once('=')
                && name.trim().eq_ignore_ascii_case("max-age")
            {
                let seconds: u64 = value.trim().trim_matches('"').parse().ok()?;
                if max_age.replace(Duration::from_secs(seconds)).is_some() {
                    return None;
                }
            }
        }
    }
    let date = header("date").and_then(http_date).unwrap_or(now);
    let age = header("age").map_or(Some(0), |v| v.trim().parse::<u64>().ok())?;
    let age = Duration::from_secs(age).max(now.duration_since(date).unwrap_or_default());
    let lifetime = match max_age {
        Some(age) => age,
        None => http_date(header("expires")?)?.duration_since(date).ok()?,
    };
    let remaining = lifetime.checked_sub(age)?;
    (!remaining.is_zero()).then_some(remaining)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_headers_and_response_variants_exclude_assets() {
        let cache = PublicAssetCache::new();
        let url = "https://x.test/app.js";
        let public = vec![("cache-control".into(), "public, max-age=60".into())];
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

    #[test]
    fn expired_assets_are_misses_even_if_marked_immutable() {
        let cache = PublicAssetCache::new();
        let url = "https://x.test/app.js";
        let headers = vec![(
            "Cache-Control".into(),
            "public, max-age=60, immutable".into(),
        )];
        cache.maybe_store("GET", url, 200, &[], &headers, None, b"original");
        assert!(cache.get("GET", url, &[]).is_some());
        cache
            .inner
            .write()
            .unwrap()
            .entries
            .get_mut(url)
            .unwrap()
            .stored_at = Instant::now() - Duration::from_secs(61);
        assert!(cache.get("GET", url, &[]).is_none());
        assert_eq!(cache.stats(), (1, 1));
    }

    #[test]
    fn freshness_prefers_max_age_and_accounts_for_expiry_and_age() {
        let now = http_date("Wed, 21 Oct 2015 07:28:00 GMT").unwrap();
        let mut headers = vec![
            ("Date".into(), "Wed, 21 Oct 2015 07:28:00 GMT".into()),
            ("Expires".into(), "Wed, 21 Oct 2015 07:29:00 GMT".into()),
            ("Age".into(), "10".into()),
        ];
        assert_eq!(
            freshness_lifetime(&headers, now),
            Some(Duration::from_secs(50))
        );
        assert_eq!(
            freshness_lifetime(&headers, now + Duration::from_secs(61)),
            None
        );
        headers.push(("Cache-Control".into(), "max-age=120".into()));
        assert_eq!(
            freshness_lifetime(&headers, now),
            Some(Duration::from_secs(110))
        );
        headers.push(("Cache-Control".into(), "max-age=0".into()));
        assert_eq!(freshness_lifetime(&headers, now), None);
    }
}
