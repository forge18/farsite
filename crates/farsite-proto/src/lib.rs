//! Shared wire schemas, snapshot reference types, PageSnapshot IR, and IPC envelopes for farsite.

pub mod ir;
pub mod paths;

pub use ir::{
    A11yOptions, ApiAction, AssertOp, BrowserProfile, ClipboardOp, ClockOp, CoverageOp,
    DialogAction, DiffShotReport, DownloadOp, EmulateConfig, EngineKind, ExpectationOutcome,
    FileChooserOp, FilmstripStart, FindHit, FindQuery, FocusedSummary, FrameInfo, FrameOp, GetProp, HttpPolicy,
    InitScriptOp, InlineCaptureOptions, InterceptAction, InterceptStage, IsState, ListenOptions,
    MouseOp, PageHealthReport, PageHealthStatus, PageSnapshot, PdfOptions, ProbeOp, RawNode,
    ReadFormat, ShotFormat, ShotOptions, SwOp, TabOp, TouchOp, TraceOp, VaultOp, WaitElementState,
    WaitSpec, WcagLevel, WebAuthnOp, WindowOp, WsOp,
};
pub use paths::{farsite_cache_dir, format_display_path, normalize_os_path, user_home_dir};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::str::FromStr;
use thiserror::Error;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ProtoError {
    #[error("invalid snapshot ref '{0}': expected '@g<gen>:e<id>' with optional 't<tab>:' and 'd<epoch>:' prefixes")]
    InvalidSnapshotRef(String),
    #[error("invalid region id '{0}': expected 'r<id>'")]
    InvalidRegionId(String),
}

/// Snapshot-qualified element reference (`@g<generation>:e<node_id>`).
/// Fully qualified form: `@t<tab>:d<epoch>:g<generation>:e<node_id>`.
/// Parsing retains the historical optional prefixes. Matching a qualified ref
/// requires both prefixes, while generation-only refs retain legacy behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SnapshotRef {
    pub generation: u64,
    pub node_id: u64,
    pub tab_id: Option<u64>,
    pub doc_epoch: Option<u64>,
}

impl SnapshotRef {
    pub const fn new(generation: u64, node_id: u64) -> Self {
        Self {
            generation,
            node_id,
            tab_id: None,
            doc_epoch: None,
        }
    }

    /// Compare generations. Use `matches_snapshot` to check document identity.
    pub const fn is_fresh(&self, current_generation: u64) -> bool {
        self.generation == current_generation
    }

    /// Legacy generation-only references remain accepted for compatibility.
    /// A qualified reference must carry both identity components.
    pub fn matches_snapshot(&self, snapshot: &PageSnapshot) -> bool {
        if self.tab_id.is_none() && self.doc_epoch.is_none() {
            self.is_fresh(snapshot.generation)
        } else {
            self.matches_snapshot_strict(snapshot)
        }
    }

    /// Check generation and complete document identity. Legacy references match
    /// only legacy snapshots, which have no tab or document identity.
    pub fn matches_snapshot_strict(&self, snapshot: &PageSnapshot) -> bool {
        self.is_fresh(snapshot.generation)
            && match (self.tab_id, self.doc_epoch) {
                (Some(tab), Some(epoch)) => tab == snapshot.tab_id && epoch == snapshot.doc_epoch,
                (None, None) => snapshot.tab_id == 0 && snapshot.doc_epoch == 0,
                _ => false,
            }
    }
}

impl fmt::Display for SnapshotRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@")?;
        if let Some(tab) = self.tab_id {
            write!(f, "t{tab}:")?;
        }
        if let Some(epoch) = self.doc_epoch {
            write!(f, "d{epoch}:")?;
        }
        write!(f, "g{}:e{}", self.generation, self.node_id)
    }
}

