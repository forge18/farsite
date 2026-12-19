//! Cross-session route-template cache & verified semantic recipe resolution.
//!
//! Strictly PII-free: stores normalized route templates, structural fingerprints,
//! overlay dismissal targets, settling ignore patterns, and parameterized recipes.

use serde::{Deserialize, Serialize};
use farsite_proto::{
    Recipe, RegionSummary, SemanticNode, SnapshotRef, TargetFingerprint,
};
use std::collections::BTreeMap;
use std::path::Path;
use thiserror::Error;
use url::Url;

#[derive(Debug, Error)]
pub enum CacheError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("refused to cache potential PII in structural field: {0}")]
    PiiRejected(String),
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouteEntry {
    pub origin: String,
    pub route_template: String,
    #[serde(default)]
    pub overlay_dismiss_targets: Vec<TargetFingerprint>,
    #[serde(default)]
    pub settling_ignore_patterns: Vec<String>,
    #[serde(default)]
    pub recipes: Vec<Recipe>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecipeMatch {
    /// Unique, unambiguous match verified against live DOM semantics.
    Matched(SnapshotRef),
    /// Target no longer matches or became ambiguous — caller must invalidate & fall back live.
    FallbackRequired { reason: String },
}

/// Normalize a URL into `(origin, route_template)` replacing numeric IDs, UUIDs, and hex hashes.
pub fn normalize_route(raw_url: &str) -> (String, String) {
    let Ok(parsed) = Url::parse(raw_url) else {
        return ("unknown".into(), raw_url.to_string());
    };
    let origin = parsed.origin().ascii_serialization();
    let segments: Vec<String> = parsed
        .path()
        .split('/')
        .map(|seg| {
            if seg.is_empty() {
                String::new()
            } else if seg.chars().all(|c| c.is_ascii_digit()) {
                ":id".to_string()
            } else if is_uuid(seg) {
                ":uuid".to_string()
            } else if seg.len() >= 16 && seg.chars().all(|c| c.is_ascii_hexdigit()) {
                ":hash".to_string()
            } else {
                seg.to_string()
            }
        })
        .collect();
    let template = segments.join("/");
    (
        origin,
        if template.is_empty() {
            "/".into()
        } else {
            template
        },
    )
}

fn is_uuid(s: &str) -> bool {
    let parts: Vec<&str> = s.split('-').collect();
    parts.len() == 5
        && parts[0].len() == 8
        && parts[1].len() == 4
        && parts[2].len() == 4
        && parts[3].len() == 4
        && parts[4].len() == 12
        && parts
            .iter()
            .all(|p| p.chars().all(|c| c.is_ascii_hexdigit()))
}

/// Resolve a cached [`TargetFingerprint`] against live semantic regions.
/// Fails closed (returns [`RecipeMatch::FallbackRequired`]) if missing OR ambiguous.
pub fn resolve_target_fingerprint(
    regions: &[(RegionSummary, Vec<SemanticNode>)],
    fp: &TargetFingerprint,
) -> RecipeMatch {
    let mut matches = Vec::new();
    for (summary, nodes) in regions {
        if summary.kind != fp.region_kind {
            continue;
        }
        for node in nodes {
            if node.role == fp.role && node.name == fp.name && node.occluded_by.is_none() {
                matches.push(node.r#ref);
            }
        }
    }

    match matches.as_slice() {
        [single] => RecipeMatch::Matched(*single),
        [] => RecipeMatch::FallbackRequired {
            reason: format!(
                "no live match for {:?} role='{}' name={:?}",
                fp.region_kind, fp.role, fp.name
            ),
        },
        many => RecipeMatch::FallbackRequired {
            reason: format!(
                "ambiguous match ({} candidates) for {:?} role='{}' name={:?}",
                many.len(),
                fp.region_kind,
                fp.role,
                fp.name
            ),
        },
    }
}

/// Persistent cross-session route-template cache (strictly structural, zero PII).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RouteCache {
    pub version: u32,
    pub entries: BTreeMap<String, RouteEntry>,
}

impl RouteCache {
    pub fn new() -> Self {
        Self {
            version: 1,
            entries: BTreeMap::new(),
        }
    }

    pub fn load(path: &Path) -> Result<Self, CacheError> {
        let raw = std::fs::read_to_string(path)?;
        Ok(serde_json::from_str(&raw)?)
    }

    pub fn save(&self, path: &Path) -> Result<(), CacheError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, format!("{json}\n"))?;
        Ok(())
    }

    fn key(origin: &str, route_template: &str) -> String {
        format!("{origin}{route_template}")
    }

    pub fn get_for_url(&self, raw_url: &str) -> Option<&RouteEntry> {
        let (origin, template) = normalize_route(raw_url);
        self.entries.get(&Self::key(&origin, &template))
    }

    pub fn upsert_recipe(&mut self, recipe: Recipe) -> Result<(), CacheError> {
        // Guardrail: reject obvious email/secret values accidentally embedded in structural names
        for step in &recipe.steps {
            if let Some(name) = &step.target.name
                && (name.contains('@') || name.contains("Bearer ") || name.contains("sk-"))
            {
                return Err(CacheError::PiiRejected(name.clone()));
            }
        }
        let key = Self::key(&recipe.origin, &recipe.route_template);
        let entry = self.entries.entry(key).or_insert_with(|| RouteEntry {
            origin: recipe.origin.clone(),
            route_template: recipe.route_template.clone(),
            ..Default::default()
        });
        entry.recipes.push(recipe);
        Ok(())
    }

    pub fn record_overlay_dismiss(&mut self, raw_url: &str, fp: TargetFingerprint) {
        let (origin, template) = normalize_route(raw_url);
        let key = Self::key(&origin, &template);
        let entry = self.entries.entry(key).or_insert_with(|| RouteEntry {
            origin,
            route_template: template,
            ..Default::default()
        });
        if !entry.overlay_dismiss_targets.contains(&fp) {
            entry.overlay_dismiss_targets.push(fp);
        }
    }

    pub fn invalidate_recipes_for_url(&mut self, raw_url: &str) {
        let (origin, template) = normalize_route(raw_url);
        if let Some(entry) = self.entries.get_mut(&Self::key(&origin, &template)) {
            entry.recipes.clear();
        }
    }
}
