//! Mozilla-Readability-style full-page content extraction (`farsite read`) and link inventory (`farsite links`).
//! Strips navigation/chrome/ads/boilerplate and converts main article content to clean GitHub-Flavored Markdown.

use crate::graph::SemanticGraph;
use farsite_proto::{
    ActionDiagnostic, DiagnosticCode, ExtractFormat, IpcResponse, NodeState,
    PageSnapshot, RawNode, ReadFormat, RegionId, RegionKind,
};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadabilityReport {
    pub url: String,
    pub title: String,
    pub word_count: usize,
    pub reading_time_min: f32,
    pub format: ReadFormat,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedLink {
    pub href: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rel: Option<String>,
    pub external: bool,
}

const BOILERPLATE_TAGS: &[&str] = &[
    "nav", "header", "footer", "aside", "script", "style", "noscript", "template", "svg", "canvas",
    "iframe", "form", "dialog",
];

const BOILERPLATE_TOKENS: &[&str] = &[
    "navbar",
    "nav-bar",
    "sidebar",
    "side-bar",
    "footer",
    "cookie",
    "consent",
    "banner",
    "breadcrumb",
    "advert",
    "sponsor",
    "social-share",
    "newsletter",
    "popup",
    "modal",
];

/// Extract clean Readability content from a `PageSnapshot` (works identically across all three engines).
pub fn extract_readability(snapshot: &PageSnapshot, format: ReadFormat) -> ReadabilityReport {
    let by_id: HashMap<u64, &RawNode> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
    let base_urls = snapshot_base_urls(snapshot);
    let mut children: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut roots: Vec<u64> = Vec::new();
    for node in &snapshot.nodes {
        if let Some(pid) = node.parent_id
            && by_id.contains_key(&pid)
        {
            children.entry(pid).or_default().push(node.id);
        } else {
            roots.push(node.id);
        }
    }

    // Prefer <article>, <main>, [role=main], or highest text-density non-boilerplate container.
    let best_root = pick_best_snapshot_root(snapshot, &by_id, &children, &roots);
    let mut blocks: Vec<String> = Vec::new();
    let mut seen_text: HashSet<String> = HashSet::new();
    let mut visited: HashSet<u64> = HashSet::new();

    if let Some(root_id) = best_root {
        render_snapshot_node(
            root_id,
            &by_id,
            &children,
            &base_urls,
            format,
            &mut blocks,
            &mut seen_text,
            &mut visited,
        );
    }
    if blocks.is_empty() {
        for &r in &roots {
            render_snapshot_node(
                r,
                &by_id,
                &children,
                &base_urls,
                format,
                &mut blocks,
                &mut seen_text,
                &mut visited,
            );
        }
    }

    let content = finalize_blocks(&snapshot.title, blocks, format);
    let word_count = content.split_whitespace().count();
    let reading_time_min = ((word_count as f32 / 200.0) * 10.0).round() / 10.0;
    ReadabilityReport {
        url: snapshot.url.clone(),
        title: snapshot.title.clone(),
        word_count,
        reading_time_min,
        format,
        content,
    }
}

fn snapshot_base_urls(snapshot: &PageSnapshot) -> HashMap<u64, String> {
    let mut document_urls: HashMap<_, _> = snapshot.frames.iter()
        .map(|frame| (frame.frame_id, frame.url.as_str())).collect();
    document_urls.entry(0).or_insert(&snapshot.url);
    let mut frame_bases = HashMap::new();
    for node in &snapshot.nodes {
        if node.tag == "base" && let Some(href) = node.attr("href") {
            let url = document_urls.get(&node.frame_id).copied().unwrap_or(&snapshot.url);
            frame_bases.entry(node.frame_id).or_insert_with(|| resolve_url(url, href));
        }
    }
    snapshot.nodes.iter().map(|node| {
        let document = document_urls.get(&node.frame_id).copied().unwrap_or(&snapshot.url);
        let base = if let Some(uri) = node.base_uri() {
            resolve_url(document, uri)
        } else {
            frame_bases.get(&node.frame_id).cloned().unwrap_or_else(|| document.to_owned())
        };
        (node.id, base)
    }).collect()
}

/// Extract all `<a href>` links from a `PageSnapshot`, resolving relative URLs against the node or document base URI.
pub fn extract_links_from_snapshot(
    snapshot: &PageSnapshot,
    same_origin: bool,
) -> Vec<ExtractedLink> {
    let base_origin = url_origin(&snapshot.url);
    let base_urls = snapshot_base_urls(snapshot);
    let mut seen: HashSet<String> = HashSet::new();
    let mut out = Vec::new();
    for node in &snapshot.nodes {
        if !node.tag.eq_ignore_ascii_case("a") {
            continue;
        }
        let Some(raw_href) = node.attr("href").map(str::trim) else {
            continue;
        };
        if raw_href.is_empty()
            || raw_href.starts_with('#')
            || raw_href.starts_with("javascript:")
            || raw_href.starts_with("mailto:")
            || raw_href.starts_with("tel:")
        {
            continue;
        }
        let resolved = resolve_url(&base_urls[&node.id], raw_href);
        let external = match (&base_origin, url_origin(&resolved)) {
            (Some(a), Some(b)) => !a.eq_ignore_ascii_case(&b),
            _ => false,
        };
        if same_origin && external {
            continue;
        }
        if !seen.insert(resolved.clone()) {
            continue;
        }
        let text = node
            .name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&node.text)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        out.push(ExtractedLink {
            href: resolved,
            text,
            rel: node.attr("rel").map(ToString::to_string),
            external,
        });
    }
    out
}