impl FromStr for SnapshotRef {
    type Err = ProtoError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let invalid = || ProtoError::InvalidSnapshotRef(s.to_string());
        let mut rest = s.strip_prefix('@').ok_or_else(invalid)?;
        let mut tab_id = None;
        let mut doc_epoch = None;
        if let Some(tab) = rest.strip_prefix('t') {
            let (value, tail) = tab.split_once(':').ok_or_else(invalid)?;
            tab_id = Some(value.parse().map_err(|_| invalid())?);
            rest = tail;
        }
        if let Some(epoch) = rest.strip_prefix('d') {
            let (value, tail) = epoch.split_once(':').ok_or_else(invalid)?;
            doc_epoch = Some(value.parse().map_err(|_| invalid())?);
            rest = tail;
        }
        let rest = rest.strip_prefix('g').ok_or_else(invalid)?;
        let (gen_str, id_str) = rest.split_once(":e").ok_or_else(invalid)?;
        let generation = gen_str.parse::<u64>().map_err(|_| invalid())?;
        let node_id = id_str.parse::<u64>().map_err(|_| invalid())?;
        Ok(Self {
            generation,
            node_id,
            tab_id,
            doc_epoch,
        })
    }
}

impl Serialize for SnapshotRef {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for SnapshotRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

/// Compact region identifier (`r<id>`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RegionId(pub u64);

impl fmt::Display for RegionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "r{}", self.0)
    }
}

impl FromStr for RegionId {
    type Err = ProtoError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let id = s
            .strip_prefix('r')
            .ok_or_else(|| ProtoError::InvalidRegionId(s.to_string()))?
            .parse::<u64>()
            .map_err(|_| ProtoError::InvalidRegionId(s.to_string()))?;
        Ok(Self(id))
    }
}

impl Serialize for RegionId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for RegionId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

pub use farsite_core::{Rect, sha256_bytes, sha256_hex};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegionKind {
    Nav,
    Main,
    Form,
    Dialog,
    Table,
    List,
    Aside,
    Header,
    Footer,
    Toolbar,
    Section,
}

