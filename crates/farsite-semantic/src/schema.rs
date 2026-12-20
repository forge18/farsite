//! Deterministic ARIA YAML snapshot rendering/diffing and zero-LLM JSON Schema extraction.

use crate::graph::{SemanticGraph, effective_role, safe_name_value, MASKED_PLACEHOLDER};
use crate::TextMatcher;
use farsite_proto::{NodeState, PageSnapshot, RawNode, RegionId, RegionKind};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AriaSnapshotDiff {
    pub matched: bool,
    pub diff_lines: Vec<String>,
}

/// Compact ARIA data retained independently of the interactive zoom view.
#[derive(Debug, Clone, Default)]
pub(crate) struct AriaTree {
    nodes: HashMap<u64, AriaNode>,
    children: HashMap<u64, Vec<u64>>,
}

#[derive(Debug, Clone)]
struct AriaNode {
    role: String,
    name: Option<String>,
    attributes: String,
    text: String,
    value: Option<String>,
    hidden: bool,
}

impl AriaTree {
    pub(crate) fn from_nodes(nodes: &[RawNode], parents: &HashMap<u64, u64>, mask_untrusted: bool) -> Self {
        let mut tree = Self::default();
        let by_id: HashMap<_, _> = nodes.iter().map(|node| (node.id, node)).collect();
        for raw in nodes {
            if let Some(&parent) = parents.get(&raw.id) {
                tree.children.entry(parent).or_default().push(raw.id);
            }
        }
        for raw in nodes {
            let (name, value) = safe_name_value(raw, mask_untrusted);
            let masked = name.as_deref() == Some(MASKED_PLACEHOLDER);
            let text = if tree.children.contains_key(&raw.id) {
                String::new()
            } else if masked {
                MASKED_PLACEHOLDER.to_string()
            } else {
                raw.text.clone()
            };
            tree.nodes.insert(raw.id, AriaNode {
                role: effective_role(raw).to_string(),
                name,
                attributes: aria_attributes(raw),
                text,
                value,
                hidden: crate::graph::is_hidden_in_snapshot(raw.id, &by_id, mask_untrusted)
                    || raw.attr("aria-hidden") == Some("true") || raw.opacity <= 0.0
                    || (mask_untrusted && raw.is_visually_hidden()),
            });
        }
        tree
    }

    fn render(&self, id: u64, depth: usize, root: Option<(&str, Option<&str>)>) -> String {
        let Some(node) = self.nodes.get(&id) else { return String::new() };
        if node.hidden || depth > 512 {
            return String::new();
        }
        let (role, name) = root.unwrap_or((&node.role, node.name.as_deref()));
        let generic = matches!(role, "generic" | "none" | "presentation");
        let child_depth = if generic { depth } else { depth + 1 };
        let children: String = self.children.get(&id).into_iter().flatten()
            .map(|child| self.render(*child, child_depth, None)).collect();
        let indent = "  ".repeat(depth);
        if generic {
            if children.is_empty() && !node.text.trim().is_empty()
                && !self.children.contains_key(&id)
            {
                return format!("{indent}- text: {}\n", yaml_string(&node.text));
            }
            return children;
        }
        let mut label = role.to_string();
        if let Some(name) = name.filter(|name| !name.is_empty()) {
            label.push(' ');
            label.push_str(&yaml_string(name));
        }
        label.push_str(&node.attributes);
        // Keep labels with YAML-significant characters valid as single scalars.
        if label.contains(": ") || label.contains(" #") || label.ends_with(':') {
            label = yaml_string(&label);
        }
        if !children.is_empty() {
            format!("{indent}- {label}:\n{children}")
        } else if let Some(value) = &node.value {
            format!("{indent}- {label}: {}\n", yaml_string(value))
        } else if name.is_none() && !node.text.trim().is_empty() && !self.children.contains_key(&id) {
            format!("{indent}- {label}: {}\n", yaml_string(&node.text))
        } else {
            format!("{indent}- {label}\n")
        }
    }
}

