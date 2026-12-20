//! Polite multi-page crawler (`farsite crawl`), RFC 9309 `robots.txt` parser,
//! and sitemap / broken-link inventory (`farsite links --check-broken --sitemap`).

use farsite_net::{NetClient, NetError, NetResponse};
use farsite_proto::HttpPolicy;
use farsite_proto::ReadFormat;
use farsite_semantic::{
    ExtractedLink, extract_html_readability_and_links, resolve_url, url_origin,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::Duration;
use tokio::time::Instant;
use url::Url;

const MAX_CRAWL_DELAY_SECS: f64 = 30.0;
const MAX_RETRY_AFTER_SECS: f64 = 10.0;

#[derive(Debug, Clone, Default)]
pub struct RobotsRules {
    pub allow: Vec<String>,
    pub disallow: Vec<String>,
    pub sitemaps: Vec<String>,
    pub crawl_delay_secs: Option<f64>,
}

impl RobotsRules {
    /// Parse a `robots.txt` body selecting rules matching `user_agent` or `*` (longest-match precedence).
    pub fn parse(body: &str, user_agent: &str) -> Self {
        let mut out = Self::default();
        let ua_low = user_agent.to_ascii_lowercase();
        let mut active_agents: Vec<String> = Vec::new();
        let mut seen_directive = false;
        let mut specific_allow = Vec::new();
        let mut specific_disallow = Vec::new();
        let mut wildcard_allow = Vec::new();
        let mut wildcard_disallow = Vec::new();
        let mut specific_matched = false;
        let mut specific_delay: Option<f64> = None;
        let mut wildcard_delay: Option<f64> = None;

        for raw_line in body.lines() {
            let line = raw_line.split('#').next().unwrap_or("").trim();
            if line.is_empty() {
                continue;
            }
            let Some((k, v)) = line.split_once(':') else {
                continue;
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            match key.as_str() {
                "sitemap" => {
                    if !val.is_empty() {
                        out.sitemaps.push(val.to_string());
                    }
                }
                "user-agent" => {
                    if seen_directive {
                        active_agents.clear();
                        seen_directive = false;
                    }
                    active_agents.push(val.to_ascii_lowercase());
                }
                "allow" | "disallow" => {
                    seen_directive = true;
                    let is_specific = active_agents
                        .iter()
                        .any(|a| !a.is_empty() && a != "*" && ua_low.contains(a.as_str()));
                    let is_wild = active_agents.iter().any(|a| a == "*");
                    if is_specific {
                        specific_matched = true;
                        if key == "allow" && !val.is_empty() {
                            specific_allow.push(val.to_string());
                        } else if key == "disallow" && !val.is_empty() {
                            specific_disallow.push(val.to_string());
                        }
                    } else if is_wild {
                        if key == "allow" && !val.is_empty() {
                            wildcard_allow.push(val.to_string());
                        } else if key == "disallow" && !val.is_empty() {
                            wildcard_disallow.push(val.to_string());
                        }
                    }
                }
                "crawl-delay" => {
                    seen_directive = true;
                    if let Ok(d) = val.parse::<f64>()
                        && d.is_finite() && d >= 0.0
                    {
                        if active_agents.iter().any(|a| !a.is_empty() && a != "*" && ua_low.contains(a.as_str())) {
                            specific_matched = true;
                            specific_delay = Some(specific_delay.map_or(d, |old| old.max(d)));
                        } else if active_agents.iter().any(|a| a == "*") {
                            wildcard_delay = Some(wildcard_delay.map_or(d, |old| old.max(d)));
                        }
                    }
                }
                _ => {}
            }
        }

        if specific_matched {
            out.allow = specific_allow;
            out.disallow = specific_disallow;
            out.crawl_delay_secs = specific_delay;
        } else {
            out.allow = wildcard_allow;
            out.disallow = wildcard_disallow;
            out.crawl_delay_secs = wildcard_delay;
        }
        out
    }

    pub fn is_allowed(&self, path_and_query: &str) -> bool {
        let mut best_allow: Option<usize> = None;
        let mut best_disallow: Option<usize> = None;
        for pat in &self.allow {
            if robots_pattern_matches(pat, path_and_query) {
                best_allow = Some(best_allow.map_or(pat.len(), |b| b.max(pat.len())));
            }
        }
        for pat in &self.disallow {
            if robots_pattern_matches(pat, path_and_query) {
                best_disallow = Some(best_disallow.map_or(pat.len(), |b| b.max(pat.len())));
            }
        }
        match (best_allow, best_disallow) {
            (_, None) => true,
            (None, Some(_)) => false,
            (Some(a), Some(d)) => a >= d,
        }
    }
}

fn robots_pattern_matches(pattern: &str, path: &str) -> bool {
    if pattern.is_empty() {
        return false;
    }
    let (core, anchored_end) = match pattern.strip_suffix('$') {
        Some(p) => (p, true),
        None => (pattern, false),
    };
    let parts: Vec<&str> = core.split('*').collect();
    if parts.len() == 1 {
        return if anchored_end {
            path == core
        } else {
            path.starts_with(core)
        };
    }
    let mut rest = path;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            if !rest.starts_with(part) {
                return false;
            }
            rest = &rest[part.len()..];
        } else if let Some(pos) = rest.find(part) {
            rest = &rest[pos + part.len()..];
        } else {
            return false;
        }
    }
    if anchored_end {
        rest.is_empty()
    } else {
        true
    }
}

