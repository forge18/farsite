//! Unified cross-engine `PageSnapshot` IR, `FindQuery`/`FindHit`, `PageHealthReport`, and `ExpectationOutcome`.

use super::EngineKind;
use crate::{NodeState, Rect, RegionId, SnapshotRef};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FocusedSummary {
    pub r#ref: SnapshotRef,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}


/// Frame metadata in a unified [`PageSnapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrameInfo {
    pub frame_id: u64,
    pub parent_frame_id: Option<u64>,
    pub url: String,
    pub offset_x: f32,
    pub offset_y: f32,
}

/// Engine-agnostic normalized DOM + layout + accessibility + security node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawNode {
    pub id: u64,
    pub parent_id: Option<u64>,
    #[serde(default)]
    pub frame_id: u64,
    pub tag: String,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default)]
    pub attrs: Vec<(String, String)>,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub states: Vec<NodeState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occluded_by: Option<SnapshotRef>,
    #[serde(default)]
    pub listeners: Vec<String>,
    pub opacity: f32,
    pub offscreen: bool,
    pub untrusted_content: bool,
    #[serde(default)]
    pub aria_level: Option<u8>,
    #[serde(default)]
    pub aria_controls: Option<String>,
    #[serde(default)]
    pub aria_owns: Option<String>,
    #[serde(default)]
    pub aria_activedescendant: Option<String>,
    #[serde(default)]
    pub aria_describedby: Option<String>,
    #[serde(default)]
    pub aria_errormessage: Option<String>,
    #[serde(default)]
    pub is_modal_top_layer: bool,
    #[serde(default)]
    pub is_popover_open: bool,
    #[serde(default)]
    pub is_content_editable: bool,
}

impl RawNode {
    pub fn attr(&self, key: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.as_str())
    }

    /// Tree scope metadata uses the `shadow_root_id` attribute when supplied
    /// by the snapshot producer. Legacy producers fall back to frame scope.
    pub fn tree_scope(&self) -> (u64, Option<&str>) {
        (self.frame_id, self.attr("shadow_root_id").or_else(|| self.attr("shadow-root-id")))
    }

    /// Base URI metadata provided by snapshot producers, when available.
    pub fn base_uri(&self) -> Option<&str> {
        self.attr("base_uri").or_else(|| self.attr("baseURI")).or_else(|| self.attr("base-uri"))
    }

    pub fn is_visually_hidden(&self) -> bool {
        self.opacity <= 0.01
            || self.offscreen
            || self.states.contains(&NodeState::Hidden)
            || self
                .attr("class")
                .is_some_and(|c| c.split_ascii_whitespace().any(|t| t == "hidden"))
    }
}

/// Unified cross-engine snapshot emitted by Chrome CDP, Firefox BiDi, and WebKit WebDriver backends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageSnapshot {
    pub url: String,
    pub title: String,
    pub generation: u64,
    #[serde(default)]
    pub tab_id: u64,
    #[serde(default)]
    pub doc_epoch: u64,
    pub engine: EngineKind,
    pub viewport: (u32, u32),
    #[serde(default)]
    pub frames: Vec<FrameInfo>,
    #[serde(default)]
    pub nodes: Vec<RawNode>,
    #[serde(default)]
    pub dirty_ids: Vec<u64>,
    #[serde(default)]
    pub removed_refs: Vec<SnapshotRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_dialog: Option<String>,
}

impl PageSnapshot {
    /// Produce a qualified reference when the snapshot carries document identity.
    /// Both zero identity fields denote a legacy snapshot.
    pub fn node_ref(&self, node_id: u64) -> SnapshotRef {
        let mut target = SnapshotRef::new(self.generation, node_id);
        if self.tab_id != 0 || self.doc_epoch != 0 {
            target.tab_id = Some(self.tab_id);
            target.doc_epoch = Some(self.doc_epoch);
        }
        target
    }
}

/// *Prune4Web*-style task-scoped candidate query + Playwright semantic & Selenium spatial locators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindQuery {
    #[serde(default)]
    pub query: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub region: Option<RegionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<u64>,
    #[serde(default = "default_find_limit")]
    pub limit: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub testid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub below: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_of: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_of: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near_px: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_not_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visible_only: Option<bool>,
    #[serde(default)]
    pub exact: bool,
    #[serde(default)]
    pub strict: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nth: Option<i32>,
    #[serde(default)]
    pub include_non_interactive: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checked: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pressed: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expanded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub disabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected: Option<bool>,
    /// Accessible name filter, independent of raw descendant text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Require a matching descendant in the same tree scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_child: Option<Box<FindQuery>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_not_child: Option<Box<FindQuery>>,
}

fn default_find_limit() -> usize {
    8
}

impl Default for FindQuery {
    fn default() -> Self {
        Self {
            query: String::new(),
            role: None,
            region: None,
            frame_id: None,
            limit: default_find_limit(),
            label: None,
            placeholder: None,
            testid: None,
            alt: None,
            title: None,
            above: None,
            below: None,
            left_of: None,
            right_of: None,
            near: None,
            near_px: None,
            adaptive_key: None,
            has_text: None,
            has_not_text: None,
            visible_only: None,
            exact: false,
            strict: false,
            nth: None,
            include_non_interactive: false,
            level: None,
            checked: None,
            pressed: None,
            expanded: None,
            disabled: None,
            selected: None,
            name: None,
            has_child: None,
            has_not_child: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FindHit {
    pub r#ref: SnapshotRef,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub region_id: RegionId,
    pub score: f32,
    pub reason: String,
}


/// Deterministic page-health classification surfaced on `RegionMap` (when non-ready)
/// and via `farsite query --include health`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageHealthStatus {
    Ready,
    Soft404,
    LoginWall,
    ChallengeGate,
    EmptyShell,
    RateLimited,
}

impl std::fmt::Display for PageHealthStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Ready => write!(f, "ready"),
            Self::Soft404 => write!(f, "soft_404"),
            Self::LoginWall => write!(f, "login_wall"),
            Self::ChallengeGate => write!(f, "challenge_gate"),
            Self::EmptyShell => write!(f, "empty_shell"),
            Self::RateLimited => write!(f, "rate_limited"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PageHealthReport {
    pub status: PageHealthStatus,
    pub confidence: f32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub evidence: Vec<String>,
    #[serde(default)]
    pub handoff_recommended: bool,
}

/// Outcome of a single inline `--expect <expr>` postcondition attached to an action.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectationOutcome {
    pub expr: String,
    pub passed: bool,
    pub detail: String,
}



/// Resolve a reference using URL-standard relative paths, query strings and fragments.
pub fn resolve_relative_url(base: &str, reference: &str) -> Option<String> {
    url::Url::parse(base).ok()?.join(reference).ok().map(Into::into)
}
