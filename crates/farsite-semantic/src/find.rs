//! *Prune4Web*-style programmatic DOM pruning (`farsite find`).
//! Scores locator candidates deterministically in Rust and returns the top-N snapshot refs.

use crate::{SemanticGraph, TextMatcher, MASKED_PLACEHOLDER};
use crate::graph::is_interactive;
use farsite_proto::{ActionDiagnostic, DiagnosticCode, FindHit, FindQuery, NodeState, PageSnapshot, RawNode, Rect, SemanticNode, SnapshotRef};
use std::collections::HashMap;

/// Score locator nodes against `query` and return the top `query.limit` hits sorted descending.
pub fn find_targets(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    query: &FindQuery,
) -> Vec<FindHit> {
    find_targets_strict(snapshot, graph, query).unwrap_or_default()
}

/// Resolve composable filters before applying the result limit.
#[allow(clippy::result_large_err)]
pub fn find_targets_strict(
    snapshot: &PageSnapshot,
    graph: &SemanticGraph,
    query: &FindQuery,
) -> Result<Vec<FindHit>, ActionDiagnostic> {
    let has_text = compile_filter(query.has_text.as_deref())?;
    let has_not_text = compile_filter(query.has_not_text.as_deref())?;
    let include_non_interactive = query.include_non_interactive
        || query.testid.is_some() || query.role.is_some() || query.has_text.is_some()
        || query.has_not_text.is_some() || query.level.is_some()
        || query.label.is_some() || query.alt.is_some() || query.title.is_some()
        || query.placeholder.is_some();
    let composable = include_non_interactive || query.strict || query.nth.is_some()
        || query.exact || query.visible_only.is_some() || query.checked.is_some()
        || query.pressed.is_some() || query.expanded.is_some() || query.disabled.is_some();
    // The presentation graph can collapse repeated controls. Locators and counts
    // must see each real element independently.
    let mut expanded: HashMap<_, Vec<SemanticNode>> = HashMap::new();
    for node in graph.locator_nodes(snapshot, include_non_interactive,
        !query.query.trim().is_empty(), query.visible_only)
    {
        expanded.entry(node.region_id).or_default().push(node);
    }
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

        let nodes = expanded.get(&entry.summary.id).map_or(&[][..], Vec::as_slice);
        for node in nodes {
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
            let Some(raw_node) = raw else { continue };
            let node_name = node.name.as_deref().unwrap_or("");
            let text = if node_name == MASKED_PLACEHOLDER {
                MASKED_PLACEHOLDER
            } else {
                &raw_node.text
            };
            if has_text.as_ref().is_some_and(|matcher| !matcher.contains(text, false))
                || has_not_text.as_ref().is_some_and(|matcher| matcher.contains(text, false))
                || query.level.is_some_and(|level| crate::schema::heading_level(raw_node) != Some(level))
                || !state_matches(raw_node, query.checked, NodeState::Checked)
                || !state_matches(raw_node, query.pressed, NodeState::Pressed)
                || !state_matches(raw_node, query.expanded, NodeState::Expanded)
                || !state_matches(raw_node, query.disabled, NodeState::Disabled)
            {
                continue;
            }
            let name_lower = node_name.to_ascii_lowercase();
            let val_lower = node.value.as_deref().unwrap_or("").to_ascii_lowercase();
            let role_lower = node.role.to_ascii_lowercase();
            let attr_blob = raw.map(searchable_attrs).unwrap_or_default();
            let implicit_content = !include_non_interactive && !is_interactive(raw_node, &node.role);
            // A plain query can find meaningful non-interactive content, but
            // matching the encompassing region's label would count unrelated descendants.
            let content_text = if implicit_content && (matches!(node.role.as_str(), "heading" | "paragraph" | "status" | "alert" | "math")
                || raw_node.attr("data-testid").is_some() || raw_node.attr("data-test-id").is_some())
            {
                text.to_ascii_lowercase()
            } else {
                String::new()
            };
            let content_match = !q_lower.is_empty()
                && (name_lower.contains(&q_lower) || role_lower == q_lower
                    || attr_blob.contains(&q_lower) || content_text.contains(&q_lower));
            if implicit_content && !content_match {
                continue;
            }
            if composable && !q_lower.is_empty() {
                let matches = |actual: &str| {
                    if query.exact {
                        actual.trim() == query.query.trim()
                    } else {
                        actual.to_ascii_lowercase().contains(&q_lower)
                    }
                };
                let matches_content = implicit_content && !query.exact && content_match;
                if !matches(node_name) && !matches(text) && !matches_content {
                    continue;
                }
            }

            if let Some(ref lf) = label_filter {
                let aria_lbl = raw
                    .and_then(|r| r.attr("aria-label"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let matches = if query.exact {
                    let expected = query.label.as_deref().unwrap_or("").trim();
                    node_name.trim() == expected || raw_node.attr("aria-label") == Some(expected)
                } else {
                    name_lower.contains(lf) || aria_lbl.contains(lf)
                };
                if !matches {
                    continue;
                }
            }
            if let Some(ref pf) = placeholder_filter {
                let ph = raw
                    .and_then(|r| r.attr("placeholder"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let matches = if query.exact {
                    raw_node.attr("placeholder") == query.placeholder.as_deref().map(str::trim)
                } else {
                    ph.contains(pf)
                };
                if !matches {
                    continue;
                }
            }
            if let Some(ref tf) = testid_filter {
                let matches = raw_node.attr("data-testid").or_else(|| raw_node.attr("data-test-id"))
                    .is_some_and(|tid| {
                        if query.exact {
                            Some(tid) == query.testid.as_deref().map(str::trim)
                        } else {
                            tid.eq_ignore_ascii_case(tf)
                        }
                    });
                if !matches {
                    continue;
                }
            }
            if let Some(ref af) = alt_filter {
                let alt = raw
                    .and_then(|r| r.attr("alt"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let matches = if query.exact {
                    raw_node.attr("alt") == query.alt.as_deref().map(str::trim)
                } else {
                    alt.contains(af)
                };
                if !matches {
                    continue;
                }
            }
            if let Some(ref tif) = title_filter {
                let ti = raw
                    .and_then(|r| r.attr("title"))
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let matches = if query.exact {
                    raw_node.attr("title") == query.title.as_deref().map(str::trim)
                } else {
                    ti.contains(tif)
                };
                if !matches {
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

            let mut score = if composable || implicit_content { 4.0_f32 } else { 0.0_f32 };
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
                reasons.push(if include_non_interactive { "locator" } else { "interactive" }.to_string());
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

                if implicit_content && content_text.contains(&q_lower) {
                    score += 5.0;
                    reasons.push("text match".to_string());
                }

                let mut matched_tokens = 0usize;
                let mut region_matches = 0usize;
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
                    } else if !implicit_content && region_label.contains(tok) {
                        region_matches += 1;
                    }
                }
                // Region context improves ranking only after the element itself matches.
                if score > 0.0 {
                    score += 0.75 * region_matches as f32;
                    matched_tokens += region_matches;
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

            // Actionability changes rank, but a matched element still counts.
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

    hits.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.r#ref.node_id.cmp(&b.r#ref.node_id))
    });
    if let Some(nth) = query.nth {
        let indices: HashMap<_, _> = snapshot.nodes.iter().enumerate()
            .map(|(index, node)| (node.id, index)).collect();
        hits.sort_by_key(|hit| indices.get(&hit.r#ref.node_id).copied());
        let index = if nth < 0 {
            hits.len().checked_sub(nth.unsigned_abs() as usize)
        } else {
            Some(nth as usize)
        };
        return Ok(index.and_then(|index| hits.get(index).cloned()).into_iter().collect());
    }
    if query.strict && hits.len() > 1 {
        let matches = hits.iter().map(|hit| {
            format!("{} {} {:?}", hit.r#ref, hit.role, hit.name.as_deref().unwrap_or(""))
        }).collect::<Vec<_>>().join(", ");
        return Err(ActionDiagnostic {
            code: DiagnosticCode::AmbiguousMatch,
            message: format!("strict locator matched {} elements: {matches}", hits.len()),
            target: None,
            blocking_ref: None,
            suggested_ref: None,
        });
    }
    hits.truncate(limit);
    Ok(hits)
}

#[allow(clippy::result_large_err)]
fn compile_filter(pattern: Option<&str>) -> Result<Option<TextMatcher<'_>>, ActionDiagnostic> {
    pattern.map(TextMatcher::new).transpose().map_err(|message| ActionDiagnostic {
        code: DiagnosticCode::InvalidQuery,
        message,
        target: None,
        blocking_ref: None,
        suggested_ref: None,
    })
}

fn state_matches(node: &RawNode, expected: Option<bool>, state: NodeState) -> bool {
    expected.is_none_or(|expected| {
        let mixed = matches!(state, NodeState::Checked | NodeState::Pressed)
            && node.states.contains(&NodeState::Mixed);
        !mixed && node.states.contains(&state) == expected
    })
}

fn searchable_attrs(raw: &RawNode) -> String {
    let mut buf = String::new();
    for (k, v) in &raw.attrs {
        if matches!(
            k.to_ascii_lowercase().as_str(),
            "id" | "name" | "placeholder" | "aria-label" | "title" | "href" | "type" | "data-testid" | "data-test-id"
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
