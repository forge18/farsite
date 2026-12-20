//! Navigation, inspection, interaction, vault, emulation, and lifecycle subcommands.

use clap::{Args, Subcommand, ValueEnum};
use farsite_proto::{
    DialogAction, ExtractFormat, InterceptAction, InterceptStage, ReadFormat, RegionId,
    SnapshotRef, WaitElementState,
};

#[derive(Debug, Subcommand)]
pub enum SessionSubcommand {
    /// List all active isolated sessions and their open tab counts
    List {
        /// Filter sessions by owner tag
        #[arg(long)]
        owner: Option<String>,
    },
    /// Immediately close a session and release its tabs/browser contexts
    Close { name: Option<String> },
    /// Immediately close every active session and terminate managed browser processes
    #[command(name = "close-all")]
    CloseAll,
    /// Detach cleanly from a `--connect` external browser without terminating it
    Detach { name: Option<String> },
}

#[derive(Debug, Subcommand)]
pub enum FrameSubcommand {
    Switch { frame_id: u64 },
    Main,
    Current,
}

#[derive(Debug, Subcommand)]
pub enum GetSubcommand {
    Text { target: SnapshotRef },
    Html { target: SnapshotRef },
    Value { target: SnapshotRef },
    Attr { target: SnapshotRef, name: String },
    Box { target: SnapshotRef },
    Styles { target: SnapshotRef },
    Title,
    Url,
    Count { query: String },
}

#[derive(Debug, Subcommand)]
pub enum IsSubcommand {
    Visible { target: SnapshotRef },
    Enabled { target: SnapshotRef },
    Checked { target: SnapshotRef },
}

#[derive(Debug, Subcommand)]
pub enum MouseSubcommand {
    Click {
        x: f32,
        y: f32,
        #[arg(long, default_value = "left", value_parser = ["left", "right", "middle"])]
        button: String,
        #[arg(long = "count", default_value_t = 1, value_parser = clap::value_parser!(u8).range(1..))]
        count: u8,
        #[arg(long, value_delimiter = ',')]
        modifiers: Vec<String>,
    },
    Dblclick {
        x: f32,
        y: f32,
        #[arg(long, default_value = "left", value_parser = ["left", "right", "middle"])]
        button: String,
    },
    Move { x: f32, y: f32 },
    Down {
        #[arg(default_value = "left")]
        button: String,
    },
    Up {
        #[arg(default_value = "left")]
        button: String,
    },
    Wheel {
        #[arg(default_value_t = 0)]
        dx: i32,
        #[arg(default_value_t = 300)]
        dy: i32,
    },
}

#[derive(Debug, Subcommand)]
pub enum TouchSubcommand {
    Tap { x: f32, y: f32 },
    Pinch {
        x: f32,
        y: f32,
        #[arg(long)]
        start_distance: f32,
        #[arg(long)]
        end_distance: f32,
        #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u8).range(1..))]
        steps: u8,
        #[arg(long = "angle", default_value_t = 0.0, allow_negative_numbers = true)]
        angle_deg: f32,
    },
}

#[derive(Debug, Subcommand)]
pub enum FileChooserSubcommand {
    Set {
        #[arg(required = true)]
        paths: Vec<String>,
    },
    Clear,
    Status,
}

#[derive(Debug, Subcommand)]
pub enum CoverageSubcommand {
    Start {
        #[arg(long = "no-js")]
        no_js: bool,
        #[arg(long = "no-css")]
        no_css: bool,
    },
    Stop,
}

#[derive(Debug, Args)]
pub struct FindArgs {
    pub query: Option<String>,
    #[arg(long)]
    pub role: Option<String>,
    #[arg(long)]
    pub region: Option<RegionId>,
    #[arg(long)]
    pub label: Option<String>,
    #[arg(long)]
    pub placeholder: Option<String>,
    #[arg(long)]
    pub testid: Option<String>,
    #[arg(long)]
    pub alt: Option<String>,
    #[arg(long)]
    pub title: Option<String>,
    #[arg(long)]
    pub above: Option<SnapshotRef>,
    #[arg(long)]
    pub below: Option<SnapshotRef>,
    #[arg(long = "left-of")]
    pub left_of: Option<SnapshotRef>,
    #[arg(long = "right-of")]
    pub right_of: Option<SnapshotRef>,
    #[arg(long)]
    pub near: Option<SnapshotRef>,
    #[arg(long = "near-px")]
    pub near_px: Option<u32>,
    #[arg(long)]
    pub adaptive: Option<String>,
    #[arg(long)]
    pub css: Option<String>,
    #[arg(long = "no-pierce-shadow")]
    pub no_pierce_shadow: bool,
    #[arg(long)]
    pub xpath: Option<String>,
    #[arg(long)]
    pub has_text: Option<String>,
    #[arg(long)]
    pub has_not_text: Option<String>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub visible: Option<bool>,
    #[arg(long)]
    pub exact: bool,
    #[arg(long)]
    pub strict: bool,
    #[arg(long, allow_negative_numbers = true, conflicts_with_all = ["first", "last"])]
    pub nth: Option<i32>,
    #[arg(long, conflicts_with = "last")]
    pub first: bool,
    #[arg(long)]
    pub last: bool,
    #[arg(long, alias = "all-nodes")]
    pub include_non_interactive: bool,
    #[arg(long)]
    pub level: Option<u8>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub checked: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub pressed: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub expanded: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub disabled: Option<bool>,
    #[arg(long, num_args = 0..=1, default_missing_value = "true", require_equals = true)]
    pub selected: Option<bool>,
    #[arg(long)]
    pub name: Option<String>,
    #[arg(long, default_value_t = 8)]
    pub limit: usize,
}