/// Render a deterministic, hierarchical YAML ARIA snapshot for a region.
pub fn render_aria_snapshot_yaml(graph: &SemanticGraph, region: RegionId) -> Option<String> {
    let entry = graph.region_entry(region)?;
    let fallback_role = match entry.summary.kind {
        RegionKind::Nav => "navigation",
        RegionKind::Aside => "complementary",
        RegionKind::Header => "banner",
        RegionKind::Footer => "contentinfo",
        RegionKind::Section => "region",
        RegionKind::Main => "main",
        RegionKind::Form => "form",
        RegionKind::Dialog => "dialog",
        RegionKind::Table => "table",
        RegionKind::List => "list",
        RegionKind::Toolbar => "toolbar",
    };
    let Some(root) = graph.aria_tree.nodes.get(&entry.raw_node_id) else {
        return Some(format!("- {fallback_role}\n"));
    };
    let fallback = matches!(root.role.as_str(), "generic" | "none" | "presentation")
        .then_some((fallback_role, entry.summary.label.as_deref()));
    Some(graph.aria_tree.render(entry.raw_node_id, 0, fallback))
}

pub(crate) fn heading_level(node: &RawNode) -> Option<u8> {
    node.aria_level
        .or_else(|| node.attr("aria-level").and_then(|value| value.parse().ok()))
        .or_else(|| {
            let level = node.tag.strip_prefix('h')?.parse::<u8>().ok()?;
            (1..=6).contains(&level).then_some(level)
        })
        .or_else(|| (node.role == "heading").then_some(2))
}

fn aria_attributes(node: &RawNode) -> String {
    let mut out = String::new();
    if let Some(level) = heading_level(node) {
        out.push_str(&format!(" [level={level}]"));
    }
    if node.attr("aria-checked") == Some("mixed")
        || (node.states.contains(&NodeState::Mixed) && node.attr("aria-pressed") != Some("mixed"))
    {
        out.push_str(" [checked=mixed]");
    } else if node.states.contains(&NodeState::Checked) {
        out.push_str(" [checked]");
    }
    if node.states.contains(&NodeState::Disabled) {
        out.push_str(" [disabled]");
    }
    if node.states.contains(&NodeState::Expanded) {
        out.push_str(" [expanded]");
    } else if node.attr("aria-expanded") == Some("false") {
        out.push_str(" [expanded=false]");
    }
    if node.attr("aria-pressed") == Some("mixed") {
        out.push_str(" [pressed=mixed]");
    } else if node.states.contains(&NodeState::Pressed) {
        out.push_str(" [pressed]");
    } else if node.attr("aria-pressed") == Some("false") {
        out.push_str(" [pressed=false]");
    }
    if node.states.contains(&NodeState::Selected) {
        out.push_str(" [selected]");
    }
    out
}

fn yaml_string(text: &str) -> String {
    serde_json::to_string(text).expect("strings always serialize")
}

/// Compare an approved ARIA snapshot baseline against the current rendered snapshot (`+`/`-` diff).
pub fn diff_aria_snapshots(baseline: &str, current: &str) -> AriaSnapshotDiff {
    let matched = match (parse_aria_yaml(baseline), parse_aria_yaml(current)) {
        (Some(expected), Some(actual)) => subtree_matches(&expected, &actual),
        _ => false,
    };
    let diff_lines = if matched {
        Vec::new()
    } else {
        baseline.lines().map(|line| format!("- {line}"))
            .chain(current.lines().map(|line| format!("+ {line}"))).collect()
    };
    AriaSnapshotDiff { matched, diff_lines }
}

/// The ARIA YAML format is a sequence of role/name scalars or mappings whose
/// values are nested sequences or text. Parse the hierarchy before matching.
struct AriaPattern<'a> {
    label: &'a str,
    children: Vec<AriaPattern<'a>>,
}

fn parse_aria_yaml(input: &str) -> Option<Vec<AriaPattern<'_>>> {
    let lines: Vec<_> = input.lines().filter(|line| {
        !line.trim().is_empty() && !line.trim_start().starts_with('#')
    }).map(|line| {
        let trimmed = line.trim_start_matches(' ');
        Some((line.len() - trimmed.len(), trimmed.strip_prefix("- ")?.trim_end()))
    }).collect::<Option<_>>()?;
    fn sequence<'a>(lines: &[(usize, &'a str)], index: &mut usize, depth: usize) -> Option<Vec<AriaPattern<'a>>> {
        if depth > 512 { return None; }
        let mut nodes = Vec::new();
        let indent = lines.get(*index)?.0;
        while let Some(&(spaces, label)) = lines.get(*index) {
            if spaces < indent { break; }
            if spaces != indent || label.is_empty() { return None; }
            *index += 1;
            let children = if lines.get(*index).is_some_and(|(next, _)| *next > indent) {
                if !label.ends_with(':') { return None; }
                sequence(lines, index, depth + 1)?
            } else {
                Vec::new()
            };
            nodes.push(AriaPattern { label: label.strip_suffix(':').unwrap_or(label), children });
        }
        Some(nodes)
    }
    if lines.is_empty() { return Some(Vec::new()); }
    let mut index = 0;
    let tree = sequence(&lines, &mut index, 0)?;
    (index == lines.len()).then_some(tree)
}