/// Extract `<loc>...</loc>` URLs from an XML sitemap (zero extra XML dependencies).
pub fn parse_sitemap_locs(xml: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(start) = rest.find("<loc>") {
        let after = &rest[start + 5..];
        let Some(end) = after.find("</loc>") else {
            break;
        };
        let loc = after[..end].trim();
        if !loc.is_empty() {
            out.push(loc.to_string());
        }
        rest = &after[end + 6..];
    }
    out
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CrawledPage {
    pub url: String,
    pub depth: usize,
    pub status: u16,
    pub title: String,
    pub word_count: usize,
    pub links_found: usize,
    pub content: String,
}

struct OriginRobots {
    rules: RobotsRules,
}

async fn robots_for_origin<'a>(
    net: &NetClient,
    cache: &'a mut HashMap<String, OriginRobots>,
    origin: &str,
) -> &'a mut OriginRobots {
    match cache.entry(origin.to_owned()) {
        std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
        std::collections::hash_map::Entry::Vacant(entry) => {
            let rules = fetch_robots(net, origin).await;
            entry.insert(OriginRobots { rules })
        }
    }
}

fn request_interval(robots_delay: Option<f64>, rps: Option<f64>) -> Duration {
    let rate_delay = rps
        .filter(|rate| rate.is_finite() && *rate > 0.0)
        .map(|rate| (1.0 / rate).min(u64::MAX as f64 / 2.0))
        .unwrap_or_default();
    Duration::from_secs_f64(robots_delay.unwrap_or_default().max(rate_delay))
}

pub fn parse_retry_after_secs(headers: &[(String, String)]) -> Option<f64> {
    headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("retry-after"))
        .and_then(|(_, value)| value.trim().parse::<f64>().ok())
        .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
        .map(|seconds| seconds.min(MAX_RETRY_AFTER_SECS))
}

fn crawl_origin(url: &str) -> Option<String> {
    let parsed = Url::parse(url).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
}

fn crawl_allowed(rules: &RobotsRules, url: &str) -> bool {
    // A delay exceeding the crawl's wait budget makes this origin unavailable.
    rules.crawl_delay_secs.is_none_or(|delay| delay <= MAX_CRAWL_DELAY_SECS)
        && rules.is_allowed(&path_and_query(url))
}

// NetClient enforces origin policy before every transport redirect. Scope the
// policy to this request and restore it even if the crawl future is cancelled.
struct CrawlOriginGuard<'a> {
    net: &'a NetClient,
    previous: HttpPolicy,
}

impl Drop for CrawlOriginGuard<'_> {
    fn drop(&mut self) {
        self.net.set_policy(self.previous.clone());
    }
}