#[derive(Debug, Args)]
pub struct EmulateArgs {
    /// Named device preset (e.g. `iPhone 15`, `Pixel 8`, `iPad Air`, `Desktop Safari`)
    #[arg(long)]
    pub device: Option<String>,
    #[arg(long)]
    pub viewport: Option<String>,
    #[arg(long)]
    pub dpr: Option<f32>,
    #[arg(long)]
    pub mobile: Option<bool>,
    #[arg(long)]
    pub touch: Option<bool>,
    #[arg(long)]
    pub landscape: Option<bool>,
    #[arg(long)]
    pub color_scheme: Option<String>,
    #[arg(long)]
    pub reduced_motion: Option<bool>,
    #[arg(long)]
    pub throttle: Option<String>,
    #[arg(long)]
    pub ua: Option<String>,
    #[arg(long)]
    pub locale: Option<String>,
    #[arg(long)]
    pub tz: Option<String>,
    #[arg(long)]
    pub geo: Option<String>,
    #[arg(long)]
    pub offline: Option<bool>,
    #[arg(long = "contrast")]
    pub prefers_contrast: Option<String>,
    #[arg(long = "forced-colors")]
    pub forced_colors: Option<String>,
    #[arg(long = "clear-permissions")]
    pub clear_permissions: bool,
    #[arg(long)]
    pub media: Option<String>,
    #[arg(long = "cpu-throttle")]
    pub cpu_throttle: Option<f32>,
}