fn subtree_matches(expected: &[AriaPattern<'_>], actual: &[AriaPattern<'_>]) -> bool {
    let mut candidates = actual.iter();
    expected.iter().all(|node| candidates.any(|candidate| {
        aria_line_matches(node.label, candidate.label)
            && subtree_matches(&node.children, &candidate.children)
    }))
}

// Slash-delimited names and text can match dynamic values while indentation, roles,
// and state attributes remain part of the comparison.
fn aria_line_matches(baseline: &str, current: &str) -> bool {
    if baseline == current {
        return true;
    }
    // A role-only pattern leaves the accessible name and state unconstrained.
    if baseline.chars().all(|ch| ch.is_ascii_alphabetic() || ch == '-')
        && current.strip_prefix(baseline).is_some_and(|tail| tail.starts_with([' ', ':']))
    {
        return true;
    }
    let mut quoted = false;
    let mut escaped = false;
    let mut start = None;
    for (idx, ch) in baseline.char_indices() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            quoted = !quoted;
        } else if ch == '/' && !quoted {
            start = Some(idx);
            break;
        }
    }
    let Some(start) = start else { return false };
    let Some(end) = baseline[start + 1..].rfind('/').map(|idx| start + 1 + idx) else {
        return false;
    };
    let flags_end = baseline[end + 1..].find(|ch: char| !ch.is_ascii_alphabetic())
        .map_or(baseline.len(), |idx| end + 1 + idx);
    let Some(actual) = current.strip_prefix(&baseline[..start])
        .and_then(|text| text.strip_suffix(&baseline[flags_end..])) else {
        return false;
    };
    let decoded = serde_json::from_str::<String>(actual).unwrap_or_else(|_| actual.to_string());
    TextMatcher::regex(&baseline[start..flags_end])
        .is_ok_and(|matcher| matcher.matches(&decoded))
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchemaExtractionReport {
    pub data: Value,
    pub missing_fields: Vec<String>,
    pub matched_fields: Vec<String>,
    pub valid: bool,
    pub violations: Vec<String>,
}

/// Deterministically extract structured data matching a JSON Schema from a region (zero LLM calls).
pub fn extract_with_schema(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    region: RegionId,
    schema_json: &str,
) -> Result<SchemaExtractionReport, String> {
    let schema: Value =
        serde_json::from_str(schema_json).map_err(|e| format!("invalid JSON schema: {e}"))?;
    let entry = graph
        .region_entry(region)
        .ok_or_else(|| format!("region {region} not found"))?;
    let subtree = collect_subtree_nodes(snapshot, entry.raw_node_id);

    let props = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| "JSON schema must contain a `properties` object".to_string())?;
    let required: HashSet<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    let kv_pairs = build_key_value_index(&subtree);
    let list_items = collect_list_items(&subtree);
    let first_heading = subtree
        .iter()
        .find(|n| matches!(n.tag.as_str(), "h1" | "h2" | "h3"))
        .map(|n| n.text.trim().to_string())
        .filter(|s| !s.is_empty());

    let mut data = Map::new();
    let mut matched_fields = Vec::new();
    let mut missing_fields = Vec::new();

    for (field, prop_schema) in props {
        let field_type = prop_schema
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or("string");
        let extracted = extract_single_field(
            field,
            field_type,
            &subtree,
            &kv_pairs,
            &list_items,
            first_heading.as_deref(),
        );
        match extracted {
            Some(val) => {
                data.insert(field.clone(), val);
                matched_fields.push(field.clone());
            }
            None => {
                if required.contains(field.as_str()) || !matched_fields.contains(field) {
                    missing_fields.push(field.clone());
                }
            }
        }
    }

    let data = Value::Object(data);
    let mut violations = Vec::new();
    validate_schema(&schema, &data, "$", &mut violations);
    Ok(SchemaExtractionReport {
        data,
        missing_fields,
        matched_fields,
        valid: violations.is_empty(),
        violations,
    })
}