async fn crawl_get(
    net: &NetClient,
    url: &str,
    restrict_origin: bool,
) -> Result<NetResponse, NetError> {
    let previous = net.policy();
    previous.check("GET", url).map_err(NetError::PolicyBlocked)?;
    let _guard = if restrict_origin {
        let origin = crawl_origin(url).ok_or_else(|| NetError::Redirect("invalid HTTP URL".into()))?;
        let mut scoped = previous.clone();
        scoped.allow_origins = vec![origin];
        net.set_policy(scoped);
        Some(CrawlOriginGuard { net, previous })
    } else {
        None
    };
    net.get(url).await
}

async fn crawl_fetch_single_hop(
    net: &NetClient,
    url: &str,
    restrict_origin: bool,
) -> Result<NetResponse, NetError> {
    let previous = net.policy();
    previous.check("GET", url).map_err(NetError::PolicyBlocked)?;
    let _guard = if restrict_origin {
        let origin = crawl_origin(url).ok_or_else(|| NetError::Redirect("invalid HTTP URL".into()))?;
        let mut scoped = previous.clone();
        scoped.allow_origins = vec![origin];
        net.set_policy(scoped);
        Some(CrawlOriginGuard { net, previous })
    } else {
        None
    };
    net.fetch_single_hop("GET", url, &[], None).await
}

enum CrawlFetchError {
    Robots(String),
    Other(String, String),
}

#[allow(clippy::too_many_arguments)]
async fn fetch_crawl_page(
    net: &NetClient,
    robots: &mut HashMap<String, OriginRobots>,
    next_fetch: &mut HashMap<String, Instant>,
    mut url: String,
    allowed_origin: Option<&str>,
    respect_robots: bool,
    rps: Option<f64>,
    retries: &mut usize,
) -> Result<NetResponse, CrawlFetchError> {
    let mut hop = 0;
    let mut retried = false;
    loop {
        let Some(origin) = crawl_origin(&url) else {
            return Err(CrawlFetchError::Other(url, "invalid HTTP URL".into()));
        };
        if allowed_origin.is_some_and(|allowed| allowed != origin) {
            return Err(CrawlFetchError::Other(url, "cross-origin redirect".into()));
        }
        let crawl_delay = if respect_robots {
            let rules = robots_for_origin(net, robots, &origin).await.rules.clone();
            if !crawl_allowed(&rules, &url) {
                return Err(CrawlFetchError::Robots(url));
            }
            rules.crawl_delay_secs
        } else { None };
        let interval = request_interval(crawl_delay, rps);
        let ready_at = *next_fetch.entry(origin.clone()).or_insert_with(Instant::now);
        tokio::time::sleep_until(ready_at).await;
        // Prevent the transport following a cross-origin redirect without
        // either the caller's permitted origin or a fresh robots check.
        let response = crawl_fetch_single_hop(
            net,
            &url,
            allowed_origin.is_some() || respect_robots,
        ).await;
        let request_end = Instant::now();
        let ready_at = request_end.checked_add(interval).unwrap_or_else(|| {
            request_end + Duration::from_secs(MAX_CRAWL_DELAY_SECS as u64)
        });
        next_fetch.insert(origin.clone(), ready_at);
        let response = response.map_err(|e| CrawlFetchError::Other(url.clone(), e.to_string()))?;
        let final_url = strip_fragment(&response.final_url);
        if respect_robots && final_url != url {
            let entry = robots_for_origin(net, robots, &origin).await;
            if !crawl_allowed(&entry.rules, &final_url) {
                return Err(CrawlFetchError::Robots(final_url));
            }
        }
        if matches!(response.status, 301 | 302 | 303 | 307 | 308)
            && let Some((_, location)) = response.headers.iter().find(|(name, _)| name.eq_ignore_ascii_case("location"))
        {
            if hop >= 10 {
                return Err(CrawlFetchError::Other(url, "too many redirects".into()));
            }
            hop += 1;
            let next = Url::parse(&final_url).ok().and_then(|base| base.join(location).ok())
                .ok_or_else(|| CrawlFetchError::Other(url.clone(), "invalid redirect URL".into()))?;
            url = strip_fragment(next.as_str());
            continue;
        }
        if matches!(response.status, 429 | 503) && !retried {
            let delay = parse_retry_after_secs(&response.headers)
                .map(Duration::from_secs_f64)
                .unwrap_or(Duration::from_millis(250));
            let pacing_deadline = *next_fetch.get(&origin).expect("request pacing was recorded");
            tokio::time::sleep_until((Instant::now() + delay).max(pacing_deadline)).await;
            *retries += 1;
            retried = true;
            continue;
        }
        return Ok(response);
    }
}

