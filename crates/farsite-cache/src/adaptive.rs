//! Standalone adaptive self-healing element locators (`find --adaptive <key>` / `act --adaptive <key>`).
//! Persists structural + attribute fingerprints per `(origin, normalized_route, key)` so elements can be
//! automatically relocated when selectors or DOM structure drift across runs.

use crate::route_cache::normalize_route;
use farsite_proto::{
    FindHit, PageSnapshot, RawNode, RegionKind, RegionSummary, SemanticNode, SnapshotRef,
    TargetFingerprint,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdaptiveEntry {
    pub key: String,
    pub origin: String,
    pub route_template: String,
    pub fingerprint: TargetFingerprint,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub stable_attrs: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_hint: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AdaptiveStore {
    pub version: u32,
    pub entries: BTreeMap<String, AdaptiveEntry>,
}

impl AdaptiveStore {
    pub fn default_path() -> PathBuf {
        if let Ok(p) = std::env::var("FARSITE_ADAPTIVE_PATH")
            && !p.trim().is_empty()
        {
            return farsite_proto::normalize_os_path(&p);
        }
        farsite_proto::farsite_cache_dir().join("adaptive_locators.json")
    }

    pub fn load(path: &Path) -> Self {
        let Ok(raw) = std::fs::read_to_string(path) else {
            return Self {
                version: 1,
                entries: BTreeMap::new(),
            };
        };
        serde_json::from_str(&raw).unwrap_or_else(|_| Self {
            version: 1,
            entries: BTreeMap::new(),
        })
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("create adaptive dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self).map_err(|e| format!("encode adaptive: {e}"))?;
        std::fs::write(path, body).map_err(|e| format!("write adaptive: {e}"))
    }

    fn composite_key(url: &str, key: &str) -> (String, String, String) {
        let (origin, route) = normalize_route(url);
        let ck = format!("{origin}|{route}|{}", key.trim());
        (origin, route, ck)
    }

    pub fn record_ref(
        &mut self,
        url: &str,
        key: &str,
        target: SnapshotRef,
        snapshot: &PageSnapshot,
        regions: &[(RegionSummary, Vec<SemanticNode>)],
    ) -> Option<AdaptiveEntry> {
        let (origin, route_template, ck) = Self::composite_key(url, key);
        let raw = snapshot.nodes.iter().find(|n| n.id == target.node_id);
        let found = regions.iter().find_map(|(summary, nodes)| {
            nodes
                .iter()
                .find(|n| n.r#ref.node_id == target.node_id)
                .map(|n| (summary.kind, n))
        });
        let (region_kind, role, name) = if let Some((rk, sn)) = found {
            (rk, sn.role.clone(), sn.name.clone())
        } else {
            let r = raw?;
            let role = if r.role.is_empty() {
                r.tag.clone()
            } else {
                r.role.clone()
            };
            let nm = r
                .name
                .clone()
                .or_else(|| (!r.text.is_empty()).then(|| r.text.clone()));
            (RegionKind::Section, role, nm)
        };
        let mut stable_attrs = BTreeMap::new();
        let mut tag = String::new();
        let mut text_hint = None;
        if let Some(r) = raw {
            tag = r.tag.to_ascii_lowercase();
            if !r.text.trim().is_empty() {
                text_hint = Some(r.text.clone());
            }
            for (k, v) in &r.attrs {
                let kl = k.to_ascii_lowercase();
                if matches!(
                    kl.as_str(),
                    "id" | "name" | "data-testid" | "data-test-id" | "aria-label" | "placeholder" | "type" | "role" | "href"
                ) && !v.trim().is_empty()
                {
                    stable_attrs.insert(kl, v.clone());
                }
            }
        }
        let entry = AdaptiveEntry {
            key: key.trim().to_string(),
            origin,
            route_template,
            fingerprint: TargetFingerprint {
                region_kind,
                role,
                name,
            },
            tag,
            stable_attrs,
            text_hint,
        };
        self.version = 1;
        self.entries.insert(ck, entry.clone());
        Some(entry)
    }

    pub fn heal(
        &self,
        url: &str,
        key: &str,
        snapshot: &PageSnapshot,
        regions: &[(RegionSummary, Vec<SemanticNode>)],
    ) -> Option<FindHit> {
        let (_, _, ck) = Self::composite_key(url, key);
        let entry = self.entries.get(&ck)?;
        let raw_by_id: HashMap<u64, &RawNode> = snapshot.nodes.iter().map(|n| (n.id, n)).collect();
        let mut best: Option<(f32, FindHit)> = None;

        for (summary, nodes) in regions {
            for node in nodes {
                let mut score = 0.0_f32;
                let mut matched_signals = 0usize;
                if summary.kind == entry.fingerprint.region_kind {
                    score += 2.0;
                }
                if node.role.eq_ignore_ascii_case(&entry.fingerprint.role) {
                    score += 4.0;
                    matched_signals += 1;
                }
                if let (Some(want), Some(have)) = (&entry.fingerprint.name, &node.name) {
                    if want.eq_ignore_ascii_case(have) {
                        score += 8.0;
                        matched_signals += 2;
                    } else if have
                        .to_ascii_lowercase()
                        .contains(&want.to_ascii_lowercase())
                        || want
                            .to_ascii_lowercase()
                            .contains(&have.to_ascii_lowercase())
                    {
                        score += 4.0;
                        matched_signals += 1;
                    }
                }
                if let Some(raw) = raw_by_id.get(&node.r#ref.node_id) {
                    if !entry.tag.is_empty() && raw.tag.eq_ignore_ascii_case(&entry.tag) {
                        score += 2.5;
                        matched_signals += 1;
                    }
                    for (ak, av) in &entry.stable_attrs {
                        if let Some(cur) = raw.attr(ak)
                            && cur.eq_ignore_ascii_case(av)
                        {
                            let w = match ak.as_str() {
                                "data-testid" | "data-test-id" => 12.0,
                                "id" | "name" => 8.0,
                                "aria-label" | "placeholder" => 6.0,
                                _ => 3.0,
                            };
                            score += w;
                            matched_signals += 2;
                        }
                    }
                    if let Some(want_t) = &entry.text_hint
                        && !want_t.is_empty()
                        && !raw.text.is_empty()
                        && raw
                            .text
                            .to_ascii_lowercase()
                            .contains(&want_t.to_ascii_lowercase())
                    {
                        score += 3.0;
                        matched_signals += 1;
                    }
                }
                if node.occluded_by.is_some() {
                    score -= 2.0;
                }
                if matched_signals >= 2 && score >= 6.0 {
                    let hit = FindHit {
                        r#ref: node.r#ref,
                        role: node.role.clone(),
                        name: node.name.clone(),
                        region_id: node.region_id,
                        score: (score * 100.0).round() / 100.0,
                        reason: format!("adaptive-healed ({})", entry.key),
                    };
                    if best.as_ref().is_none_or(|(bs, _)| score > *bs) {
                        best = Some((score, hit));
                    }
                }
            }
        }

        best.map(|(_, hit)| hit)
    }
}