/// Parse raw HTML directly (used by `farsite crawl`) and produce both a Readability report and resolved links.
pub fn extract_html_readability_and_links(
    url: &str,
    html: &str,
    format: ReadFormat,
    same_origin_links: bool,
) -> (ReadabilityReport, Vec<ExtractedLink>) {
    let snap = static_html_snapshot(url, html);
    let report = extract_readability(&snap, format);
    let links = extract_links_from_snapshot(&snap, same_origin_links);
    (report, links)
}

// Crawl operates on HTTP responses without executing scripts or launching a browser.
fn static_html_snapshot(url: &str, html: &str) -> PageSnapshot {
    let document = Html::parse_document(html);
    let title = document
        .select(&Selector::parse("title").expect("valid selector"))
        .next()
        .map(|node| node.text().collect::<String>())
        .unwrap_or_default();
    let elements = document
        .select(&Selector::parse("*").expect("valid selector"))
        .collect::<Vec<_>>();
    let ids: HashMap<_, _> = elements
        .iter()
        .enumerate()
        .map(|(index, element)| (element.id(), index as u64 + 1))
        .collect();
    let nodes = elements
        .iter()
        .map(|element| {
            let value = element.value();
            let attrs = value
                .attrs()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect();
            let hidden =
                value.attr("hidden").is_some() || value.attr("aria-hidden") == Some("true");
            RawNode {
                id: ids[&element.id()],
                parent_id: element
                    .parent()
                    .and_then(|parent| ids.get(&parent.id()).copied()),
                frame_id: 0,
                tag: value.name().into(),
                role: value.attr("role").unwrap_or_default().into(),
                name: value.attr("aria-label").map(str::to_string),
                value: None,
                attrs,
                text: element.text().collect::<Vec<_>>().join(" "),
                states: if hidden {
                    vec![NodeState::Hidden]
                } else {
                    Vec::new()
                },
                rect: None,
                occluded_by: None,
                listeners: Vec::new(),
                opacity: 1.0,
                offscreen: false,
                untrusted_content: false,
                aria_level: None,
                aria_controls: None,
                aria_owns: None,
                aria_activedescendant: None,
                aria_describedby: None,
                aria_errormessage: None,
                is_modal_top_layer: false,
                is_popover_open: false,
                is_content_editable: false,
            }
        })
        .collect();
    PageSnapshot {
        url: url.into(),
        title,
        generation: 1,
        tab_id: 0,
        doc_epoch: 0,
        engine: farsite_proto::EngineKind::Chrome,
        viewport: (0, 0),
        frames: Vec::new(),
        nodes,
        dirty_ids: Vec::new(),
        removed_refs: Vec::new(),
        active_dialog: None,
    }
}

fn is_boilerplate_snapshot(node: &RawNode) -> bool {
    if node.states.contains(&NodeState::Hidden) {
        return true;
    }
    let tag = node.tag.to_ascii_lowercase();
    if BOILERPLATE_TAGS.contains(&tag.as_str()) {
        return true;
    }
    if matches!(
        node.role.to_ascii_lowercase().as_str(),
        "navigation" | "banner" | "contentinfo" | "complementary" | "search"
    ) {
        return true;
    }
    let class_id = format!(
        "{} {}",
        node.attr("class").unwrap_or(""),
        node.attr("id").unwrap_or("")
    )
    .to_ascii_lowercase();
    BOILERPLATE_TOKENS.iter().any(|tok| class_id.contains(tok))
}

