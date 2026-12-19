//! Deterministic ARIA YAML snapshot rendering/diffing and zero-LLM JSON Schema extraction.

use crate::graph::SemanticGraph;
use farsite_proto::{NodeState, PageSnapshot, RawNode, RegionId};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AriaSnapshotDiff {
    pub matched: bool,
    pub diff_lines: Vec<String>,
}

/// Render a deterministic, compact YAML-style ARIA snapshot for a region.
pub fn render_aria_snapshot_yaml(graph: &SemanticGraph, region: RegionId) -> Option<String> {
    let entry = graph.region_entry(region)?;
    let mut out = String::new();
    let kind = format!("{:?}", entry.summary.kind).to_ascii_lowercase();
    if let Some(ref lbl) = entry.summary.label {
        out.push_str(&format!("- {kind} \"{}\":\n", escape_yaml(lbl)));
    } else {
        out.push_str(&format!("- {kind}:\n"));
    }
    for node in &entry.nodes {
        let mut line = format!("  - {}", node.role);
        if let Some(ref name) = node.name {
            line.push_str(&format!(" \"{}\"", escape_yaml(name)));
        }
        if let Some(ref val) = node.value {
            line.push_str(&format!(" [value=\"{}\"]", escape_yaml(val)));
        }
        if !node.states.is_empty() {
            let st: Vec<String> = node
                .states
                .iter()
                .map(|s| format!("{s:?}").to_ascii_lowercase())
                .collect();
            line.push_str(&format!(" [{}]", st.join(",")));
        }
        line.push('\n');
        out.push_str(&line);
    }
    Some(out)
}

/// Compare an approved ARIA snapshot baseline against the current rendered snapshot (`+`/`-` diff).
pub fn diff_aria_snapshots(baseline: &str, current: &str) -> AriaSnapshotDiff {
    let base_lines: Vec<&str> = baseline.lines().collect();
    let cur_lines: Vec<&str> = current.lines().collect();
    if base_lines == cur_lines {
        return AriaSnapshotDiff {
            matched: true,
            diff_lines: Vec::new(),
        };
    }
    let mut diff_lines = Vec::new();
    let max_len = base_lines.len().max(cur_lines.len());
    for i in 0..max_len {
        match (base_lines.get(i), cur_lines.get(i)) {
            (Some(b), Some(c)) if b == c => {}
            (Some(b), Some(c)) => {
                diff_lines.push(format!("- {b}"));
                diff_lines.push(format!("+ {c}"));
            }
            (Some(b), None) => diff_lines.push(format!("- {b}")),
            (None, Some(c)) => diff_lines.push(format!("+ {c}")),
            (None, None) => {}
        }
    }
    AriaSnapshotDiff {
        matched: false,
        diff_lines,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SchemaExtractionReport {
    pub data: Value,
    pub missing_fields: Vec<String>,
    pub matched_fields: Vec<String>,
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

    Ok(SchemaExtractionReport {
        data: Value::Object(data),
        missing_fields,
        matched_fields,
    })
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
        "integer" => extract_f64(&candidate).map(|f| Value::Number((f.round() as i64).into())),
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

fn escape_yaml(s: &str) -> String {
    s.replace('"', "\\\"")
}