fn validate_schema(schema: &Value, data: &Value, path: &str, violations: &mut Vec<String>) {
    let matches_type = |kind: &str| match kind {
        "object" => data.is_object(),
        "array" => data.is_array(),
        "string" => data.is_string(),
        "number" => data.is_number(),
        "integer" => data.as_f64().is_some_and(|n| n.fract() == 0.0),
        "boolean" => data.is_boolean(),
        "null" => data.is_null(),
        _ => false,
    };
    if let Some(kind) = schema.get("type") {
        let valid = kind.as_str().is_some_and(matches_type)
            || kind.as_array().is_some_and(|types| types.iter().filter_map(Value::as_str).any(matches_type));
        if !valid {
            violations.push(format!("{path}: expected type {kind}"));
            return;
        }
    }
    if schema.get("enum").and_then(Value::as_array).is_some_and(|choices| !choices.contains(data)) {
        violations.push(format!("{path}: value is outside enum"));
    }
    if let Some(number) = data.as_f64() {
        for (key, violated) in [
            ("minimum", schema.get("minimum").and_then(Value::as_f64).is_some_and(|min| number < min)),
            ("maximum", schema.get("maximum").and_then(Value::as_f64).is_some_and(|max| number > max)),
            ("exclusiveMinimum", schema.get("exclusiveMinimum").and_then(Value::as_f64).is_some_and(|min| number <= min)),
            ("exclusiveMaximum", schema.get("exclusiveMaximum").and_then(Value::as_f64).is_some_and(|max| number >= max)),
        ] {
            if violated { violations.push(format!("{path}: violates {key}")); }
        }
    }
    for (size, minimum, maximum) in [
        (data.as_str().map(|s| s.chars().count()), "minLength", "maxLength"),
        (data.as_array().map(Vec::len), "minItems", "maxItems"),
        (data.as_object().map(Map::len), "minProperties", "maxProperties"),
    ] {
        if let Some(size) = size {
            if schema.get(minimum).and_then(Value::as_u64).is_some_and(|min| (size as u64) < min) {
                violations.push(format!("{path}: violates {minimum}"));
            }
            if schema.get(maximum).and_then(Value::as_u64).is_some_and(|max| (size as u64) > max) {
                violations.push(format!("{path}: violates {maximum}"));
            }
        }
    }
    if let Some(object) = data.as_object() {
        if let Some(required) = schema.get("required").and_then(Value::as_array) {
            for key in required.iter().filter_map(Value::as_str) {
                if !object.contains_key(key) {
                    violations.push(format!("{path}.{key}: required property is missing"));
                }
            }
        }
        if let Some(properties) = schema.get("properties").and_then(Value::as_object) {
            for (key, property) in properties {
                if let Some(value) = object.get(key) {
                    validate_schema(property, value, &format!("{path}.{key}"), violations);
                }
            }
        }
    }
    if let Some(items) = data.as_array() && let Some(item_schema) = schema.get("items") {
        for (idx, item) in items.iter().enumerate() {
            validate_schema(item_schema, item, &format!("{path}[{idx}]"), violations);
        }
    }
}

fn collect_subtree_nodes<'a>(snapshot: &'a PageSnapshot, root_id: u64) -> Vec<&'a RawNode> {
    let mut children: HashMap<u64, Vec<u64>> = HashMap::new();
    let mut by_id: HashMap<u64, &'a RawNode> = HashMap::new();
    for n in &snapshot.nodes {
        by_id.insert(n.id, n);
        if let Some(p) = n.parent_id {
            children.entry(p).or_default().push(n.id);
        }
    }
    let mut out = Vec::new();
    let mut stack = vec![root_id];
    while let Some(id) = stack.pop() {
        if let Some(&n) = by_id.get(&id) {
            out.push(n);
        }
        if let Some(cs) = children.get(&id) {
            for &c in cs.iter().rev() {
                stack.push(c);
            }
        }
    }
    out
}