pub async fn run_polite_crawl(
    net: &NetClient,
    start_url: &str,
    max_pages: usize,
    max_depth: usize,
    same_origin: bool,
    respect_robots: bool,
    format: ReadFormat,
) -> Value {
    run_polite_crawl_with_rps(
        net, start_url, max_pages, max_depth, same_origin, respect_robots, format, None,
    ).await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_polite_crawl_with_rps(
    net: &NetClient,
    start_url: &str,
    max_pages: usize,
    max_depth: usize,
    same_origin: bool,
    respect_robots: bool,
    format: ReadFormat,
    rps: Option<f64>,
) -> Value {
    let cap = max_pages.clamp(1, 200);
    let origin = crawl_origin(start_url);
    let mut robots = HashMap::new();
    let mut next_fetch = HashMap::new();
    let mut retries = 0usize;
    // Bound all candidates, including unavailable hosts, HTTP errors and robots denials.
    let attempt_limit = cap * 2;
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: VecDeque<(String, usize)> = VecDeque::new();
    let canonical_start = strip_fragment(start_url);
    visited.insert(canonical_start.clone());
    queue.push_back((canonical_start, 0));

    let mut pages: Vec<CrawledPage> = Vec::new();
    let mut skipped_by_robots: Vec<String> = Vec::new();
    let mut errors: Vec<Value> = Vec::new();

    for _ in 0..attempt_limit {
        if pages.len() >= cap {
            break;
        }
        let Some((url, depth)) = queue.pop_front() else { break };
        let allowed_origin = origin.as_deref().filter(|_| same_origin);
        let response = fetch_crawl_page(
            net, &mut robots, &mut next_fetch, url.clone(), allowed_origin,
            respect_robots, rps, &mut retries,
        ).await;
        match response {
            Ok(resp) => {
                let final_url = strip_fragment(&resp.final_url);
                let Some(final_origin) = crawl_origin(&final_url) else {
                    errors.push(json!({ "url": url, "depth": depth, "error": "invalid redirect URL" }));
                    continue;
                };
                if same_origin && origin.as_deref() != Some(&final_origin) {
                    errors.push(json!({ "url": url, "depth": depth, "error": "cross-origin redirect" }));
                    continue;
                }
                if resp.status >= 400 {
                    errors.push(json!({ "url": final_url, "depth": depth, "status": resp.status, "error": "HTTP error" }));
                    continue;
                }
                let html = resp.text();
                let (report, links) =
                    extract_html_readability_and_links(&final_url, &html, format, same_origin);
                if depth < max_depth {
                    for link in &links {
                        let next_url = strip_fragment(&link.href);
                        if same_origin
                            && origin.as_deref() != crawl_origin(&next_url).as_deref()
                        {
                            continue;
                        }
                        if visited.insert(next_url.clone()) {
                            queue.push_back((next_url, depth + 1));
                        }
                    }
                }
                pages.push(CrawledPage {
                    url: final_url,
                    depth,
                    status: resp.status,
                    title: report.title,
                    word_count: report.word_count,
                    links_found: links.len(),
                    content: report.content,
                });
            }
            Err(CrawlFetchError::Robots(url)) => {
                skipped_by_robots.push(url);
            }
            Err(CrawlFetchError::Other(url, error)) => {
                errors.push(json!({ "url": url, "depth": depth, "error": error }));
            }
        }
    }

    json!({
        "start_url": start_url,
        "pages_crawled": pages.len(),
        "max_pages": cap,
        "max_depth": max_depth,
        "same_origin": same_origin,
        "respect_robots": respect_robots,
        "retries": retries,
        "skipped_by_robots": skipped_by_robots,
        "errors": errors,
        "pages": pages,
    })
}

pub async fn enrich_links_report(
    net: &NetClient,
    page_url: &str,
    links: Vec<ExtractedLink>,
    check_broken: bool,
    include_sitemap: bool,
) -> Value {
    enrich_links_report_with_cookies(
        net, page_url, links, check_broken, include_sitemap, &HashMap::new(),
    ).await
}

pub(crate) async fn enrich_links_report_with_cookies(
    net: &NetClient,
    page_url: &str,
    links: Vec<ExtractedLink>,
    check_broken: bool,
    include_sitemap: bool,
    cookies: &HashMap<String, Vec<(String, String)>>,
) -> Value {
    let mut link_rows: Vec<Value> = Vec::with_capacity(links.len());
    let mut broken_count = 0usize;

    for l in links {
        if check_broken {
            let headers = cookies.get(&l.href).filter(|pairs| !pairs.is_empty())
                .map(|pairs| vec![("Cookie".into(), pairs.iter()
                    .map(|(name, value)| format!("{name}={value}"))
                    .collect::<Vec<_>>().join("; "))])
                .unwrap_or_default();
            let (status, broken, error) = check_single_link(net, &l.href, &headers).await;
            if broken {
                broken_count += 1;
            }
            link_rows.push(json!({
                "href": l.href,
                "text": l.text,
                "rel": l.rel,
                "external": l.external,
                "status": status,
                "broken": broken,
                "error": error,
            }));
        } else {
            link_rows.push(json!({
                "href": l.href,
                "text": l.text,
                "rel": l.rel,
                "external": l.external,
            }));
        }
    }

    let mut sitemap_urls: Vec<String> = Vec::new();
    if include_sitemap
        && let Some(orig) = url_origin(page_url)
    {
        let robots = fetch_robots(net, &orig).await;
        let mut candidates = robots.sitemaps;
        if candidates.is_empty() {
            candidates.push(format!("{orig}/sitemap.xml"));
        }
        let mut seen = HashSet::new();
        for sm_url in candidates.into_iter().take(5) {
            let resolved = resolve_url(&orig, &sm_url);
            if url_origin(&resolved).as_deref() != Some(orig.as_str()) {
                continue;
            }
            if let Ok(resp) = net.get(&resolved).await
                && resp.status < 400
            {
                for loc in parse_sitemap_locs(&resp.text()) {
                    if seen.insert(loc.clone()) {
                        sitemap_urls.push(loc);
                    }
                }
            }
        }
    }

    json!({
        "url": page_url,
        "count": link_rows.len(),
        "checked_broken": check_broken,
        "broken_count": broken_count,
        "links": link_rows,
        "sitemap_count": sitemap_urls.len(),
        "sitemap_urls": sitemap_urls,
    })
}

async fn check_single_link(
    net: &NetClient, url: &str, headers: &[(String, String)],
) -> (Option<u16>, bool, Option<String>) {
    match net.fetch("HEAD", url, headers, None).await {
        Ok(r) if r.status == 405 || r.status == 501 => match net.fetch("GET", url, headers, None).await {
            Ok(g) => (Some(g.status), g.status >= 400, None),
            Err(e) => (None, true, Some(e.to_string())),
        },
        Ok(r) => (Some(r.status), r.status >= 400, None),
        Err(e) => (None, true, Some(e.to_string())),
    }
}

async fn fetch_robots(net: &NetClient, origin: &str) -> RobotsRules {
    let url = format!("{origin}/robots.txt");
    match crawl_get(net, &url, true).await {
        Ok(resp) if (200..300).contains(&resp.status) => RobotsRules::parse(&resp.text(), "farsite"),
        // RFC 9309: 4xx is unavailable; server/network failures are unreachable.
        Ok(resp) if (400..500).contains(&resp.status) => RobotsRules::default(),
        _ => RobotsRules { disallow: vec!["/".into()], ..RobotsRules::default() },
    }
}

fn strip_fragment(url: &str) -> String {
    url.split('#').next().unwrap_or(url).to_string()
}

fn path_and_query(url: &str) -> String {
    let Ok(parsed) = Url::parse(url) else { return "/".into() };
    match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_string(),
    }
}


