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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(0);
    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/cache-adaptive-tests")
                .join(format!("{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for TestDir { fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); } }

    fn fixture(ids: &[u64], names: &[&str]) -> (PageSnapshot, Vec<(RegionSummary, Vec<SemanticNode>)>) {
        let nodes = ids.iter().zip(names).map(|(id, name)| RawNode {
            id: *id, parent_id: None, frame_id: 0, tag: "button".into(), role: "button".into(),
            name: Some((*name).into()), value: None, attrs: vec![("data-testid".into(), "save".into())],
            text: (*name).into(), states: vec![], rect: None, occluded_by: None, listeners: vec![],
            opacity: 1.0, offscreen: false, untrusted_content: false, aria_level: None, aria_controls: None,
            aria_owns: None, aria_activedescendant: None, aria_describedby: None, aria_errormessage: None,
            is_modal_top_layer: false, is_popover_open: false, is_content_editable: false,
        }).collect::<Vec<_>>();
        let semantic = ids.iter().zip(names).map(|(id, name)| SemanticNode {
            r#ref: SnapshotRef::new(1, *id), role: "button".into(), name: Some((*name).into()),
            value: None, states: vec![], rect: farsite_proto::Rect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 }, occluded_by: None,
            listeners: vec![], region_id: farsite_proto::RegionId(1),
        }).collect();
        let snapshot = PageSnapshot { url: "https://example.test/items/3".into(), title: String::new(), generation: 1,
            tab_id: 0, doc_epoch: 0, engine: farsite_proto::EngineKind::Chrome, viewport: (800, 600),
            frames: vec![], nodes, dirty_ids: vec![], removed_refs: vec![], active_dialog: None };
        let region = RegionSummary { id: farsite_proto::RegionId(1), kind: RegionKind::Section,
            label: None, interactive_count: ids.len(), hint: None };
        (snapshot, vec![(region, semantic)])
    }

    #[test]
    fn records_normalized_fingerprint_and_stable_attributes() {
        let (snapshot, regions) = fixture(&[7], &["Save"]);
        let mut store = AdaptiveStore::default();
        let entry = store.record_ref(&snapshot.url, " save ", SnapshotRef::new(1, 7), &snapshot, &regions).unwrap();
        assert_eq!(entry.origin, "https://example.test");
        assert_eq!(entry.key, "save");
        assert_eq!(entry.fingerprint, TargetFingerprint { region_kind: RegionKind::Section, role: "button".into(), name: Some("Save".into()) });
        assert_eq!(entry.stable_attrs.get("data-testid").map(String::as_str), Some("save"));
    }

    #[test]
    fn heals_exact_and_fuzzy_matches_and_rejects_drifted_candidates() {
        let (original, regions) = fixture(&[7], &["Save"]);
        let mut store = AdaptiveStore::default();
        store.record_ref(&original.url, "save", SnapshotRef::new(1, 7), &original, &regions).unwrap();
        assert_eq!(store.heal(&original.url, "save", &original, &regions).unwrap().r#ref.node_id, 7);
        let (fuzzy, fuzzy_regions) = fixture(&[12], &["Save changes"]);
        assert_eq!(store.heal(&fuzzy.url, "save", &fuzzy, &fuzzy_regions).unwrap().r#ref.node_id, 12);
        let (mut drifted, mut changed) = fixture(&[10], &["Delete"]);
        drifted.nodes[0].tag = "a".into();
        drifted.nodes[0].role = "link".into();
        drifted.nodes[0].attrs.clear();
        changed[0].1[0].role = "link".into();
        assert!(store.heal(&drifted.url, "save", &drifted, &changed).is_none());
        assert!(store.heal("https://other.test/items/3", "save", &original, &regions).is_none());
    }

    #[test]
    fn persists_store_and_loads_missing_or_invalid_data_as_empty() {
        let dir = TestDir::new();
        let path = dir.0.join("adaptive.json");
        let (snapshot, regions) = fixture(&[11], &["Save"]);
        let mut store = AdaptiveStore::default();
        store.record_ref(&snapshot.url, "save", SnapshotRef::new(1, 11), &snapshot, &regions).unwrap();
        store.save(&path).unwrap();
        let loaded = AdaptiveStore::load(&path);
        assert_eq!(loaded.entries, store.entries);
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "not json").unwrap();
        assert!(AdaptiveStore::load(&path).entries.is_empty());
        let _ = std::fs::remove_file(path);
    }
}