fn pick_best_snapshot_root(
    snapshot: &PageSnapshot,
    by_id: &HashMap<u64, &RawNode>,
    children: &HashMap<u64, Vec<u64>>,
    roots: &[u64],
) -> Option<u64> {
    for target in ["article", "main"] {
        if let Some(n) = snapshot
            .nodes
            .iter()
            .find(|n| n.tag.eq_ignore_ascii_case(target) && !n.states.contains(&NodeState::Hidden))
        {
            return Some(n.id);
        }
    }
    if let Some(n) = snapshot
        .nodes
        .iter()
        .find(|n| n.role.eq_ignore_ascii_case("main") && !n.states.contains(&NodeState::Hidden))
    {
        return Some(n.id);
    }
    // Score containers by non-link text length.
    let mut best: Option<(usize, u64)> = None;
    for node in &snapshot.nodes {
        if is_boilerplate_snapshot(node) {
            continue;
        }
        let tag = node.tag.to_ascii_lowercase();
        if matches!(tag.as_str(), "section" | "div" | "body") {
            let score = subtree_text_score(node.id, by_id, children, 0);
            if score > 0 && best.is_none_or(|(bs, _)| score > bs) {
                best = Some((score, node.id));
            }
        }
    }
    best.map(|(_, id)| id).or_else(|| roots.first().copied())
}

fn subtree_text_score(
    id: u64,
    by_id: &HashMap<u64, &RawNode>,
    children: &HashMap<u64, Vec<u64>>,
    depth: usize,
) -> usize {
    if depth > 12 {
        return 0;
    }
    let Some(node) = by_id.get(&id) else {
        return 0;
    };
    if is_boilerplate_snapshot(node) {
        return 0;
    }
    let mut total = node.text.trim().len();
    if node.tag.eq_ignore_ascii_case("a") {
        total /= 4;
    }
    if let Some(kids) = children.get(&id) {
        for &k in kids {
            total += subtree_text_score(k, by_id, children, depth + 1);
        }
    }
    total
}

#[allow(clippy::too_many_arguments)]
fn render_snapshot_node(
    id: u64,
    by_id: &HashMap<u64, &RawNode>,
    children: &HashMap<u64, Vec<u64>>,
    base_urls: &HashMap<u64, String>,
    format: ReadFormat,
    blocks: &mut Vec<String>,
    seen_text: &mut HashSet<String>,
    visited: &mut HashSet<u64>,
) {
    if !visited.insert(id) {
        return;
    }
    let Some(node) = by_id.get(&id) else {
        return;
    };
    if is_boilerplate_snapshot(node) {
        return;
    }
    let tag = node.tag.to_ascii_lowercase();
    let md = format == ReadFormat::Md;
    let text = collapse_ws(&node.text);

    match tag.as_str() {
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
            let level = tag[1..].parse::<usize>().unwrap_or(2).clamp(1, 6);
            let t = if !text.is_empty() {
                text
            } else {
                collect_snapshot_subtree_text(id, by_id, children)
            };
            if !t.is_empty() && seen_text.insert(t.clone()) {
                if md {
                    blocks.push(format!("{} {t}", "#".repeat(level)));
                } else {
                    blocks.push(t);
                }
            }
            return;
        }
        "pre" | "code" => {
            let t = if !text.is_empty() {
                text
            } else {
                collect_snapshot_subtree_text(id, by_id, children)
            };
            if !t.is_empty() && seen_text.insert(t.clone()) {
                if md && tag == "pre" {
                    blocks.push(format!("```\n{t}\n```"));
                } else {
                    blocks.push(t);
                }
            }
            return;
        }
        "blockquote" => {
            let t = if !text.is_empty() {
                text
            } else {
                collect_snapshot_subtree_text(id, by_id, children)
            };
            if !t.is_empty() && seen_text.insert(t.clone()) {
                if md {
                    blocks.push(format!("> {t}"));
                } else {
                    blocks.push(t);
                }
            }
            return;
        }
        "li" => {
            let t = if !text.is_empty() {
                text
            } else {
                collect_snapshot_subtree_text(id, by_id, children)
            };
            if !t.is_empty() && seen_text.insert(t.clone()) {
                if md {
                    blocks.push(format!("- {t}"));
                } else {
                    blocks.push(t);
                }
            }
            return;
        }
        "p" => {
            let t = render_snapshot_inline(id, by_id, children, base_urls, md);
            if !t.is_empty() && seen_text.insert(t.clone()) {
                blocks.push(t);
            }
            return;
        }
        "a" => {
            if let Some(href) = node.attr("href")
                && !text.is_empty()
                && seen_text.insert(text.clone())
            {
                if md {
                    blocks.push(format!("[{text}]({})", resolve_url(&base_urls[&id], href)));
                } else {
                    blocks.push(text);
                }
                return;
            }
        }
        "img" => {
            let alt = node.attr("alt").unwrap_or("").trim();
            if let Some(src) = node.attr("src")
                && !alt.is_empty()
                && md
                && seen_text.insert(alt.to_string())
            {
                blocks.push(format!("![{alt}]({})", resolve_url(&base_urls[&id], src)));
            }
            return;
        }
        "table" => {
            let table_md = render_snapshot_table(id, by_id, children, md);
            if !table_md.is_empty() && seen_text.insert(table_md.clone()) {
                blocks.push(table_md);
            }
            return;
        }
        _ => {}
    }

    if let Some(kids) = children.get(&id)
        && !kids.is_empty()
    {
        for &k in kids {
            render_snapshot_node(
                k, by_id, children, base_urls, format, blocks, seen_text, visited,
            );
        }
        return;
    }
    if !text.is_empty() && seen_text.insert(text.clone()) {
        blocks.push(text);
    }
}

