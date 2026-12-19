//! Intra-session structural region hash cache (skips redundant boilerplate regions).

use farsite_proto::{RegionId, RegionKind, RegionSummary, SemanticNode};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RegionHashDiff {
    pub unchanged: Vec<RegionId>,
    pub changed: Vec<RegionId>,
    pub cache_hits: usize,
    pub cache_misses: usize,
}

/// Tracks structural FNV-1a hashes of regions per tab (strictly structural: kind, label, roles, states).
#[derive(Debug, Default)]
pub struct RegionHashCache {
    hashes: HashMap<(RegionKind, Option<String>), u64>,
    total_hits: usize,
    total_misses: usize,
}

impl RegionHashCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn total_hits(&self) -> usize {
        self.total_hits
    }

    pub fn total_misses(&self) -> usize {
        self.total_misses
    }

    /// Compare a tab's current regions against cached structural hashes and update the cache.
    /// Does NOT hash form input values or arbitrary body text (PII-free).
    pub fn update_and_diff(&mut self, regions: &[(RegionSummary, Vec<SemanticNode>)]) -> RegionHashDiff {
        let mut diff = RegionHashDiff::default();

        for (summary, nodes) in regions {
            let key = (summary.kind, summary.label.clone());
            let hash = compute_structural_hash(summary, nodes);
            match self.hashes.get(&key) {
                Some(&prev) if prev == hash => {
                    diff.unchanged.push(summary.id);
                    diff.cache_hits += 1;
                    self.total_hits += 1;
                }
                _ => {
                    self.hashes.insert(key, hash);
                    diff.changed.push(summary.id);
                    diff.cache_misses += 1;
                    self.total_misses += 1;
                }
            }
        }

        diff
    }

    pub fn clear(&mut self) {
        self.hashes.clear();
    }
}

/// Deterministic FNV-1a 64-bit structural hasher (no user values, strictly layout/role structure).
struct Fnv1a(u64);

impl Default for Fnv1a {
    fn default() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl Hasher for Fnv1a {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
}

fn compute_structural_hash(summary: &RegionSummary, nodes: &[SemanticNode]) -> u64 {
    let mut h = Fnv1a::default();
    format!("{}", summary.kind).hash(&mut h);
    summary.label.hash(&mut h);
    summary.interactive_count.hash(&mut h);
    summary.hint.hash(&mut h);
    for n in nodes {
        n.role.hash(&mut h);
        n.name.hash(&mut h);
        n.states.hash(&mut h);
        n.listeners.hash(&mut h);
        n.occluded_by.is_some().hash(&mut h);
    }
    h.finish()
}
