//! Programmatic dual-tree target pruning (`farsite-game find`).

use farsite_game_proto::{
    DiagnosticCode, FindGameHit, FindGameQuery, GameDiagnostic, Vec3, WorldSnapshot,
};

/// Search UI nodes and 2D/3D world entities by query, role/kind, frustum, and spatial radius.
pub fn find_targets(
    snap: &WorldSnapshot,
    query: &FindGameQuery,
) -> Result<Vec<FindGameHit>, GameDiagnostic> {
    let near_pos: Option<Vec3> = if let Some(near_ref) = query.near {
        if !near_ref.matches_snapshot(snap) {
            return Err(GameDiagnostic {
                code: DiagnosticCode::StaleRef,
                message: format!("stale --near ref {near_ref}"),
                target: Some(near_ref),
            });
        }
        snap.entities
            .iter()
            .find(|e| e.id == near_ref.entity_id)
            .map(|e| e.transform.position)
            .ok_or_else(|| GameDiagnostic {
                code: DiagnosticCode::Detached,
                message: format!("--near entity {near_ref} not found"),
                target: Some(near_ref),
            })?
            .into()
    } else {
        None
    };

    let q_lower = query.query.trim().to_ascii_lowercase();
    let kind_filter = query.kind.as_deref().map(str::to_ascii_lowercase);
    let mut hits = Vec::new();

    if !query.world_only && near_pos.is_none() && !query.in_frustum {
        for node in &snap.ui {
            if let Some(ref k) = kind_filter
                && !node.role.eq_ignore_ascii_case(k)
            {
                continue;
            }
            let label = node.name.clone().unwrap_or_else(|| node.role.clone());
            let score = score_text(&q_lower, &label, &node.role, node.value.as_deref(), &[]);
            if !q_lower.is_empty() && score <= 0 {
                continue;
            }
            hits.push(FindGameHit {
                r#ref: snap.entity_ref(node.id),
                domain: "ui".into(),
                kind: node.role.clone(),
                label,
                score: score + 5,
                rect: node.rect,
                distance: None,
            });
        }
    }

    if !query.ui_only {
        for entity in &snap.entities {
            if query.in_frustum && !entity.in_frustum {
                continue;
            }
            if let Some(ref k) = kind_filter
                && !entity.kind.eq_ignore_ascii_case(k)
                && !entity.components.iter().any(|c| c.eq_ignore_ascii_case(k))
            {
                continue;
            }
            if let Some(near_ref) = query.near
                && entity.id == near_ref.entity_id
            {
                continue;
            }
            let dist = if let Some(origin) = near_pos {
                let d = origin.distance_to(entity.transform.position);
                if query.within.is_some_and(|max_d| d > max_d) {
                    continue;
                }
                Some(d)
            } else {
                let d = entity.distance_to_camera;
                if let Some(max_d) = query.within
                    && d.is_none_or(|dist_cam| dist_cam > max_d)
                {
                    continue;
                }
                d
            };
            let score = score_text(&q_lower, &entity.name, &entity.kind, None, &entity.tags);
            if !q_lower.is_empty() && score <= 0 {
                continue;
            }
            hits.push(FindGameHit {
                r#ref: snap.entity_ref(entity.id),
                domain: "world".into(),
                kind: entity.kind.clone(),
                label: entity.name.clone(),
                score,
                rect: entity.screen_rect,
                distance: dist,
            });
        }
    }

    hits.sort_by(|a, b| {
        b.score
            .cmp(&a.score)
            .then_with(|| {
                a.distance
                    .unwrap_or(f32::MAX)
                    .total_cmp(&b.distance.unwrap_or(f32::MAX))
            })
            .then_with(|| a.r#ref.entity_id.cmp(&b.r#ref.entity_id))
    });

    if query.strict && hits.len() != 1 {
        return Err(GameDiagnostic {
            code: DiagnosticCode::InvalidQuery,
            message: format!(
                "strict find '{}' expected 1 target, found {}",
                query.query,
                hits.len()
            ),
            target: None,
        });
    }

    let limit = query.limit.max(1);
    hits.truncate(limit);
    Ok(hits)
}

fn score_text(
    needle: &str,
    label: &str,
    kind: &str,
    value: Option<&str>,
    tags: &[String],
) -> i32 {
    if needle.is_empty() {
        return 10;
    }
    let label_l = label.to_ascii_lowercase();
    let kind_l = kind.to_ascii_lowercase();
    if label_l == needle {
        return 100;
    }
    if label_l.starts_with(needle) {
        return 75;
    }
    if label_l.contains(needle) {
        return 50;
    }
    if tags.iter().any(|t| t.eq_ignore_ascii_case(needle)) || kind_l == needle {
        return 40;
    }
    if value.is_some_and(|v| v.to_ascii_lowercase().contains(needle)) || kind_l.contains(needle) {
        return 25;
    }
    0
}