fn render_snapshot_inline(
    id: u64,
    by_id: &HashMap<u64, &RawNode>,
    children: &HashMap<u64, Vec<u64>>,
    base_urls: &HashMap<u64, String>,
    md: bool,
) -> String {
    let Some(node) = by_id.get(&id) else {
        return String::new();
    };
    let kids = children.get(&id);
    if kids.is_none_or(|k| k.is_empty()) {
        let t = collapse_ws(&node.text);
        if md
            && node.tag.eq_ignore_ascii_case("a")
            && let Some(href) = node.attr("href")
            && !t.is_empty()
        {
            return format!("[{t}]({})", resolve_url(&base_urls[&id], href));
        }
        return t;
    }
    let own = collapse_ws(&node.text);
    let mut parts = Vec::new();
    if !own.is_empty() {
        parts.push(own);
    }
    if let Some(kids) = kids {
        for &k in kids {
            let piece = render_snapshot_inline(k, by_id, children, base_urls, md);
            if !piece.is_empty() && !parts.iter().any(|p| p.contains(&piece)) {
                parts.push(piece);
            }
        }
    }
    parts.join(" ")
}

fn collect_snapshot_subtree_text(
    id: u64,
    by_id: &HashMap<u64, &RawNode>,
    children: &HashMap<u64, Vec<u64>>,
) -> String {
    let Some(node) = by_id.get(&id) else {
        return String::new();
    };
    let own = collapse_ws(&node.text);
    if !own.is_empty() {
        return own;
    }
    let mut parts = Vec::new();
    if let Some(kids) = children.get(&id) {
        for &k in kids {
            let t = collect_snapshot_subtree_text(k, by_id, children);
            if !t.is_empty() {
                parts.push(t);
            }
        }
    }
    parts.join(" ")
}