#[cfg(test)]
mod tests {
    //! Incorrect origin or delay parsing can send requests to prohibited pages.
    use super::*;

    #[test]
    fn crawl_delay_is_selected_for_the_crawler_and_bounded() {
        let rules = RobotsRules::parse(
            "User-agent: *\nCrawl-delay: 1\nUser-agent: farsite\nCrawl-delay: 2.5\nUser-agent: other\nCrawl-delay: 999",
            "farsite",
        );
        assert_eq!(rules.crawl_delay_secs, Some(2.5));
        assert!(crawl_allowed(&rules, "https://example.test/a"));
        let rules = RobotsRules::parse("User-agent: *\nCrawl-delay: 1000", "farsite");
        assert!(!crawl_allowed(&rules, "https://example.test/a"));
    }

    #[test]
    fn robots_path_includes_query_even_without_explicit_slash() {
        assert_eq!(path_and_query("https://example.test?secret=1#fragment"), "/?secret=1");
        assert_eq!(crawl_origin("https://EXAMPLE.test:443/a"), Some("https://example.test".into()));
    }

    #[test]
    fn retry_after_parses_delta_seconds_and_caps_waits() {
        let header = |value: &str| vec![("Retry-After".into(), value.into())];
        assert_eq!(parse_retry_after_secs(&header("2")), Some(2.0));
        assert_eq!(parse_retry_after_secs(&header("20")), Some(10.0));
        assert_eq!(parse_retry_after_secs(&header("Wed, 21 Oct 2015 07:28:00 GMT")), None);
        assert_eq!(parse_retry_after_secs(&header("-1")), None);
    }