fn build_key_value_index(nodes: &[&RawNode]) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut pending_dt: Option<String> = None;

    for n in nodes {
        // Explicit data-field / itemprop / id / name attributes
        for attr in ["data-field", "itemprop", "name", "id"] {
            if let Some(k) = n.attr(attr) {
                let val = n
                    .value
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(n.text.trim());
                if !val.is_empty() {
                    pairs.push((normalize_key(k), val.to_string()));
                }
            }
        }
        // <dt>Key</dt><dd>Value</dd>
        if n.tag == "dt" {
            pending_dt = Some(normalize_key(&n.text));
        } else if n.tag == "dd"
            && let Some(k) = pending_dt.take()
        {
            let v = n.text.trim();
            if !v.is_empty() {
                pairs.push((k, v.to_string()));
            }
        }
        // Inline "Label: Value" leaf text
        if let Some((lhs, rhs)) = n.text.trim().split_once(':') {
            let k = normalize_key(lhs);
            let v = rhs.trim();
            if !k.is_empty() && k.len() <= 32 && !v.is_empty() && v.len() <= 240 {
                pairs.push((k, v.to_string()));
            }
        }
    }
    pairs
}

fn collect_list_items(nodes: &[&RawNode]) -> Vec<String> {
    nodes
        .iter()
        .filter(|n| n.tag == "li" || n.tag == "tr")
        .map(|n| n.text.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .collect()
}

fn extract_single_field(
    field: &str,
    field_type: &str,
    nodes: &[&RawNode],
    kv_pairs: &[(String, String)],
    list_items: &[String],
    first_heading: Option<&str>,
) -> Option<Value> {
    let norm = normalize_key(field);

    if field_type == "array" {
        if !list_items.is_empty() {
            return Some(Value::Array(
                list_items.iter().cloned().map(Value::String).collect(),
            ));
        }
        return None;
    }

    if field_type == "boolean" {
        if let Some(cb) = nodes.iter().find(|n| {
            (n.role == "checkbox" || n.attr("type") == Some("checkbox"))
                && (n.name.as_deref().is_some_and(|nm| normalize_key(nm).contains(&norm))
                    || n.attr("name").is_some_and(|nm| normalize_key(nm) == norm))
        }) {
            return Some(Value::Bool(cb.states.contains(&NodeState::Checked)));
        }
        if let Some((_, raw)) = find_kv(kv_pairs, &norm) {
            let low = raw.to_ascii_lowercase();
            if matches!(low.as_str(), "true" | "yes" | "1" | "in stock" | "active") {
                return Some(Value::Bool(true));
            }
            if matches!(low.as_str(), "false" | "no" | "0" | "out of stock" | "inactive") {
                return Some(Value::Bool(false));
            }
        }
        return None;
    }

    // Look up candidate string via key-value index, then semantic name/heading/link heuristics.
    let candidate = find_kv(kv_pairs, &norm)
        .map(|(_, v)| v.clone())
        .or_else(|| {
            if matches!(norm.as_str(), "title" | "name" | "heading") {
                first_heading.map(ToString::to_string)
            } else if matches!(norm.as_str(), "url" | "href" | "link") {
                nodes
                    .iter()
                    .find_map(|n| n.attr("href").map(ToString::to_string))
            } else {
                nodes.iter().find_map(|n| {
                    let cls = n.attr("class").unwrap_or("");
                    if normalize_key(cls).contains(&norm) && !n.text.trim().is_empty() {
                        Some(n.text.trim().to_string())
                    } else {
                        None
                    }
                })
            }
        })?;

    match field_type {
        "number" => extract_f64(&candidate).and_then(serde_json::Number::from_f64).map(Value::Number),
        "integer" => extract_f64(&candidate).and_then(|f| {
            if f.fract() == 0.0 && f >= i64::MIN as f64 && f < i64::MAX as f64 {
                Some(Value::from(f as i64))
            } else {
                serde_json::Number::from_f64(f).map(Value::Number)
            }
        }),
        "object" | "null" => serde_json::from_str(&candidate).ok(),
        _ => Some(Value::String(candidate)),
    }
}

fn find_kv<'a>(pairs: &'a [(String, String)], norm_key: &str) -> Option<&'a (String, String)> {
    pairs
        .iter()
        .find(|(k, _)| k == norm_key)
        .or_else(|| pairs.iter().find(|(k, _)| k.contains(norm_key) || norm_key.contains(k.as_str())))
}

fn extract_f64(raw: &str) -> Option<f64> {
    let mut buf = String::new();
    let mut started = false;
    for ch in raw.chars() {
        if ch.is_ascii_digit() || (ch == '-' && !started) || (ch == '.' && started) {
            buf.push(ch);
            started = true;
        } else if ch == ',' && started {
            continue;
        } else if started {
            break;
        }
    }
    buf.parse::<f64>().ok()
}

fn normalize_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}