fn render_snapshot_table(
    table_id: u64,
    by_id: &HashMap<u64, &RawNode>,
    children: &HashMap<u64, Vec<u64>>,
    md: bool,
) -> String {
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut stack = vec![table_id];
    while let Some(cur) = stack.pop() {
        if let Some(node) = by_id.get(&cur)
            && node.tag.eq_ignore_ascii_case("tr")
        {
            let mut cells = Vec::new();
            if let Some(kids) = children.get(&cur) {
                for &c in kids {
                    if let Some(cn) = by_id.get(&c)
                        && (cn.tag.eq_ignore_ascii_case("td") || cn.tag.eq_ignore_ascii_case("th"))
                    {
                        cells.push(collect_snapshot_subtree_text(c, by_id, children));
                    }
                }
            }
            if !cells.is_empty() {
                rows.push(cells);
            }
            continue;
        }
        if let Some(kids) = children.get(&cur) {
            for &k in kids.iter().rev() {
                stack.push(k);
            }
        }
    }
    if rows.is_empty() {
        return String::new();
    }
    if !md {
        return rows
            .iter()
            .map(|r| r.join("\t"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    let cols = rows.iter().map(Vec::len).max().unwrap_or(1);
    let mut out = Vec::new();
    for (idx, row) in rows.iter().enumerate() {
        let mut padded = row.clone();
        padded.resize(cols, String::new());
        out.push(format!("| {} |", padded.join(" | ")));
        if idx == 0 {
            out.push(format!("| {} |", vec!["---"; cols].join(" | ")));
        }
    }
    out.join("\n")
}

fn finalize_blocks(title: &str, mut blocks: Vec<String>, format: ReadFormat) -> String {
    let clean_title = collapse_ws(title);
    if format == ReadFormat::Md
        && !clean_title.is_empty()
        && !blocks.first().is_some_and(|b| b.contains(&clean_title))
    {
        blocks.insert(0, format!("# {clean_title}"));
    }
    blocks.join("\n\n")
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Resolve a relative URL against a base URL cleanly without extra crate dependencies.
pub fn resolve_url(base: &str, href: &str) -> String {
    let trimmed = href.trim();
    if trimmed.starts_with("http://") || trimmed.starts_with("https://") {
        return trimmed.to_string();
    }
    if let Some(resolved) = farsite_proto::ir::snapshot::resolve_relative_url(base, trimmed) {
        return resolved;
    }
    if trimmed.starts_with("//") {
        let scheme = base.split("://").next().unwrap_or("https");
        return format!("{scheme}:{trimmed}");
    }
    let Some(origin) = url_origin(base) else {
        return trimmed.to_string();
    };
    if trimmed.starts_with('/') {
        return format!("{origin}{trimmed}");
    }
    let without_frag = base.split('#').next().unwrap_or(base);
    let without_query = without_frag.split('?').next().unwrap_or(without_frag);
    let dir = match without_query.rfind('/') {
        Some(pos) if pos >= origin.len() => &without_query[..=pos],
        _ => return format!("{origin}/{trimmed}"),
    };
    format!("{dir}{trimmed}")
}

pub fn url_origin(raw: &str) -> Option<String> {
    let (scheme, rest) = raw.split_once("://")?;
    let host = rest.split(['/', '?', '#']).next()?;
    if host.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{host}"))
}


/// Extract a semantic region as Markdown or structured table/JSON data.
pub fn extract_region(
    snap: &PageSnapshot,
    graph: &SemanticGraph,
    region: RegionId,
    format: ExtractFormat,
) -> IpcResponse {
    let Some(entry) = graph.region_entry(region) else {
        return IpcResponse::Error {
            diagnostic: ActionDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("unknown region {region}"),
                target: None,
                blocking_ref: None,
                suggested_ref: None,
            },
        };
    };
    let root_id = entry.raw_node_id;
    let by_id: std::collections::HashMap<u64, _> = snap.nodes.iter().map(|n| (n.id, n)).collect();
    let root_text = by_id
        .get(&root_id)
        .map(|n| n.text.clone())
        .unwrap_or_default();

    match format {
        ExtractFormat::Md => IpcResponse::Text { content: root_text },
        ExtractFormat::Json | ExtractFormat::Table | ExtractFormat::Csv | ExtractFormat::Jsonl => {
            if entry.summary.kind == RegionKind::Table {
                let mut children: std::collections::HashMap<u64, Vec<u64>> =
                    std::collections::HashMap::new();
                for n in &snap.nodes {
                    if let Some(p) = n.parent_id {
                        children.entry(p).or_default().push(n.id);
                    }
                }
                let mut headers = Vec::new();
                let mut rows = Vec::new();
                let mut stack = vec![root_id];
                while let Some(id) = stack.pop() {
                    if let Some(n) = by_id.get(&id)
                        && n.tag == "tr"
                    {
                        let cells: Vec<String> = children
                            .get(&id)
                            .cloned()
                            .unwrap_or_default()
                            .into_iter()
                            .filter_map(|cid| by_id.get(&cid))
                            .filter(|c| c.tag == "td" || c.tag == "th")
                            .map(|c| c.text.clone())
                            .collect();
                        let is_header = children.get(&id).is_some_and(|cs| {
                            cs.iter()
                                .all(|c| by_id.get(c).is_some_and(|x| x.tag == "th"))
                        });
                        if is_header && headers.is_empty() {
                            headers = cells;
                        } else if !cells.is_empty() {
                            rows.push(cells);
                        }
                        continue;
                    }
                    if let Some(cs) = children.get(&id) {
                        for &c in cs.iter().rev() {
                            stack.push(c);
                        }
                    }
                }
                IpcResponse::Json {
                    value: json!({ "headers": headers, "rows": rows }),
                }
            } else {
                IpcResponse::Json {
                    value: json!({
                        "region": entry.summary,
                        "text": root_text,
                        "nodes": entry.nodes,
                    }),
                }
            }
        }
    }
}