#[derive(Debug, Subcommand)]
pub enum ExtensionSubcommand {
    /// List loaded browser extension service workers and background pages
    List,
    /// Evaluate JavaScript inside a Chrome MV3 extension service worker / background page
    Eval {
        /// Expression to evaluate
        expr: String,
        /// Optional extension ID or target ID prefix (defaults to first extension target)
        #[arg(long)]
        target: Option<String>,
    },
    /// Open a Chrome extension popup page (`chrome-extension://<id>/<path>`) in the active session
    #[command(name = "open-popup")]
    OpenPopup {
        /// Extension ID (32-char Chrome extension ID)
        extension_id: String,
        /// Popup HTML path inside the extension (default `popup.html`)
        #[arg(long)]
        path: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum VaultSubcommand {
    Set {
        name: String,
        value: String,
        /// Bind secret to an origin (e.g. `https://app.example.com`); fill fails closed on other origins
        #[arg(long)]
        origin: Option<String>,
    },
    /// Store an RFC 6238 TOTP Base32 secret encrypted in the local vault
    #[command(name = "set-totp")]
    SetTotp {
        name: String,
        secret: String,
        #[arg(long, default_value_t = 6)]
        digits: u32,
        #[arg(long, default_value_t = 30)]
        period: u64,
        /// Bind TOTP secret to an origin (e.g. `https://app.example.com`); fill-totp fails closed on other origins
        #[arg(long)]
        origin: Option<String>,
    },
    List,
    Delete { name: String },
    Fill { name: String, target: SnapshotRef },
    /// Compute live 2FA TOTP code from vault and fill directly into target input
    #[command(name = "fill-totp")]
    FillTotp { name: String, target: SnapshotRef },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliInterceptStage {
    Request,
    Response,
}

impl From<CliInterceptStage> for InterceptStage {
    fn from(value: CliInterceptStage) -> Self {
        match value {
            CliInterceptStage::Request => Self::Request,
            CliInterceptStage::Response => Self::Response,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliReadFormat {
    Md,
    Text,
    Json,
}

impl From<CliReadFormat> for ReadFormat {
    fn from(value: CliReadFormat) -> Self {
        match value {
            CliReadFormat::Md => Self::Md,
            CliReadFormat::Text => Self::Text,
            CliReadFormat::Json => Self::Json,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum WindowSubcommand {
    Get,
    Maximize,
    Minimize,
    Fullscreen,
    Restore,
    Rect {
        #[arg(long)]
        x: Option<i32>,
        #[arg(long)]
        y: Option<i32>,
        #[arg(long)]
        width: Option<u32>,
        #[arg(long)]
        height: Option<u32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliSkillTarget {
    Claude,
    Codex,
    Agents,
    All,
}

#[derive(Debug, Subcommand)]
pub enum SkillSubcommand {
    /// Print the embedded `SKILL.md` teaching coding agents how to use `farsite` via CLI
    Print,
    /// Install the embedded `SKILL.md` into agent skill directories (`claude`, `codex`, `agents`, or `all`)
    Install {
        #[arg(long, value_enum, default_value_t = CliSkillTarget::Agents)]
        target: CliSkillTarget,
        /// Optional custom destination directory override
        #[arg(long)]
        dir: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum InitScriptSubcommand {
    /// Add a JS snippet or `@file.js` to run before page scripts on every navigation
    Add { script: String },
    List,
    Clear,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliInterceptAction {
    Fulfill,
    Abort,
    Continue,
}

impl From<CliInterceptAction> for InterceptAction {
    fn from(value: CliInterceptAction) -> Self {
        match value {
            CliInterceptAction::Fulfill => Self::Fulfill,
            CliInterceptAction::Abort => Self::Abort,
            CliInterceptAction::Continue => Self::Continue,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum DaemonSubcommand {
    /// Show daemon PID, uptime, live RSS, active sessions, and child browser PIDs
    Status,
    /// Gracefully stop the daemon and all child browser processes
    Stop,
    /// Tail the rotating daemon log file
    Logs {
        /// Number of recent lines to return (default 100)
        #[arg(long)]
        lines: Option<usize>,
    },
    /// Stop accepting new sessions and wait for active sessions to close before exiting
    Drain {
        /// Maximum time in ms to wait for active sessions (default 30000)
        #[arg(long = "timeout-ms")]
        timeout_ms: Option<u64>,
    },
    /// Run the daemon process in the foreground (used internally by auto-start)
    #[command(hide = true)]
    Run,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub enum CliRecipeExportFormat {
    #[default]
    Json,
    Shell,
    Playwright,
}

impl From<CliRecipeExportFormat> for farsite_proto::RecipeExportFormat {
    fn from(value: CliRecipeExportFormat) -> Self {
        match value {
            CliRecipeExportFormat::Json => Self::Json,
            CliRecipeExportFormat::Shell => Self::Shell,
            CliRecipeExportFormat::Playwright => Self::Playwright,
        }
    }
}

#[derive(Debug, Args)]
pub struct ExportArgs {
    #[arg(long)]
    pub recipe: String,
    /// Export format: `json` (replayable recipe), `shell` (bash CLI script), or `playwright` (TypeScript test)
    #[arg(long, value_enum, default_value_t = CliRecipeExportFormat::Json)]
    pub format: CliRecipeExportFormat,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliExtractFormat {
    Md,
    Json,
    Table,
    Csv,
    Jsonl,
}

impl From<CliExtractFormat> for ExtractFormat {
    fn from(value: CliExtractFormat) -> Self {
        match value {
            CliExtractFormat::Md => Self::Md,
            CliExtractFormat::Json => Self::Json,
            CliExtractFormat::Table => Self::Table,
            CliExtractFormat::Csv => Self::Csv,
            CliExtractFormat::Jsonl => Self::Jsonl,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub enum CliExportFormat {
    #[default]
    Auto,
    Jsonl,
    Csv,
    Json,
}

impl From<CliExportFormat> for farsite_proto::ExportFormat {
    fn from(value: CliExportFormat) -> Self {
        match value {
            CliExportFormat::Auto => Self::Auto,
            CliExportFormat::Jsonl => Self::Jsonl,
            CliExportFormat::Csv => Self::Csv,
            CliExportFormat::Json => Self::Json,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum CassetteSubcommand {
    /// Start recording session HTTP/GraphQL exchanges to a cassette file
    Record { path: String },
    /// Stop recording and flush scrubbed cassette entries to disk
    Stop,
    /// Replay recorded HTTP/GraphQL responses offline (`--passthrough` disables strict abort)
    Replay {
        path: String,
        /// Allow unrecorded requests to pass through instead of aborting offline
        #[arg(long)]
        passthrough: bool,
    },
    /// Show active cassette recording/replay status and unmatched requests
    Status,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliDialogAction {
    Accept,
    Dismiss,
}

impl From<CliDialogAction> for DialogAction {
    fn from(value: CliDialogAction) -> Self {
        match value {
            CliDialogAction::Accept => Self::Accept,
            CliDialogAction::Dismiss => Self::Dismiss,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum ApiSubcommand {
    List,
    Call {
        id: u64,
        #[arg(long)]
        data: Option<String>,
        #[arg(long = "assert")]
        assertions: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum EnvSubcommand {
    List,
    Get { key: String },
    Set { key: String, value: String },
    Clear,
    Load { path: String },
}

#[derive(Debug, Subcommand)]
pub enum StorageStateSubcommand {
    Save {
        path: String,
        /// Encrypt saved storage state with the local Vault key
        #[arg(long)]
        encrypt: bool,
    },
    Load { path: String },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliWaitState {
    Visible,
    Hidden,
    Detached,
}

impl From<CliWaitState> for WaitElementState {
    fn from(value: CliWaitState) -> Self {
        match value {
            CliWaitState::Visible => Self::Visible,
            CliWaitState::Hidden => Self::Hidden,
            CliWaitState::Detached => Self::Detached,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum TabSubcommand {
    List,
    New { url: String },
    Switch { tab: u64 },
    Close { tab: Option<u64> },
}

#[derive(Debug, Subcommand)]
pub enum DownloadSubcommand {
    List,
    Get {
        target: SnapshotRef,
        #[arg(long)]
        out: Option<String>,
    },
    /// Wait for the next download triggered by any action (form submit, redirect, or eval)
    Wait {
        #[arg(long)]
        out: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ClipboardSubcommand {
    Read,
    Write { text: String },
    Copy,
    Paste,
}

#[derive(Debug, Subcommand)]
pub enum ActSubcommand {
    /// Click element center, or a canvas/element-relative coordinate with `--x` and `--y`
    Click {
        #[arg(long)]
        x: Option<f32>,
        #[arg(long)]
        y: Option<f32>,
        #[arg(long, value_delimiter = ',')]
        modifiers: Vec<String>,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        trial: bool,
        #[arg(long, value_parser = ["left", "right", "middle"])]
        button: Option<String>,
        #[arg(long, value_parser = clap::value_parser!(u8).range(1..))]
        click_count: Option<u8>,
    },
    /// Double-click an element
    Dblclick,
    /// Right-click an element (context menu)
    Rightclick,
    /// Move pointer over an element to reveal hover menus/tooltips
    Hover,
    /// Move keyboard focus to an element
    Focus,
    /// Remove keyboard focus from an element
    Blur,
    /// Idempotently check a checkbox/radio control
    Check,
    /// Idempotently uncheck a checkbox control
    Uncheck,
    /// Drag inside an element/canvas from `(from_x, from_y)` to `(to_x, to_y)` relative to its top-left
    Drag {
        #[arg(long, default_value_t = 0.0)]
        from_x: f32,
        #[arg(long, default_value_t = 0.0)]
        from_y: f32,
        #[arg(long)]
        to_x: f32,
        #[arg(long)]
        to_y: f32,
        #[arg(long, default_value_t = 8)]
        steps: u8,
    },
    /// Drag this element onto another snapshot-qualified element ref
    DragTo { target: SnapshotRef },
    /// Dispatch a trusted touch tap (`touchstart` -> `touchend`)
    Tap,
    /// Dispatch a trusted touch swipe gesture (`touchstart` -> `touchmove` -> `touchend`)
    Swipe {
        #[arg(long, default_value_t = -200, allow_hyphen_values = true)]
        dx: i32,
        #[arg(long, default_value_t = 0, allow_hyphen_values = true)]
        dy: i32,
        #[arg(long, default_value_t = 8)]
        steps: u8,
    },
    Type {
        text: String,
        #[arg(long)]
        clear: bool,
    },
    /// Focus element and press a key or chord (e.g. `Enter`, `Control+a`)
    Press { key: String },
    /// Focus element and hold a key down
    Keydown { key: String },
    /// Focus element and release a key
    Keyup { key: String },
    Select {
        #[arg(required = true, value_name = "VALUE")]
        values: Vec<String>,
    },
    Scroll {
        #[arg(long, default_value_t = 0)]
        dx: i32,
        #[arg(long, default_value_t = 400)]
        dy: i32,
    },
    Upload {
        #[arg(required = true)]
        paths: Vec<String>,
    },
}


#[derive(Debug, Subcommand)]
pub enum VideoSubcommand {
    Start {
        path: String,
        #[arg(long, value_delimiter = ',')]
        mask: Vec<SnapshotRef>,
    },
    Stop,
    Status,
}

#[derive(Debug, Subcommand)]
pub enum MediaSubcommand {
    List,
    Play { target: SnapshotRef },
    Pause { target: SnapshotRef },
    Seek { target: SnapshotRef, value: f64 },
    Mute {
        target: SnapshotRef,
        #[arg(default_value = "true", action = clap::ArgAction::Set)]
        value: bool,
    },
    Volume { target: SnapshotRef, value: f64 },
    Rate {
        target: SnapshotRef,
        #[arg(allow_negative_numbers = true)]
        value: f64,
    },
}