impl fmt::Display for RegionKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let s = match self {
            Self::Nav => "nav",
            Self::Main => "main",
            Self::Form => "form",
            Self::Dialog => "dialog",
            Self::Table => "table",
            Self::List => "list",
            Self::Aside => "aside",
            Self::Header => "header",
            Self::Footer => "footer",
            Self::Toolbar => "toolbar",
            Self::Section => "section",
        };
        f.write_str(s)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionSummary {
    pub id: RegionId,
    pub kind: RegionKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub interactive_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RegionMap {
    pub url: String,
    pub title: String,
    pub generation: u64,
    #[serde(default)]
    pub tab_id: u64,
    #[serde(default)]
    pub doc_epoch: u64,
    pub regions: Vec<RegionSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_health: Option<PageHealthReport>,
}

impl RegionMap {
    pub fn format_compact(&self) -> String {
        let mut out = format!("{} — {} [g{}]", self.title, self.url, self.generation);
        if let Some(health) = &self.page_health
            && health.status != PageHealthStatus::Ready
        {
            out.push_str(&format!(" [health={}", health.status));
            if health.handoff_recommended {
                out.push_str(" handoff=human");
            }
            out.push(']');
        }
        out.push('\n');
        for r in &self.regions {
            out.push_str(&format!("  {} {}", r.id, r.kind));
            if let Some(label) = &r.label {
                out.push_str(&format!(" \"{}\"", label));
            }
            out.push_str(&format!(" ({} interactive)", r.interactive_count));
            if let Some(hint) = &r.hint {
                out.push_str(&format!(" — {}", hint));
            }
            out.push('\n');
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeState {
    Disabled,
    Checked,
    Expanded,
    Selected,
    Invalid,
    Required,
    Readonly,
    Focused,
    Hidden,
    Inert,
    Mixed,
    Pressed,
    Collapsed,
    NotPressed,
    NotSelected,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticNode {
    pub r#ref: SnapshotRef,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub states: Vec<NodeState>,
    pub rect: Rect,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub occluded_by: Option<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub listeners: Vec<String>,
    pub region_id: RegionId,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ZoomView {
    pub generation: u64,
    pub region: RegionSummary,
    pub nodes: Vec<SemanticNode>,
}

impl ZoomView {
    pub fn format_compact(&self) -> String {
        let mut out = format!("{} {} [g{}]\n", self.region.id, self.region.kind, self.generation);
        for n in &self.nodes {
            out.push_str(&format!("  {} {}", n.r#ref, n.role));
            if let Some(name) = &n.name {
                out.push_str(&format!(" \"{}\"", name));
            }
            if let Some(val) = &n.value {
                out.push_str(&format!(" val=\"{}\"", val));
            }
            if let Some(occ) = &n.occluded_by {
                out.push_str(&format!(" [occluded_by={}]", occ));
            }
            out.push('\n');
        }
        out
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SemanticDiff {
    pub from_gen: u64,
    pub to_gen: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url_changed: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<SemanticNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed: Vec<SnapshotRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updated: Vec<SemanticNode>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dialogs_opened: Vec<RegionSummary>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub errors_appeared: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub focused: Option<FocusedSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popup_opened: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expectations: Vec<ExpectationOutcome>,
    pub no_effect: bool,
}

impl SemanticDiff {
    pub fn format_compact(&self) -> String {
        if self.no_effect
            && self.focused.is_none()
            && self.popup_opened.is_none()
            && self.expectations.is_empty()
        {
            return format!("g{} -> g{}: NO_EFFECT\n", self.from_gen, self.to_gen);
        }
        let mut out = if self.no_effect && self.focused.is_none() && self.popup_opened.is_none() {
            format!("g{} -> g{}: NO_EFFECT\n", self.from_gen, self.to_gen)
        } else {
            format!("g{} -> g{}\n", self.from_gen, self.to_gen)
        };
        if let Some(url) = &self.url_changed {
            out.push_str(&format!("  url: {}\n", url));
        }
        if let Some(tid) = self.popup_opened {
            out.push_str(&format!("  +popup tab:{tid}\n"));
        }
        if let Some(f) = &self.focused {
            out.push_str(&format!(
                "  focus: {} {} \"{}\"\n",
                f.r#ref,
                f.role,
                f.name.as_deref().unwrap_or("")
            ));
        }
        for d in &self.dialogs_opened {
            out.push_str(&format!("  +dialog {} {}\n", d.id, d.label.as_deref().unwrap_or("")));
        }
        for err in &self.errors_appeared {
            out.push_str(&format!("  !error {}\n", err));
        }
        for n in &self.added {
            out.push_str(&format!(
                "  +{} {} \"{}\"\n",
                n.r#ref,
                n.role,
                n.name.as_deref().unwrap_or("")
            ));
        }
        for n in &self.updated {
            out.push_str(&format!(
                "  ~{} {} \"{}\"\n",
                n.r#ref,
                n.role,
                n.name.as_deref().unwrap_or("")
            ));
        }
        for r in &self.removed {
            out.push_str(&format!("  -{}\n", r));
        }
        for exp in &self.expectations {
            let status = if exp.passed { "PASS" } else { "FAIL" };
            out.push_str(&format!("  expect {status} {}: {}\n", exp.expr, exp.detail));
        }
        out
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum DiagnosticCode {
    Occluded,
    Disabled,
    Detached,
    StaleRef,
    AmbiguousMatch,
    InvalidQuery,
    NoListener,
    LoopDetected,
    BlockedByGuardrail,
    SettleTimeout,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActionDiagnostic {
    pub code: DiagnosticCode,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<SnapshotRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blocking_ref: Option<SnapshotRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggested_ref: Option<SnapshotRef>,
}

/// Strictly structural, PII-free target fingerprint for cached recipes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetFingerprint {
    pub region_kind: RegionKind,
    pub role: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeStep {
    pub target: TargetFingerprint,
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub param_slot: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_url_pattern: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    pub version: u32,
    pub origin: String,
    pub route_template: String,
    pub steps: Vec<RecipeStep>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExtractFormat {
    Md,
    Json,
    Table,
    Csv,
    Jsonl,
}

pub const IPC_PROTOCOL_VERSION: u32 = 2;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RecipeExportFormat {
    #[default]
    Json,
    Shell,
    Playwright,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportFormat {
    #[default]
    Auto,
    Jsonl,
    Csv,
    Json,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CassetteOp {
    Record {
        path: String,
    },
    Stop,
    Replay {
        path: String,
        #[serde(default = "default_true_flag")]
        strict: bool,
    },
    Status,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ActionOp {
    Click {
        #[serde(default)]
        modifiers: Vec<String>,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        trial: bool,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        click_count: Option<u8>,
    },
    ClickAt {
        x: f32,
        y: f32,
        #[serde(default)]
        modifiers: Vec<String>,
        #[serde(default)]
        force: bool,
        #[serde(default)]
        trial: bool,
        #[serde(default)]
        button: Option<String>,
        #[serde(default)]
        click_count: Option<u8>,
    },
    DoubleClick,
    RightClick,
    Hover,
    Focus,
    Blur,
    Check,
    Uncheck,
    Drag { from_x: f32, from_y: f32, to_x: f32, to_y: f32, steps: u8 },
    DragTo { target: SnapshotRef },
    Tap,
    Swipe { dx: i32, dy: i32, steps: u8 },
    Type { text: String, clear: bool },
    Press { key: String },
    KeyDown { key: String },
    KeyUp { key: String },
    Select { value: String },
    SelectMultiple { values: Vec<String> },
    Scroll { dx: i32, dy: i32 },
    Upload { path: String },
    UploadFiles { paths: Vec<String> },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageScope {
    Cookies,
    Local,
    Session,
    IndexedDb,
    CacheStorage,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum StorageOp {
    List,
    Get { key: String },
    Set { key: String, value: String },
    SetPartitioned {
        key: String,
        value: String,
        partition_key: String,
    },
    Delete { key: String },
    Clear,
    IndexedDb {
        operation: IndexedDbOp,
    },
    CacheStorage {
        operation: CacheStorageOp,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum IndexedDbOp {
    Inspect {
        database: String,
        store: String,
    },
    Get {
        database: String,
        store: String,
        key: serde_json::Value,
    },
    Put {
        database: String,
        store: String,
        key: Option<serde_json::Value>,
        value: serde_json::Value,
    },
    DeleteKey {
        database: String,
        store: String,
        key: serde_json::Value,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum CacheStorageOp {
    Inspect { cache: String, url: String },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum NetOp {
    List,
    Inspect { request_id: u64 },
    Body { request_id: u64 },
    Mock { url_pattern: String, status: u16, body: String },
    RouteList,
    Unroute {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url_pattern: Option<String>,
    },
    Curl {
        request_id: u64,
        #[serde(default)]
        include_auth: bool,
    },
    ReplayHar {
        path: String,
        #[serde(default)]
        ignore_params: Vec<String>,
        #[serde(default)]
        scrub_pii: bool,
        #[serde(default)]
        strict: bool,
    },
    HeadersList,
    HeadersSet { headers: Vec<(String, String)> },
    HeadersClear,
    Intercept {
        url_pattern: String,
        #[serde(default)]
        action: InterceptAction,
        #[serde(default)]
        stage: InterceptStage,
        #[serde(default = "default_intercept_status")]
        status: u16,
        #[serde(default)]
        body: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        patch_json: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        replace_body: Option<String>,
        #[serde(default)]
        set_headers: Vec<(String, String)>,
        #[serde(default)]
        delay_ms: u64,
        #[serde(default)]
        status_override: Option<u16>,
        #[serde(default)]
        times: Option<usize>,
        #[serde(default)]
        method: Option<String>,
        #[serde(default)]
        body_contains: Option<String>,
        #[serde(default)]
        body_file: Option<String>,
        #[serde(default)]
        rewrite_url: Option<String>,
        #[serde(default)]
        rewrite_method: Option<String>,
        #[serde(default)]
        rewrite_post_data: Option<String>,
        #[serde(default)]
        fallback: bool,
        #[serde(default)]
        strict_abort_unmatched: bool,
    },
    RouteHits {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url_pattern: Option<String>,
    },
}

fn default_intercept_status() -> u16 {
    200
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum EnvOp {
    List,
    Get { key: String },
    Set { key: String, value: String },
    Clear,
    Load { path: String },
}

#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ClientCertificate {
    pub origin: String,
    pub cert_path: Option<String>,
    pub key_path: Option<String>,
    pub pfx_path: Option<String>,
    pub passphrase: Option<String>,
}

impl fmt::Debug for ClientCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCertificate")
            .field("origin", &self.origin)
            .field("cert_path", &self.cert_path)
            .field("key_path", &self.key_path)
            .field("pfx_path", &self.pfx_path)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequestOptions {
    pub session: Option<String>,
    #[serde(default)]
    pub engine: EngineKind,
    #[serde(default)]
    pub profile: Option<BrowserProfile>,
    #[serde(default)]
    pub device: Option<String>,
    #[serde(default)]
    pub landscape: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub confirm_writes: bool,
    #[serde(default)]
    pub clear_overlays: bool,
    #[serde(default)]
    pub mask_untrusted: bool,
    #[serde(default)]
    pub http_policy: HttpPolicy,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fake_audio: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fake_video: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capture: Option<InlineCaptureOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<ListenOptions>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub proxy_bypass: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_auth: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub client_certificates: Vec<ClientCertificate>,
    #[serde(default)]
    pub ignore_https_errors: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_path: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grant_permissions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connect: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub expect: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default)]
    pub wait_popup: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub popup_timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum VideoOp {
    Start {
        path: String,
        #[serde(default)]
        mask: Vec<SnapshotRef>,
    },
    Stop,
    Status,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum MediaOp {
    List,
    Play { target: SnapshotRef },
    Pause { target: SnapshotRef },
    Seek { target: SnapshotRef, value: f64 },
    Mute { target: SnapshotRef, value: bool },
    Volume { target: SnapshotRef, value: f64 },
    Rate { target: SnapshotRef, value: f64 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchStep {
    pub command: serde_json::Value,
    #[serde(default)]
    pub options: BatchStepOptions,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BatchStepOptions {
    pub session: Option<String>,
    pub state_path: Option<String>,
    pub proxy: Option<String>,
    pub mask_untrusted: bool,
    pub http_policy: HttpPolicy,
    pub engine: Option<EngineKind>,
    pub dry_run: bool,
    pub confirm_writes: bool,
    pub expect: Vec<String>,
    pub frame: Option<u64>,
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_as: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ExtensionOp {
    List,
    Eval {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        expr: String,
    },
    OpenPopup {
        extension_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcCommand {
    Open { url: String, headed: bool },
    Goto { url: String },
    Back,
    Forward,
    Reload,
    Tabs,
    Tab { op: TabOp },
    Attach { tab: u64 },
    Detach { tab: u64 },
    Map,
    Zoom { region: RegionId },
    Find(FindQuery),
    FindSelector {
        selector: String,
        #[serde(default)]
        xpath: bool,
        #[serde(default = "default_selector_limit")]
        limit: usize,
        #[serde(default = "default_true_flag")]
        pierce_shadow: bool,
    },
    Frames,
    Frame { op: FrameOp },
    Get {
        prop: GetProp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<SnapshotRef>,
    },
    Is {
        state: IsState,
        target: SnapshotRef,
    },
    Mouse { op: MouseOp },
    Touch { op: TouchOp },
    FileChooser { op: FileChooserOp },
    ScrollPage {
        dx: i32,
        dy: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<SnapshotRef>,
    },
    ScrollIntoView { target: SnapshotRef },
    TypeFocused { text: String },
    SetContent { html: String },
    AddStyleTag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    AddScriptTag {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        content: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        path: Option<String>,
    },
    Highlight { target: SnapshotRef },
    Coverage { op: CoverageOp },
    Vault { op: VaultOp },
    InitScript { op: InitScriptOp },
    Batch {
        commands: Vec<IpcCommand>,
        #[serde(default)]
        continue_on_error: bool,
    },
    /// A declarative batch step. The command is decoded after earlier refs are substituted.
    BatchStep(BatchStep),
    Query { include: Vec<String> },
    Act {
        target: SnapshotRef,
        action: ActionOp,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        adaptive_key: Option<String>,
    },
    Press { key: String },
    KeyDown { key: String },
    KeyUp { key: String },
    Wait(WaitSpec),
    Download { op: DownloadOp },
    Clipboard { op: ClipboardOp },
    Fill { form: RegionId, fields: Vec<(String, String)> },
    Pick { target: SnapshotRef, value: String },
    SetDate { target: SnapshotRef, iso_date: String },
    Extract {
        region: RegionId,
        format: ExtractFormat,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
    },
    Collect {
        list: RegionId,
        limit: Option<usize>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        out: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        format: Option<ExportFormat>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        schema: Option<String>,
        #[serde(default)]
        scroll_all: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next_ref: Option<SnapshotRef>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_pages: Option<usize>,
    },
    Net { op: NetOp },
    ScanJs {
        endpoints: bool,
        routes: bool,
        graphql: bool,
    },
    ApiList,
    ApiCall {
        id: u64,
        data: Option<String>,
        #[serde(default)]
        assertions: Vec<String>,
    },
    Req {
        method: String,
        url: String,
        #[serde(default)]
        headers: Vec<(String, String)>,
        data: Option<String>,
        #[serde(default)]
        assertions: Vec<String>,
    },
    Env { op: EnvOp },
    DomInspect {
        target: SnapshotRef,
        styles: bool,
        html: bool,
        listeners: bool,
    },
    Eval {
        expression: String,
    },
    Cdp {
        method: String,
        params: serde_json::Value,
    },
    Bidi {
        method: String,
        params: serde_json::Value,
    },
    Workers,
    WorkerEval {
        worker_id: String,
        expr: String,
    },
    Extension {
        op: ExtensionOp,
    },
    Storage {
        scope: StorageScope,
        op: StorageOp,
    },
    StorageStateSave {
        path: String,
        #[serde(default)]
        encrypt: bool,
    },
    StorageStateLoad {
        path: String,
    },
    Emulate(EmulateConfig),
    Dialog {
        action: DialogAction,
        prompt: Option<String>,
    },
    Speech {
        transcript: String,
        interim: bool,
        confidence: f32,
        lang: Option<String>,
        wav_out: Option<String>,
    },
    Listen(ListenOptions),
    Perf,
    Vitals,
    Read {
        #[serde(default)]
        format: ReadFormat,
    },
    Links {
        #[serde(default)]
        same_origin: bool,
        #[serde(default)]
        check_broken: bool,
        #[serde(default)]
        include_sitemap: bool,
    },
    AuditSecurity,
    AuditUi {
        #[serde(default = "default_true_flag")]
        check_contrast: bool,
    },
    Handoff {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_url: Option<String>,
        #[serde(default = "default_true_flag")]
        wait_ready: bool,
        #[serde(default = "default_handoff_timeout_ms")]
        timeout_ms: u64,
        #[serde(default = "default_true_flag")]
        return_headless: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_state: Option<String>,
    },
    Cassette {
        op: CassetteOp,
    },
    Memory {
        #[serde(default)]
        set_baseline: bool,
        #[serde(default)]
        diff_baseline: bool,
    },
    Crawl {
        url: String,
        #[serde(default = "default_crawl_max_pages")]
        max_pages: usize,
        #[serde(default = "default_crawl_max_depth")]
        max_depth: usize,
        #[serde(default = "default_true_flag")]
        same_origin: bool,
        #[serde(default = "default_true_flag")]
        respect_robots: bool,
        #[serde(default)]
        format: ReadFormat,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rps: Option<f64>,
    },
    Window {
        op: WindowOp,
    },
    Diag,
    Tail {
        #[serde(default)]
        console: bool,
        #[serde(default)]
        network: bool,
        #[serde(default)]
        errors: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duration_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    Targets,
    AttachTarget {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        url_match: Option<String>,
    },
    Scene {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<SnapshotRef>,
        #[serde(default = "default_scene_limit")]
        limit: usize,
    },
    Probe(ProbeOp),
    Shot(ShotOptions),
    Video { op: VideoOp },
    Media { op: MediaOp },
    DiffShot {
        baseline: String,
        threshold: f32,
        out: Option<String>,
        base64: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        mask: Vec<SnapshotRef>,
    },
    Pdf(PdfOptions),
    Har {
        path: String,
        #[serde(default)]
        scrub_pii: bool,
    },
    Clock { op: ClockOp },
    Ws { op: WsOp },
    Sw { op: SwOp },
    A11y(A11yOptions),
    WebAuthn { op: WebAuthnOp },
    Assert {
        op: AssertOp,
        #[serde(default)]
        timeout_ms: Option<u64>,
    },
    Trace { op: TraceOp },
    Install { browser: EngineKind },
    InstallUpdate { browser: EngineKind },
    InstallClean {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        browser: Option<EngineKind>,
    },
    InstallList,
    Doctor,
    Checkpoint { name: String },
    Fork { name: String },
    Rewind { name: String },
    ExportRecipe {
        path: String,
        #[serde(default)]
        format: RecipeExportFormat,
    },
    Replay { path: String },
    SessionList {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
    },
    SessionClose { name: Option<String> },
    SessionCloseAll,
    SessionDetach { name: Option<String> },
    DaemonStatus,
    DaemonStop,
    DaemonLogs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lines: Option<usize>,
    },
    DaemonDrain {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_ms: Option<u64>,
    },
}

fn default_selector_limit() -> usize {
    10
}

fn default_scene_limit() -> usize {
    64
}

fn default_true_flag() -> bool {
    true
}

fn default_crawl_max_pages() -> usize {
    20
}

fn default_crawl_max_depth() -> usize {
    2
}

fn default_handoff_timeout_ms() -> u64 {
    300_000
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IpcRequest {
    pub options: RequestOptions,
    pub command: IpcCommand,
}

impl farsite_core::WirePayload for IpcRequest {
    fn timeout_ms(&self) -> Option<u64> {
        self.options.timeout_ms
    }

    fn protocol_version() -> u32 {
        IPC_PROTOCOL_VERSION
    }

    fn client_version() -> &'static str {
        env!("CARGO_PKG_VERSION")
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum IpcResponse {
    Map(RegionMap),
    Zoom(ZoomView),
    Diff {
        diff: SemanticDiff,
        #[serde(skip_serializing_if = "Option::is_none")]
        diagnostic: Option<ActionDiagnostic>,
    },
    Text { content: String },
    Json { value: serde_json::Value },
    Error { diagnostic: ActionDiagnostic },
}

impl IpcResponse {
    /// Return whether this response reports a command failure, including wrapped
    /// command results and batch steps.
    pub fn is_failure(&self) -> bool {
        match self {
            Self::Error { .. } => true,
            Self::Diff { diff, diagnostic } => {
                diagnostic.is_some() || diff.expectations.iter().any(|outcome| !outcome.passed)
            }
            Self::Json { value } => json_response_failed(value),
            Self::Map(_) | Self::Zoom(_) | Self::Text { .. } => false,
        }
    }
}

#[inline(never)]
fn json_response_failed(value: &serde_json::Value) -> bool {
    use serde_json::Value;
    const WRAPPER_KEYS: &[&str] = &[
        "result", "response", "action", "diff", "metadata", "listen", "wrapped", "steps",
        "results", "value",
    ];
    let mut pending = vec![value];
    while let Some(value) = pending.pop() {
        if let Some(fields) = value.as_object() {
            if fields.get("ok") == Some(&Value::Bool(false))
                || fields.get("passed") == Some(&Value::Bool(false))
                || fields.get("failed") == Some(&Value::Bool(true))
                || fields.get("all_ok") == Some(&Value::Bool(false))
                || fields.get("replayed") == Some(&Value::Bool(false))
                || fields.get("status") == Some(&Value::String("error".into()))
                || fields.get("error").is_some_and(|error| !error.is_null())
                || fields.get("diagnostic").is_some_and(|diagnostic| !diagnostic.is_null())
            {
                return true;
            }
            if let Some(items) = fields.get("expectations").and_then(Value::as_array)
                && items.iter().any(|item| item.get("passed") == Some(&Value::Bool(false)))
            {
                return true;
            }
            for key in WRAPPER_KEYS {
                if let Some(child) = fields.get(*key) {
                    pending.push(child);
                }
            }
        } else if let Some(items) = value.as_array() {
            for item in items {
                pending.push(item);
            }
        }
    }
    false
}

#[cfg(test)]
mod ir_coverage_tests;
#[cfg(test)]
mod tests;
