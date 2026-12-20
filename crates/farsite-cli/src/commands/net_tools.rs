//! Network, storage, virtual clock, WebSocket/SW, WCAG/WebAuthn, assert, and trace subcommands.

use super::{CliInterceptAction, CliInterceptStage};
use clap::{Args, Subcommand, ValueEnum};
use farsite_proto::{RegionId, SnapshotRef, StorageScope, WcagLevel};

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliStorageScope {
    Cookies,
    Local,
    Session,
    #[value(name = "indexeddb", alias = "idb")]
    IndexedDb,
    #[value(name = "cache", alias = "cache-storage")]
    CacheStorage,
}

impl From<CliStorageScope> for StorageScope {
    fn from(value: CliStorageScope) -> Self {
        match value {
            CliStorageScope::Cookies => Self::Cookies,
            CliStorageScope::Local => Self::Local,
            CliStorageScope::Session => Self::Session,
            CliStorageScope::IndexedDb => Self::IndexedDb,
            CliStorageScope::CacheStorage => Self::CacheStorage,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum StorageSubcommand {
    List,
    Get {
        key: String,
        store: Option<String>,
        record_key: Option<String>,
    },
    Inspect {
        name: String,
        item: Option<String>,
    },
    Put {
        database: String,
        store: String,
        key_or_value: String,
        value: Option<String>,
        #[arg(long)]
        key: Option<String>,
    },
    DeleteKey {
        database: String,
        store: String,
        key: String,
    },
    Set {
        key: String,
        value: String,
        /// Optional CHIPS partition top-level origin (`partitionKey`) for partitioned cookies
        #[arg(long = "partition-key")]
        partition_key: Option<String>,
    },
    Delete { key: String },
    Clear,
}

#[derive(Debug, Subcommand)]
pub enum ClockSubcommand {
    /// Freeze Date/timers at current time or an explicit ISO-8601 / epoch-ms timestamp
    Freeze { at: Option<String> },
    /// Set virtual clock to an explicit ISO-8601 or epoch-ms timestamp
    Set { at: String },
    /// Advance virtual clock by `ms` milliseconds, firing all due timers in order
    FastForward { ms: u64 },
    /// Deterministically step N animation frames (`requestAnimationFrame` + due timers) at `--fps`
    Step {
        #[arg(default_value_t = 1)]
        frames: u32,
        #[arg(long, default_value_t = 60)]
        fps: u32,
    },
    /// List pending scheduled timers (`id`, `kind`, `due_in_ms`)
    Pending,
    /// Jump directly to the next scheduled timer and fire it
    Next,
    /// Resume real wall-clock time
    Resume,
}

#[derive(Debug, Subcommand)]
pub enum WsSubcommand {
    List,
    Messages {
        #[arg(long)]
        id: Option<u64>,
        #[arg(long)]
        include_heartbeats: bool,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    Mock {
        url_pattern: String,
        #[arg(long)]
        message: String,
    },
    Send {
        #[arg(long)]
        id: Option<u64>,
        message: String,
    },
    Wait {
        #[arg(long = "match")]
        pattern: String,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliWcagLevel {
    Aa,
    Aaa,
}

impl From<CliWcagLevel> for WcagLevel {
    fn from(value: CliWcagLevel) -> Self {
        match value {
            CliWcagLevel::Aa => Self::Aa,
            CliWcagLevel::Aaa => Self::Aaa,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum WebAuthnSubcommand {
    Enable {
        #[arg(long, default_value = "ctap2")]
        protocol: String,
        #[arg(long, default_value = "internal")]
        transport: String,
        #[arg(long, default_value_t = true)]
        user_verified: bool,
    },
    AddCredential {
        #[arg(long)]
        rp_id: String,
        #[arg(long)]
        user_handle: String,
        #[arg(long)]
        private_key_b64: Option<String>,
        #[arg(long, default_value_t = 0)]
        sign_count: u32,
    },
    List,
    Clear,
}

#[derive(Debug, Subcommand)]
pub enum AssertSubcommand {
    Text {
        needle: String,
    },
    Url {
        pattern: String,
    },
    Visible {
        target: SnapshotRef,
    },
    Count {
        query: String,
        expected: usize,
    },
    A11y {
        #[arg(long, default_value_t = 0)]
        max_violations: usize,
        #[arg(long, value_enum, default_value_t = CliWcagLevel::Aa)]
        wcag: CliWcagLevel,
    },
    Snapshot {
        region: RegionId,
        baseline: String,
        #[arg(long)]
        update: bool,
    },
    Value {
        target: SnapshotRef,
        expected: String,
    },
    Attr {
        target: SnapshotRef,
        name: String,
        expected: Option<String>,
    },
    Css {
        target: SnapshotRef,
        property: String,
        expected: String,
    },
    Class {
        target: SnapshotRef,
        class_name: String,
        #[arg(long)]
        exact: bool,
    },
    Focused { target: SnapshotRef },
    Editable { target: SnapshotRef },
    TextRegex { pattern: String },
    Checked {
        target: SnapshotRef,
    },
    Enabled {
        target: SnapshotRef,
    },
    Title {
        pattern: String,
    },
    /// Assert Core Web Vitals stay within thresholds (`--lcp-ms`, `--cls`, `--inp-ms`, `--fcp-ms`, `--ttfb-ms`)
    Vitals {
        #[arg(long = "lcp-ms")]
        lcp_ms: Option<f64>,
        #[arg(long)]
        cls: Option<f64>,
        #[arg(long = "inp-ms")]
        inp_ms: Option<f64>,
        #[arg(long = "fcp-ms")]
        fcp_ms: Option<f64>,
        #[arg(long = "ttfb-ms")]
        ttfb_ms: Option<f64>,
    },
    /// Assert how many times an intercepted/mocked route pattern matched
    #[command(name = "route-hits")]
    RouteHits {
        url_pattern: String,
        expected: usize,
    },
    #[command(external_subcommand)]
    External(Vec<String>),
}

#[derive(Debug, Subcommand)]
pub enum TraceSubcommand {
    Start,
    Stop {
        out: String,
    },
    Inspect {
        path: String,
        #[arg(long)]
        failures: bool,
    },
    /// Render a self-contained offline HTML trace report from a saved trace JSON file
    View {
        path: String,
        #[arg(long)]
        out: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum SwSubcommand {
    List,
    Clear,
    Block {
        #[arg(long)]
        off: bool,
    },
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum NetSubcommand {
    List,
    /// Inspect full request/response headers and request body for a captured request ID
    Inspect {
        request_id: u64,
    },
    Body {
        request_id: u64,
    },
    Mock {
        url_pattern: String,
        #[arg(long, default_value_t = 200)]
        status: u16,
        #[arg(long, default_value = "")]
        body: String,
    },
    /// List active mock/intercept routes
    #[command(name = "route-list")]
    RouteList,
    /// Remove a matching route pattern (or clear all active routes if omitted)
    Unroute {
        url_pattern: Option<String>,
    },
    Curl {
        request_id: u64,
        #[arg(long)]
        include_auth: bool,
    },
    /// Replay a HAR 1.2 archive into session mocks with optional query-param stripping & PII scrubbing
    ReplayHar {
        path: String,
        #[arg(long = "ignore-params", value_delimiter = ',')]
        ignore_params: Vec<String>,
        #[arg(long)]
        scrub_pii: bool,
        #[arg(long)]
        strict: bool,
    },
    /// Manage extra HTTP headers applied to all session requests (auto-redacted in logs/HAR)
    Headers {
        #[command(subcommand)]
        op: NetHeadersSubcommand,
    },
    /// Dynamic network interception: request-stage (`abort`/`fulfill`/`continue`) or response-stage (`--stage response --patch-json/--replace-body`)
    #[command(alias = "route")]
    Intercept(RouteArgs),
    /// Show hit counts for intercepted/mocked route patterns
    #[command(name = "route-hits")]
    RouteHits {
        url_pattern: Option<String>,
    },
}

#[derive(Debug, Args)]
pub struct RouteArgs {
    pub url_pattern: String,
    #[arg(long, value_enum, default_value_t = CliInterceptAction::Fulfill)]
    pub action: CliInterceptAction,
    #[arg(long, value_enum, default_value_t = CliInterceptStage::Request)]
    pub stage: CliInterceptStage,
    #[arg(long, default_value_t = 200)]
    pub status: u16,
    #[arg(long, default_value = "")]
    pub body: String,
    /// RFC 7396 JSON Merge Patch applied to upstream response body when `--stage response`
    #[arg(long = "patch-json")]
    pub patch_json: Option<String>,
    /// Replace upstream response body string when `--stage response`
    #[arg(long = "replace-body")]
    pub replace_body: Option<String>,
    #[arg(long = "set-header")]
    pub set_headers: Vec<String>,
    #[arg(long = "delay-ms", default_value_t = 0)]
    pub delay_ms: u64,

    #[arg(long)]
    pub status_override: Option<u16>,
    #[arg(long)]
    pub times: Option<usize>,
    #[arg(long)]
    pub method: Option<String>,
    #[arg(long)]
    pub body_contains: Option<String>,
    #[arg(long)]
    pub body_file: Option<String>,
    #[arg(long)]
    pub rewrite_url: Option<String>,
    #[arg(long)]
    pub rewrite_method: Option<String>,
    #[arg(long)]
    pub rewrite_post_data: Option<String>,
    #[arg(long)]
    pub fallback: bool,
    #[arg(long)]
    pub strict_abort_unmatched: bool,
}

#[derive(Debug, Subcommand)]
pub enum NetHeadersSubcommand {
    List,
    Set {
        #[arg(required = true)]
        headers: Vec<String>,
    },
    Clear,
}