    #[test]
    fn request_interval_uses_the_stricter_origin_delay() {
        assert_eq!(request_interval(Some(0.75), Some(2.0)), Duration::from_millis(750));
        assert_eq!(request_interval(Some(2.0), Some(4.0)), Duration::from_secs(2));
        assert_eq!(request_interval(None, Some(0.5)), Duration::from_secs(2));
        assert_eq!(request_interval(None, Some(0.01)), Duration::from_secs(100));
    }

    #[tokio::test]
    async fn crawl_retries_a_rate_limited_page_once() {
        use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::TcpListener};
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for attempt in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = [0; 1024];
                let _ = stream.read(&mut request).await.unwrap();
                let (status, headers, body) = if attempt == 0 {
                    ("429 Too Many Requests", "Retry-After: 0\r\n", "busy")
                } else { ("200 OK", "", "<html><title>Ready</title><p>Ready</p></html>") };
                let response = format!("HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let net = NetClient::new().unwrap();
        let report = run_polite_crawl_with_rps(&net, &format!("http://{address}/"), 1, 0, true, false, ReadFormat::Md, None).await;
        server.await.unwrap();
        assert_eq!(report["retries"], 1);
        assert_eq!(report["pages_crawled"], 1);
        assert_eq!(net.history().len(), 2);
    }

    #[tokio::test]
    async fn crawl_checks_robots_before_following_mock_redirect() {
        let net = NetClient::new().unwrap();
        net.set_offline(true);
        net.add_mock(farsite_net::MockRule::new(
            "https://example.test/robots.txt", 200, "text/plain",
            b"User-agent: *\nDisallow: /private".to_vec(),
        ));
        net.add_mock(farsite_net::MockRule::new(
            "https://example.test/start", 302, "text/html", Vec::new(),
        ).with_extra_headers(vec![("Location".into(), "/private".into())]));
        let report = run_polite_crawl(&net, "https://example.test/start", 3, 1, true, true, ReadFormat::Md).await;
        assert_eq!(report["skipped_by_robots"], json!(["https://example.test/private"]));
        assert!(!net.history().iter().any(|exchange| exchange.url.ends_with("/private")));
        assert!(net.policy().is_empty());
    }
}
