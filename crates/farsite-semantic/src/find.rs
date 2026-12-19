//! *Prune4Web*-style programmatic DOM pruning (`farsite find`).
//! Scores interactive candidates deterministically in Rust and returns only the top-N snapshot refs.

use crate::graph::SemanticGraph;
use farsite_proto::{FindHit, FindQuery, NodeState, PageSnapshot, RawNode, Rect, SnapshotRef};
use std::collections::HashMap;

/// Score interactive nodes against `query` and return the top `query.limit` hits sorted descending.
pub fn find_targets(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    query: &FindQuery,
) -> Vec<FindHit> {
    let raw_by_id: HashMap<u64, &RawNode> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
    let q_lower = query.query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = q_lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| !t.is_empty())
        .collect();
    let role_filter = query.role.as_deref().map(str::to_ascii_lowercase);
    let label_filter = query.label.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let placeholder_filter = query
        .placeholder
        .as_deref()
        .map(|s| s.trim().to_ascii_lowercase());
    let testid_filter = query.testid.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let alt_filter = query.alt.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let title_filter = query.title.as_deref().map(|s| s.trim().to_ascii_lowercase());
    let has_locator_filter = label_filter.is_some()
        || placeholder_filter.is_some()
        || testid_filter.is_some()
        || alt_filter.is_some()
        || title_filter.is_some();
    let has_spatial_filter = query.above.is_some()
        || query.below.is_some()
        || query.left_of.is_some()
        || query.right_of.is_some()
        || query.near.is_some();
    let anchor_rect = |r: Option<SnapshotRef>| -> Option<(u64, Rect)> {
        let sr = r.filter(|r| r.matches_snapshot(snapshot))?;
        raw_by_id
            .get(&sr.node_id)
            .and_then(|n| n.rect.map(|rect| (sr.node_id, rect)))
    };
    let above_anchor = anchor_rect(query.above);
    let below_anchor = anchor_rect(query.below);
    let left_anchor = anchor_rect(query.left_of);
    let right_anchor = anchor_rect(query.right_of);
    let near_anchor = anchor_rect(query.near);
    let near_px = query.near_px.unwrap_or(120) as f32;
    let limit = if query.limit == 0 { 8 } else { query.limit };

    let mut hits: Vec<FindHit> = Vec::new();

    for entry in graph.regions() {
        if let Some(target_region) = query.region
            && entry.summary.id != target_region
        {
            continue;
        }
        let region_label = entry
            .summary
            .label
            .as_deref()
            .unwrap_or("")
            .to_ascii_lowercase();

        for node in &entry.nodes {
            if !node.r#ref.matches_snapshot(snapshot) {
                continue;
            }
            if let Some(ref rf) = role_filter
                && !node.role.eq_ignore_ascii_case(rf)
            {
                continue;
            }

            let raw = raw_by_id.get(&node.r#ref.node_id).copied();
            if let Some(frame_id) = query.frame_id
                && raw.is_none_or(|n| n.frame_id != frame_id)
            {
                continue;
            }
            let name_lower = node.name.as_deref().unwrap_or("").to_ascii_lowercase();
            let val_lower = node.value.as_deref().unwrap_or("").to_ascii_lowercase();
            let role_lower = node.role.to_ascii_lowercase();
            let attr_blob = raw.map(searchable_attrs).unwrap_or_default();

            if let Some(ref lf) = label_filter {
                let aria_lbl = raw
                    .and_then(|r| r.attr("aria-label"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !name_lower.contains(lf) && !aria_lbl.contains(lf) {
                    continue;
                }
            }
            if let Some(ref pf) = placeholder_filter {
                let ph = raw
                    .and_then(|r| r.attr("placeholder"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !ph.contains(pf) {
                    continue;
                }
            }
            if let Some(ref tf) = testid_filter {
                let tid = raw
                    .and_then(|r| r.attr("data-testid").or_else(|| r.attr("data-test-id")))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if tid != *tf {
                    continue;
                }
            }
            if let Some(ref af) = alt_filter {
                let alt = raw
                    .and_then(|r| r.attr("alt"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !alt.contains(af) {
                    continue;
                }
            }
            if let Some(ref tif) = title_filter {
                let ti = raw
                    .and_then(|r| r.attr("title"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !ti.contains(tif) {
                    continue;
                }
            }

            let mut spatial_bonus = 0.0_f32;
            let mut spatial_reasons: Vec<&'static str> = Vec::new();
            if has_spatial_filter {
                let Some(cand_raw) = raw else {
                    continue;
                };
                let Some(c) = cand_raw.rect else {
                    continue;
                };
                if let Some((aid, a)) = above_anchor {
                    if cand_raw.id == aid || !is_above(c, a) {
                        continue;
                    }
                    let dist = rect_edge_distance(c, a);
                    spatial_bonus += 10.0 + (200.0 / (20.0 + dist));
                    spatial_reasons.push("above");
                }
                if let Some((aid, a)) = below_anchor {
                    if cand_raw.id == aid || !is_below(c, a) {
                        continue;
                    }
                    let dist = rect_edge_distance(c, a);
                    spatial_bonus += 10.0 + (200.0 / (20.0 + dist));
                    spatial_reasons.push("below");
                }
                if let Some((aid, a)) = left_anchor {
                    if cand_raw.id == aid || !is_left_of(c, a) {
                        continue;
                    }
                    let dist = rect_edge_distance(c, a);
                    spatial_bonus += 10.0 + (200.0 / (20.0 + dist));
                    spatial_reasons.push("left-of");
                }
                if let Some((aid, a)) = right_anchor {
                    if cand_raw.id == aid || !is_right_of(c, a) {
                        continue;
                    }
                    let dist = rect_edge_distance(c, a);
                    spatial_bonus += 10.0 + (200.0 / (20.0 + dist));
                    spatial_reasons.push("right-of");
                }
                if let Some((aid, a)) = near_anchor {
                    let dist = rect_edge_distance(c, a);
                    if cand_raw.id == aid || dist > near_px {
                        continue;
                    }
                    spatial_bonus += 10.0 + (200.0 / (20.0 + dist));
                    spatial_reasons.push("near");
                }
                // If an anchor ref was requested but not present in the snapshot, fail closed.
                if (query.above.is_some() && above_anchor.is_none())
                    || (query.below.is_some() && below_anchor.is_none())
                    || (query.left_of.is_some() && left_anchor.is_none())
                    || (query.right_of.is_some() && right_anchor.is_none())
                    || (query.near.is_some() && near_anchor.is_none())
                {
                    continue;
                }
            }

            let mut score = 0.0_f32;
            let mut reasons: Vec<String> = Vec::new();
            if has_locator_filter {
                score += 10.0;
                reasons.push("semantic locator".to_string());
            }
            if spatial_bonus > 0.0 {
                score += spatial_bonus;
                for sr in spatial_reasons {
                    reasons.push(sr.to_string());
                }
            }

            if q_lower.is_empty() {
                score += 1.0;
                reasons.push("interactive".to_string());
            } else {
                if !name_lower.is_empty() && name_lower == q_lower {
                    score += 12.0;
                    reasons.push("exact name".to_string());
                } else if !name_lower.is_empty() && name_lower.contains(&q_lower) {
                    score += 7.0;
                    reasons.push("name substring".to_string());
                }

                if role_lower == q_lower {
                    score += 4.0;
                    reasons.push("role match".to_string());
                }

                let mut matched_tokens = 0usize;
                for tok in &tokens {
                    if name_lower.contains(tok) {
                        score += 3.0;
                        matched_tokens += 1;
                    } else if attr_blob.contains(tok) {
                        score += 2.0;
                        matched_tokens += 1;
                    } else if val_lower.contains(tok) {
                        score += 1.5;
                        matched_tokens += 1;
                    } else if role_lower.contains(tok) {
                        score += 1.0;
                        matched_tokens += 1;
                    } else if region_label.contains(tok) {
                        score += 0.75;
                        matched_tokens += 1;
                    }
                }
                if !tokens.is_empty() && matched_tokens == tokens.len() {
                    score += 3.0;
                    reasons.push("all tokens".to_string());
                } else if matched_tokens > 0 && reasons.is_empty() {
                    reasons.push(format!("{matched_tokens}/{} tokens", tokens.len()));
                }
            }

            if score <= 0.0 {
                continue;
            }

            // Actionability bonuses / penalties
            if node.occluded_by.is_none() {
                score += 1.0;
            } else {
                score -= 2.0;
                reasons.push("occluded".to_string());
            }
            if node.states.contains(&NodeState::Disabled) {
                score -= 3.0;
                reasons.push("disabled".to_string());
            }
            if entry.is_active_modal {
                score += 2.5;
                reasons.push("active modal".to_string());
            }

            if score > 0.0 {
                hits.push(FindHit {
                    r#ref: node.r#ref,
                    role: node.role.clone(),
                    name: node.name.clone(),
                    region_id: node.region_id,
                    score: (score * 100.0).round() / 100.0,
                    reason: if reasons.is_empty() {
                        "match".to_string()
                    } else {
                        reasons.join(", ")
                    },
                });
            }
        }
    }

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.r#ref.node_id.cmp(&b.r#ref.node_id))
    });
    hits.truncate(limit);
    hits
}

fn searchable_attrs(raw: &RawNode) -> String {
    let mut buf = String::new();
    for (k, v) in &raw.attrs {
        if matches!(
            k.to_ascii_lowercase().as_str(),
            "id" | "name" | "placeholder" | "aria-label" | "title" | "href" | "type" | "data-testid"
        ) {
            buf.push_str(&v.to_ascii_lowercase());
            buf.push(' ');
        }
    }
    buf
}

fn center(r: Rect) -> (f32, f32) {
    (r.x + r.width * 0.5, r.y + r.height * 0.5)
}

fn is_above(cand: Rect, anchor: Rect) -> bool {
    let (_, cy) = center(cand);
    let (_, ay) = center(anchor);
    (cand.y + cand.height <= anchor.y + 4.0) || cy < ay - 2.0
}

fn is_below(cand: Rect, anchor: Rect) -> bool {
    let (_, cy) = center(cand);
    let (_, ay) = center(anchor);
    (cand.y >= anchor.y + anchor.height - 4.0) || cy > ay + 2.0
}

fn is_left_of(cand: Rect, anchor: Rect) -> bool {
    let (cx, _) = center(cand);
    let (ax, _) = center(anchor);
    (cand.x + cand.width <= anchor.x + 4.0) || cx < ax - 2.0
}

fn is_right_of(cand: Rect, anchor: Rect) -> bool {
    let (cx, _) = center(cand);
    let (ax, _) = center(anchor);
    (cand.x >= anchor.x + anchor.width - 4.0) || cx > ax + 2.0
}

fn rect_edge_distance(a: Rect, b: Rect) -> f32 {
    let dx = if a.x + a.width < b.x {
        b.x - (a.x + a.width)
    } else if b.x + b.width < a.x {
        a.x - (b.x + b.width)
    } else {
        0.0
    };
    let dy = if a.y + a.height < b.y {
        b.y - (a.y + a.height)
    } else if b.y + b.height < a.y {
        a.y - (b.y + b.height)
    } else {
        0.0
    };
    (dx * dx + dy * dy).sqrt()
}
