//! Top-level CLI grammar (`Cli` and `Commands`), re-exporting domain subcommand modules.

mod nav_inspect;
mod net_tools;

pub use nav_inspect::*;
pub use net_tools::*;

use clap::{Args, Parser, Subcommand, ValueEnum};
use farsite_proto::{
    BrowserProfile, EngineKind, FilmstripStart, RegionId, ShotFormat, SnapshotRef,
};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "farsite-web",
    version,
    about = "Agent-first Rust browser with native semantic perception, diffs, and caching"
)]
pub struct Cli {
    /// Isolated session namespace (separate cookies, storage, tabs)
    #[arg(long, global = true)]
    pub session: Option<String>,

    /// Custom local daemon socket path (overrides FARSITE_SOCKET)
    #[arg(long, global = true)]
    pub socket: Option<PathBuf>,

    /// Browser execution engine (`chrome`, `firefox`, or `webkit`)
    #[arg(long, global = true, value_enum)]
    pub engine: Option<CliEngineKind>,

    /// Browser emulation profile (`chrome`, `firefox`, `webkit`)
    #[arg(long, global = true, value_enum)]
    pub profile: Option<CliBrowserProfile>,

    /// Built-in device descriptor preset (e.g. `desktop-chrome`, `iphone-15`, `pixel-8`, `ipad-pro`, `galaxy-tab`)
    #[arg(long, global = true)]
    pub device: Option<String>,

    /// Orient mobile/tablet viewport in landscape mode (swaps width/height & screen.orientation)
    #[arg(long, global = true)]
    pub landscape: bool,

    /// Emit machine-readable JSON instead of compact text
    #[arg(long, global = true)]
    pub json: bool,

    /// Comma-separated JSON field projection (e.g. `--fields ref,name,score`)
    #[arg(long, global = true, value_delimiter = ',')]
    pub fields: Vec<String>,

    /// Preview mutations without executing side effects
    #[arg(long, global = true)]
    pub dry_run: bool,

    /// Gate destructive clicks and POST/PUT/PATCH/DELETE requests
    #[arg(long, global = true)]
    pub confirm_writes: bool,

    /// Automatically dismiss cookie banners and blocking overlays
    #[arg(long, global = true)]
    pub clear_overlays: bool,

    /// Mask untrusted/UGC text & strip hidden prompt-injection elements (UCM)
    #[arg(
        long = "mask-untrusted",
        global = true,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true
    )]
    pub mask_untrusted: Option<bool>,

    /// Allowlist HTTP origin or wildcard host (repeatable; ceLLMate capability policy)
    #[arg(long = "allow-origin", global = true)]
    pub allow_origins: Vec<String>,

    /// Blocklist HTTP origin or wildcard host (repeatable; ceLLMate capability policy)
    #[arg(long = "block-origin", global = true)]
    pub block_origins: Vec<String>,

    /// Block all non-idempotent HTTP methods (POST/PUT/PATCH/DELETE) at the HTTP layer
    #[arg(long, global = true)]
    pub read_only_http: bool,

    /// Load an unpacked browser extension directory (repeatable; opt-in on `--engine chrome`)
    #[arg(long = "extension", global = true)]
    pub extensions: Vec<String>,

    /// Feed a 16-bit PCM WAV file into Chrome's fake microphone (`getUserMedia` / voice input)
    #[arg(long = "fake-audio", global = true)]
    pub fake_audio: Option<String>,

    /// Feed a Y4M/MJPEG video file into Chrome's fake camera (`getUserMedia` video) or enable fake streams on Firefox
    #[arg(long = "fake-video", global = true)]
    pub fake_video: Option<String>,

    /// Attach an optimized inline screenshot to the command response
    #[arg(long = "shot", global = true)]
    pub shot: bool,

    /// Capture a bounded timed filmstrip (works on `shot`, `open`, `act`, `eval`)
    #[arg(long = "filmstrip", global = true)]
    pub filmstrip: bool,

    /// When to start filmstrip capture: `before` (pre-action frame) or delay in ms (default `0`)
    #[arg(long = "shot-start", global = true, default_value = "0")]
    pub shot_start: FilmstripStart,

    /// Total filmstrip capture window in ms (default `1000`, hard cap `10000`)
    #[arg(long = "shot-duration", global = true)]
    pub shot_duration: Option<u64>,

    /// Interval between filmstrip frames in ms (default `250`, floor `50`, max 12 frames)
    #[arg(long = "shot-interval", global = true)]
    pub shot_interval: Option<u64>,

    /// Save inline `--shot` or `--filmstrip` output to a file path
    #[arg(long = "shot-out", global = true)]
    pub shot_out: Option<String>,

    /// Capture browser audio, speechSynthesis, and captions inline during an action
    #[arg(long = "listen", global = true)]
    pub listen: bool,

    /// Listen capture duration in ms (default `2000`, hard cap `30000`)
    #[arg(long = "listen-duration", global = true)]
    pub listen_duration: Option<u64>,

    /// Save captured browser audio as a 16 kHz mono WAV file
    #[arg(long = "listen-out", global = true)]
    pub listen_out: Option<String>,

    /// Run local STT (`whisper-cli`/`whisper`/`mlx_whisper` or `--transcribe-cmd`) on recorded WAV audio
    #[arg(long = "transcribe", global = true)]
    pub transcribe: bool,

    /// Custom shell command for STT transcription (`{wav}` is replaced with the WAV path)
    #[arg(long = "transcribe-cmd", global = true)]
    pub transcribe_cmd: Option<String>,

    /// Enterprise HTTP/SOCKS5 proxy URL (e.g. `http://user:pass@proxy:8080`)
    #[arg(long = "proxy", global = true)]
    pub proxy: Option<String>,

    /// Comma-separated hostnames bypassing `--proxy` (repeatable)
    #[arg(long = "proxy-bypass", global = true, value_delimiter = ',')]
    pub proxy_bypass: Vec<String>,

    /// HTTP Basic authentication credentials (`user:pass`), auto-redacted from logs/HAR
    #[arg(long = "http-auth", global = true)]
    pub http_auth: Option<String>,

    /// PEM client certificate path, optionally HTTPS_ORIGIN=PATH
    #[arg(long, global = true)]
    pub client_cert: Option<String>,

    /// PEM client private key path
    #[arg(long, global = true, requires = "client_cert")]
    pub client_key: Option<String>,

    /// Ignore self-signed or invalid TLS certificates (staging/dev environments)
    #[arg(
        long = "ignore-https-errors",
        global = true,
        num_args = 0..=1,
        default_missing_value = "true",
        require_equals = true
    )]
    pub ignore_https_errors: Option<bool>,

    /// Preload cookies & storage from a saved storage-state JSON file on `open`
    #[arg(long = "storage-state", global = true)]
    pub state_path: Option<String>,

    /// Grant browser permissions on open or emulate (repeatable, e.g. `--grant geolocation`)
    #[arg(long = "grant", global = true)]
    pub grant_permissions: Vec<String>,

    /// Attach to an existing running Chromium CDP browser (`ws://...` or `http://127.0.0.1:9222`)
    #[arg(long = "connect", global = true)]
    pub connect: Option<String>,

    /// Persistent browser profile directory (OS-normalized, lockfile-guarded)
    #[arg(long = "profile-dir", global = true)]
    pub profile_dir: Option<String>,

    /// Scope `eval` / `wait` / `extract` to a stitched child frame index (from `farsite frames`)
    #[arg(long = "frame", global = true)]
    pub frame: Option<u64>,

    /// Inline postcondition assertion checked immediately after an action (repeatable, e.g. `url~/done`, `text~Saved`, `!text~Error`, `net-ok:/api`)
    #[arg(long = "expect", global = true)]
    pub expect: Vec<String>,

    /// Request deadline in milliseconds (0 disables the deadline)
    #[arg(long, global = true)]
    pub timeout: Option<u64>,

    /// Optional owner tag for multi-agent session attribution
    #[arg(long, global = true)]
    pub owner: Option<String>,

    /// Maximum response output size in bytes (truncates deterministically with continuation cursor)
    #[arg(long = "max-bytes", global = true)]
    pub max_bytes: Option<usize>,

    /// Continuation byte offset returned by a previous `--max-bytes` truncated output
    #[arg(long, global = true)]
    pub cursor: Option<usize>,

    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Clone, Copy, Default, ValueEnum)]
pub enum CliEngineKind {
    #[default]
    Chrome,
    Firefox,
    Webkit,
}

impl From<CliEngineKind> for EngineKind {
    fn from(value: CliEngineKind) -> Self {
        match value {
            CliEngineKind::Chrome => Self::Chrome,
            CliEngineKind::Firefox => Self::Firefox,
            CliEngineKind::Webkit => Self::Webkit,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliBrowserProfile {
    Chrome,
    Firefox,
    Webkit,
}

impl From<CliBrowserProfile> for BrowserProfile {
    fn from(value: CliBrowserProfile) -> Self {
        match value {
            CliBrowserProfile::Chrome => Self::Chrome,
            CliBrowserProfile::Firefox => Self::Firefox,
            CliBrowserProfile::Webkit => Self::Webkit,
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum CliShotFormat {
    Png,
    Jpeg,
    Webp,
}

impl From<CliShotFormat> for ShotFormat {
    fn from(value: CliShotFormat) -> Self {
        match value {
            CliShotFormat::Png => Self::Png,
            CliShotFormat::Jpeg => Self::Jpeg,
            CliShotFormat::Webp => Self::Webp,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Open a URL in the current session
    Open {
        url: String,
        /// Attach a bare chromeless viewport window on launch
        #[arg(long)]
        headed: bool,
        /// Preload cookies & storage from a saved storage-state JSON file
        #[arg(long = "state")]
        state: Option<String>,
    },
    /// Navigate the active tab in place to a URL without opening a new tab
    Goto { url: String },
    /// Navigate back in tab history
    Back,
    /// Navigate forward in tab history
    Forward,
    /// Reload the active tab
    Reload,
    /// List open tabs in the session
    Tabs,
    /// Manage session tabs (`tab list|new <url>|switch <id>|close [id]`)
    Tab {
        #[command(subcommand)]
        op: TabSubcommand,
    },
    /// Attach a bare chromeless viewport window to a live tab
    Attach { tab: u64 },
    /// Detach the viewport window from a live tab (keeps tab running headless)
    Detach { tab: u64 },
    /// Return top-level semantic region skeleton
    Map,
    /// Expand actionable controls inside a region (e.g. r1)
    Zoom { region: RegionId },
    /// Task-scoped programmatic DOM pruning, semantic & spatial locators, adaptive self-healing, or shadow-piercing CSS/XPath
    Find(Box<FindArgs>),
    /// List all stitched frames (`frame_id`, `url`, offset) in the active tab
    Frames,
    /// Stateful iframe switching (`frame switch <id> | main | current`)
    Frame {
        #[command(subcommand)]
        op: FrameSubcommand,
    },
    /// Single-value element/page getter (`get text|html|value|attr|box|styles|title|url|count`)
    Get {
        #[command(subcommand)]
        op: GetSubcommand,
    },
    /// Boolean element state checks (`is visible|enabled|checked <ref>`)
    Is {
        #[command(subcommand)]
        op: IsSubcommand,
    },
    /// Low-level ref-less mouse control (`mouse move|down|up|wheel|click|dblclick`)
    Mouse {
        #[command(subcommand)]
        op: MouseSubcommand,
    },
    /// Dispatch viewport-relative touch gestures
    Touch {
        #[command(subcommand)]
        op: TouchSubcommand,
    },
    /// Configure the next file chooser selection
    FileChooser {
        #[command(subcommand)]
        op: FileChooserSubcommand,
    },
    /// Inspect the live DOM tree
    Tree,
    /// Scroll the viewport (`scroll down|up|left|right [px]`)
    Scroll {
        direction: String,
        #[arg(default_value_t = 500)]
        amount: i32,
        /// Optional inner scrollable container ref (for virtualized lists, tables, or sidebars)
        #[arg(long = "ref")]
        target: Option<SnapshotRef>,
    },
    /// Scroll a specific element ref into the viewport
    #[command(name = "scrollintoview", alias = "scroll-into-view")]
    ScrollIntoView { target: SnapshotRef },
    /// Type text directly into the currently focused element (without needing a ref)
    Type { text: String },
    /// Replace page HTML content directly without a server (`page.setContent`)
    #[command(name = "set-content")]
    SetContent { html: String },
    /// Inject a `<style>` tag from `--content` or `--path` (`page.addStyleTag`)
    #[command(name = "add-style-tag")]
    AddStyleTag {
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        path: Option<String>,
    },
    /// Inject a `<script>` tag from `--content` or `--path` (`page.addScriptTag`)
    #[command(name = "add-script-tag")]
    AddScriptTag {
        #[arg(long)]
        content: Option<String>,
        #[arg(long)]
        path: Option<String>,
    },
    /// Visually highlight an element ref on the page for debugging
    Highlight { target: SnapshotRef },
    /// JS & CSS code coverage (`coverage start|stop`)
    Coverage {
        #[command(subcommand)]
        op: CoverageSubcommand,
    },
    /// Encrypted local credential vault (`vault set|list|delete|fill`)
    Vault {
        #[command(subcommand)]
        op: VaultSubcommand,
    },
    /// Manage scripts injected before every document load (`init-script add|list|clear`)
    InitScript {
        #[command(subcommand)]
        op: InitScriptSubcommand,
    },
    /// Execute a pipeline of commands in a single IPC round-trip (JSONL or CLI lines from `--file` or stdin)
    Batch {
        #[arg(long)]
        file: Option<String>,
        /// Continue executing remaining steps after a step fails
        #[arg(long = "continue-on-error")]
        continue_on_error: bool,
    },
    /// Batched multi-slice read in one IPC round-trip (e.g. `--include map,net:failed,console:error`)
    Query {
        #[arg(long, value_delimiter = ',', required = true)]
        include: Vec<String>,
    },
    /// Perform a trusted native action on a snapshot-qualified ref (e.g. @g4:e12)
    Act(Box<ActArgs>),
    /// Send a key or chord to the active focus (e.g. `Enter`, `Tab`, `Control+a`)
    Press { key: String },
    /// Hold a key down on the active focus
    Keydown { key: String },
    /// Release a held key on the active focus
    Keyup { key: String },
    /// Wait for element state, URL, text, JS predicate, or network idle (supports `--any` racing)
    Wait(Box<WaitArgs>),
    /// Trigger or inspect content-aware file downloads (`download list|get <ref> [--out <path>]`)
    Download {
        #[command(subcommand)]
        op: DownloadSubcommand,
    },
    /// Read, write, copy, or paste via the session-isolated virtual clipboard
    Clipboard {
        #[command(subcommand)]
        op: ClipboardSubcommand,
    },
    /// Fill multiple fields in a form region (key=value pairs)
    Fill {
        form: RegionId,
        #[arg(required = true, value_name = "KEY=VALUE")]
        assignments: Vec<String>,
    },
    /// Type into an async combobox/typeahead and pick the matching option
    Pick { target: SnapshotRef, value: String },
    /// Set a date picker control to an ISO date (YYYY-MM-DD)
    SetDate { target: SnapshotRef, iso_date: String },
    /// Extract structured content from a region
    Extract(Box<ExtractArgs>),
    /// Collect items from a paginated or virtualized list region
    Collect(Box<CollectArgs>),
    /// Inspect or mock network traffic
    Net(Box<NetArgs>),
    /// Register a network interception route
    Route(Box<RouteArgs>),
    /// Scan loaded page scripts and bundles via oxc_parser for endpoints, routes, and GraphQL ops
    ScanJs {
        #[arg(long)]
        endpoints: bool,
        #[arg(long)]
        routes: bool,
        #[arg(long)]
        graphql: bool,
    },
    /// Hybrid UI + Shadow-API discovery and direct authenticated invocation
    Api {
        #[command(subcommand)]
        op: ApiSubcommand,
    },
    /// Send an authenticated ad-hoc HTTP request reusing live session cookies, env vars, and HttpPolicy
    Req(Box<ReqArgs>),
    /// Manage session-scoped {{var}} environment variables (never saved into recipes)
    Env {
        #[command(subcommand)]
        op: Option<EnvSubcommand>,
    },
    /// DevTools Elements/Styles inspector for a single node
    Dom {
        target: SnapshotRef,
        #[arg(long)]
        styles: bool,
        #[arg(long)]
        html: bool,
        #[arg(long)]
        listeners: bool,
    },
    /// Console REPL: evaluate JS in the active tab's runtime (inline expression, `--file <path>`, or `-` for stdin)
    Eval {
        expression: Option<String>,
        #[arg(long)]
        file: Option<String>,
    },
    /// Send a raw Chrome DevTools Protocol command
    Cdp {
        method: String,
        params: Option<String>,
    },
    /// Send a raw WebDriver BiDi command
    Bidi {
        method: String,
        params: Option<String>,
    },
    /// List browser workers
    Workers,
    /// Evaluate JavaScript in a worker
    WorkerEval { worker_id: String, expr: String },
    /// Inspect, evaluate in, or open popups for loaded Chrome MV3 extensions (`extension list|eval|open-popup`)
    Extension {
        #[command(subcommand)]
        op: ExtensionSubcommand,
    },
    /// Application panel: inspect, set, or clear cookies and Web Storage
    Storage {
        #[arg(value_enum)]
        scope: CliStorageScope,
        #[command(subcommand)]
        op: Option<StorageSubcommand>,
    },
    /// Save or load session Web Storage state JSON
    StorageState {
        #[command(subcommand)]
        op: StorageStateSubcommand,
    },
    /// Emulate viewport, DPR, mobile/touch, orientation, color-scheme, motion, throttling, UA, locale, tz, geo, or offline
    Emulate(Box<EmulateArgs>),
    /// Configure handling of JS alert/confirm/prompt dialogs
    Dialog {
        #[arg(value_enum)]
        action: CliDialogAction,
        #[arg(long)]
        prompt: Option<String>,
    },
    /// Emit a synthetic Web Speech API (`SpeechRecognition`) transcript (and optional PCM WAV)
    Speech(Box<SpeechArgs>),
    /// Listen to browser audio (Web Audio, <audio>/<video>, WebRTC, speechSynthesis, captions)
    Listen {
        /// Capture duration in ms (default `2000`, hard cap `30000`)
        #[arg(long)]
        duration: Option<u64>,
        /// Save recorded 16 kHz mono WAV audio to path
        #[arg(long)]
        out: Option<String>,
        /// Return recorded WAV as base64 data URI
        #[arg(long)]
        base64: bool,
    },
    /// Show DOM node count, style/layout timings, RAM usage, and active timers/fetches
    Perf,
    /// Report Core Web Vitals (`LCP`, `CLS`, `INP`, `FCP`, `TTFB`) with Good/Poor grades
    Vitals,
    /// Extract clean Readability main content from the active page (`md`, `text`, or `json`)
    Read {
        #[arg(long, value_enum, default_value_t = CliReadFormat::Md)]
        format: CliReadFormat,
    },
    /// Extract page links with optional broken-link HEAD checks and `sitemap.xml` discovery
    Links {
        #[arg(long = "same-origin")]
        same_origin: bool,
        #[arg(long = "check-broken")]
        check_broken: bool,
        #[arg(long = "sitemap")]
        include_sitemap: bool,
    },
    /// Audit security headers (CSP, HSTS, XFO, nosniff), mixed content, CORS, and cookie flags
    #[command(name = "audit-security")]
    AuditSecurity,
    /// Token-free UI layout audit (overflow, clipped text, overlapping interactive targets, broken images/fonts, contrast)
    #[command(name = "audit-ui")]
    AuditUi {
        /// Skip WCAG contrast checks
        #[arg(long = "no-contrast")]
        no_contrast: bool,
    },
    /// Human-in-the-loop handoff: open current session headed until gate/login clears, then return control
    Handoff(Box<HandoffArgs>),
    /// GraphQL-aware offline network cassette (`cassette record|stop|replay|status`)
    Cassette {
        #[command(subcommand)]
        op: CassetteSubcommand,
    },
    /// Inspect JS heap, DOM node count, event listeners, and detached-DOM leaks (supports baseline diffs)
    Memory {
        #[arg(long = "set-baseline")]
        set_baseline: bool,
        #[arg(long = "diff-baseline")]
        diff_baseline: bool,
    },
    /// Politely crawl multiple pages (respecting `robots.txt` and `HttpPolicy`) into clean Readability content
    Crawl(Box<CrawlArgs>),
    /// Manage OS browser window state (`window get|maximize|minimize|fullscreen|restore|rect`)
    Window {
        #[command(subcommand)]
        op: WindowSubcommand,
    },
    /// Show console logs, uncaught JS errors, and failed fetches
    Diag,
    /// Stream recent console, network, and error events from the active tab
    Tail(Box<TailArgs>),
    /// List live attachable CDP targets (Electron/CEF/WebView2/Qt/Android/MAUI/extension windows)
    Targets,
    /// Attach to an existing open CDP target window/webview instead of creating a new tab
    #[command(name = "attach-target", alias = "connect-target")]
    AttachTarget {
        /// Optional exact target ID or ID prefix (from `farsite targets`)
        target: Option<String>,
        /// Substring match against target URL or window title
        #[arg(long = "url-match", alias = "url")]
        url_match: Option<String>,
    },
    /// Inspect web canvas/WebGL/SVG scenes (custom `__farsiteScene`, Phaser, Three.js, PixiJS, D3/SVG)
    Scene {
        /// Optional target `<canvas>` or `<svg>` ref
        target: Option<SnapshotRef>,
        #[arg(long, default_value_t = 64)]
        limit: usize,
    },
    /// Lazy-render an optimized screenshot or change-triggered filmstrip
    Shot(Box<ShotArgs>),
    /// Record video of the active tab
    Video {
        #[command(subcommand)]
        op: VideoSubcommand,
    },
    /// Inspect and control HTML audio and video elements
    Media {
        #[command(subcommand)]
        op: MediaSubcommand,
    },
    /// Perceptual visual diff against a baseline screenshot, mapped back to @g:e refs
    DiffShot(Box<DiffShotArgs>),
    /// Bidirectional visual/spatial probe: micro-crop candidate refs, reverse hit-test `--at x,y`, or query `--box x,y,w,h`
    Probe(Box<ProbeArgs>),
    /// Export page to PDF across Chrome, Firefox, and WebKit
    Pdf(Box<PdfArgs>),
    /// Export captured session network history as HAR 1.2 JSON
    /// Export captured network history as a HAR 1.2 archive (optional `--scrub-pii`)
    Har {
        path: String,
        #[arg(long)]
        scrub_pii: bool,
    },
    /// Replay a HAR 1.2 archive directly into session mocks (alias for `net replay-har`)
    #[command(name = "har-replay")]
    HarReplay(Box<HarReplayArgs>),
    /// Deterministic virtual clock (`clock freeze|set|fast-forward|pending|next|resume`)
    Clock {
        #[command(subcommand)]
        op: ClockSubcommand,
    },
    /// WebSocket & SSE inspection, mocking, and stream wait (`ws list|messages|mock|send|wait`)
    Ws {
        #[command(subcommand)]
        op: WsSubcommand,
    },
    /// Service Worker inspection and control (`sw list|clear|block`)
    Sw {
        #[command(subcommand)]
        op: SwSubcommand,
    },
    /// Zero-JS Rust WCAG accessibility audit with optional rendered-pixel contrast, keyboard audit, & diffing
    A11y {
        #[arg(long, value_enum, default_value_t = CliWcagLevel::Aa)]
        wcag: CliWcagLevel,
        #[arg(long)]
        check_pixels: bool,
        #[arg(long)]
        diff: bool,
        /// Check keyboard tab order, unreachable interactive controls, and modal focus traps
        #[arg(long = "check-keyboard")]
        check_keyboard: bool,
    },
    /// WebAuthn / Passkey virtual authenticator (`webauthn enable|add-credential|list|clear`)
    Webauthn {
        #[command(subcommand)]
        op: WebAuthnSubcommand,
    },
    /// CLI assertions with exit codes (`0` pass, `1` fail, `2` error); supports `--not` negation
    Assert(Box<AssertArgs>),
    /// Agent-readable trace bundle & post-mortem digest (`trace start|stop|inspect`)
    Trace {
        #[command(subcommand)]
        op: TraceSubcommand,
    },
    /// Install, update, clean, or list managed browser binaries
    Install {
        #[arg(value_enum)]
        browser: Option<CliEngineKind>,
        #[arg(long)]
        list: bool,
        #[arg(long)]
        update: bool,
        #[arg(long)]
        clean: bool,
    },
    /// Inspect browsers, daemon health, permissions, and runtime libraries
    Doctor,
    /// Stream persistent newline-delimited CLI or JSON commands over stdin/stdout (zero spawn per call)
    Stdio,
    /// Generate shell completion script (`completions bash|zsh|fish|powershell`)
    Completions {
        #[arg(value_enum)]
        shell: CliShell,
    },
    /// Print or install the built-in CLI agent skill (`skill print|install`)
    Skill {
        #[command(subcommand)]
        op: SkillSubcommand,
    },
    /// Save a tab checkpoint (DOM, storage, cookies)
    Checkpoint { name: String },
    /// Fork a new tab from a saved checkpoint
    Fork { name: String },
    /// Rewind the current tab to a saved checkpoint
    Rewind { name: String },
    /// Export a verified session trace as a deterministic replay recipe
    Export(Box<ExportArgs>),
    /// Replay a verified recipe at native speed with live fallback
    Replay { path: String },
    /// Manage session lifecycle (e.g. `farsite session close [name]`)
    Session {
        #[command(subcommand)]
        op: SessionSubcommand,
    },
    /// Inspect, stop, or run the local background daemon
    Daemon {
        #[command(subcommand)]
        op: Option<DaemonSubcommand>,
    },
}

#[derive(Debug, Args)]
pub struct ActArgs {
    pub target: SnapshotRef,
    /// Auto-save / self-heal target ref using an adaptive fingerprint key
    #[arg(long)]
    pub adaptive: Option<String>,
    /// Wait for and adopt a popup opened by this action (OAuth/SSO flow)
    #[arg(long = "wait-popup")]
    pub wait_popup: bool,
    /// Timeout in ms to wait for a popup when `--wait-popup` is set (default 5000)
    #[arg(long = "popup-timeout")]
    pub popup_timeout: Option<u64>,
    #[command(subcommand)]
    pub op: ActSubcommand,
}

#[derive(Debug, Args)]
pub struct ReqArgs {
    pub method: String,
    pub url: String,
    #[arg(short = 'H', long = "header")]
    pub headers: Vec<String>,
    #[arg(short = 'd', long = "data")]
    pub data: Option<String>,
    #[arg(long = "assert")]
    pub assertions: Vec<String>,
}

#[derive(Debug, Args)]
pub struct SpeechArgs {
    pub transcript: String,
    #[arg(long)]
    pub interim: bool,
    #[arg(long, default_value_t = 0.95)]
    pub confidence: f32,
    #[arg(long)]
    pub lang: Option<String>,
    #[arg(long = "wav-out")]
    pub wav_out: Option<String>,
}

#[derive(Debug, Args)]
pub struct CrawlArgs {
    pub url: String,
    #[arg(long = "max-pages", default_value_t = 20)]
    pub max_pages: usize,
    #[arg(long = "max-depth", default_value_t = 2)]
    pub max_depth: usize,
    #[arg(long = "allow-external")]
    pub allow_external: bool,
    #[arg(long = "ignore-robots")]
    pub ignore_robots: bool,
    #[arg(long, value_enum, default_value_t = CliReadFormat::Md)]
    pub format: CliReadFormat,
    /// Maximum requests per second per origin (pacing cap)
    #[arg(long)]
    pub rps: Option<f64>,
}

#[derive(Debug, Args)]
pub struct TailArgs {
    /// Include console messages
    #[arg(long)]
    pub console: bool,
    /// Include network requests
    #[arg(long)]
    pub network: bool,
    /// Include page errors and failed requests only
    #[arg(long)]
    pub errors: bool,
    /// Capture window duration in milliseconds (default 1000)
    #[arg(long)]
    pub duration: Option<u64>,
    /// Maximum events to return (default 100)
    #[arg(long)]
    pub limit: Option<usize>,
}

#[derive(Debug, Args)]
pub struct HarReplayArgs {
    pub path: String,
    #[arg(long = "ignore-params", value_delimiter = ',')]
    pub ignore_params: Vec<String>,
    #[arg(long)]
    pub scrub_pii: bool,
    #[arg(long)]
    pub strict: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CliShell {
    Bash,
    Zsh,
    Fish,
    Powershell,
}

#[derive(Debug, Args)]
pub struct ExtractArgs {
    pub region: RegionId,
    #[arg(long, value_enum, default_value_t = CliExtractFormat::Md)]
    pub format: CliExtractFormat,
    /// Optional JSON Schema (inline JSON or `@file.json`) for deterministic zero-LLM extraction
    #[arg(long)]
    pub schema: Option<String>,
    /// Stream extracted output to disk and return compact metadata + sample
    #[arg(long)]
    pub out: Option<String>,
}

#[derive(Debug, Args)]
pub struct CollectArgs {
    pub list: RegionId,
    #[arg(long)]
    pub limit: Option<usize>,
    /// Stream collected rows to disk (`.jsonl`, `.csv`, `.json`) and return compact summary + sample
    #[arg(long)]
    pub out: Option<String>,
    /// Output format when `--out` is set (`auto`, `jsonl`, `csv`, `json`)
    #[arg(long, value_enum)]
    pub format: Option<CliExportFormat>,
    /// Optional JSON Schema (inline JSON or `@file.json`) to validate collected rows
    #[arg(long)]
    pub schema: Option<String>,
    /// Auto-scroll virtualized lists to accumulate unique rows
    #[arg(long = "scroll-all")]
    pub scroll_all: bool,
    /// Click a pagination "Next" button ref repeatedly to accumulate multi-page rows
    #[arg(long = "next-ref")]
    pub next_ref: Option<SnapshotRef>,
    /// Maximum scroll/pagination pages to traverse (default 10)
    #[arg(long = "max-pages")]
    pub max_pages: Option<usize>,
}

#[derive(Debug, Args)]
pub struct HandoffArgs {
    /// Optional URL glob that must match before handoff completes
    #[arg(long = "until-url")]
    pub until_url: Option<String>,
    /// Require `page_health` to become `ready` (default true; pass `--no-wait-ready` with `--until-url`)
    #[arg(long = "no-wait-ready")]
    pub no_wait_ready: bool,
    /// Keep the session headed after handoff instead of returning to headless
    #[arg(long = "keep-headed")]
    pub keep_headed: bool,
    /// Optional path to save updated storage state JSON (`0o600`) after handoff
    #[arg(long = "save-state")]
    pub save_state: Option<String>,
}

#[derive(Debug, Args)]
pub struct DiffShotArgs {
    pub baseline: String,
    #[arg(long, default_value_t = 0.1)]
    pub threshold: f32,
    #[arg(long)]
    pub out: Option<String>,
    #[arg(long)]
    pub base64: bool,
    /// Mask dynamic element refs on both baseline and current frames before diffing (repeatable)
    #[arg(long = "mask")]
    pub mask: Vec<SnapshotRef>,
}

#[derive(Debug, Args)]
pub struct WaitArgs {
    #[arg(long = "ref")]
    pub target: Option<SnapshotRef>,
    #[arg(long, value_enum)]
    pub state: Option<CliWaitState>,
    #[arg(long)]
    pub url: Option<String>,
    #[arg(long)]
    pub text: Option<String>,
    #[arg(long = "fn")]
    pub fn_expr: Option<String>,
    #[arg(long = "network-idle")]
    pub network_idle: bool,
    /// Wait for a matching outgoing HTTP request URL glob
    #[arg(long = "request")]
    pub request_url: Option<String>,
    /// Wait for a matching completed HTTP response URL glob
    #[arg(long = "response")]
    pub response_url: Option<String>,
    /// Optional required HTTP status code when using `--response`
    #[arg(long = "status")]
    pub response_status: Option<u16>,
    /// Scope `--changed` semantic watching to a specific region (e.g. r1)
    #[arg(long)]
    pub region: Option<RegionId>,
    /// Wait until the page (or `--region`) mutates semantically and settles
    #[arg(long)]
    pub changed: bool,
    /// Quiet period in ms after mutation before `--changed` is satisfied (default 300ms)
    #[arg(long = "settle")]
    pub settle_ms: Option<u64>,
    /// Race all supplied conditions and return as soon as any one matches
    #[arg(long)]
    pub any: bool,
}

#[derive(Debug, Args)]
pub struct NetArgs {
    #[command(subcommand)]
    pub op: NetSubcommand,
}

#[derive(Debug, Args)]
pub struct ShotArgs {
    #[arg(long)]
    pub annotate: bool,
    #[arg(long)]
    pub full_page: bool,
    #[arg(long = "ref")]
    pub target_ref: Option<SnapshotRef>,
    #[arg(long)]
    pub out: Option<String>,
    #[arg(long)]
    pub base64: bool,
    #[arg(long)]
    pub stdout: bool,
    #[arg(long, value_enum, default_value_t = CliShotFormat::Png)]
    pub format: CliShotFormat,
    #[arg(long, default_value_t = 78)]
    pub quality: u8,
    #[arg(long)]
    pub max_width: Option<u32>,
    /// Mask dynamic/sensitive element refs with opaque boxes (repeatable)
    #[arg(long = "mask")]
    pub mask: Vec<SnapshotRef>,
    /// Control CSS animations during capture (`allow` or `disabled`)
    #[arg(long = "animations")]
    pub animations: Option<String>,
    /// Crop screenshot to a pixel rectangle `x,y,width,height`
    #[arg(long)]
    pub clip: Option<String>,
    /// Capture transparent background instead of default white (PNG/WebP)
    #[arg(long = "omit-background")]
    pub omit_background: bool,
}

#[derive(Debug, Args)]
pub struct ProbeArgs {
    /// Candidate `@gN:eM` refs to stitch into a compact labeled micro-crop strip
    pub refs: Vec<SnapshotRef>,
    /// Reverse hit-test screen point `x,y` -> stacked semantic refs
    #[arg(long)]
    pub at: Option<String>,
    /// Spatial query screen box `x,y,width,height` -> intersecting visible refs
    #[arg(long = "box")]
    pub r#box: Option<String>,
    /// Pixel padding around each cropped ref (default 8)
    #[arg(long, default_value_t = 8)]
    pub padding: u32,
    /// Write micro-crop strip PNG to path
    #[arg(long)]
    pub out: Option<String>,
    /// Include base64/data_uri in JSON output
    #[arg(long)]
    pub base64: bool,
}

#[derive(Debug, Args)]
pub struct PdfArgs {
    pub path: String,
    #[arg(long)]
    pub format: Option<String>,
    #[arg(long)]
    pub landscape: bool,
    #[arg(long = "no-background")]
    pub no_background: bool,
    #[arg(long)]
    pub margin: Option<String>,
    #[arg(long = "header-template")]
    pub header_template: Option<String>,
    #[arg(long = "footer-template")]
    pub footer_template: Option<String>,
    /// Page ranges to print (e.g. `1-3,5`)
    #[arg(long = "page-ranges")]
    pub page_ranges: Option<String>,
    /// Scale factor for PDF rendering (`0.1` to `2.0`)
    #[arg(long)]
    pub scale: Option<f32>,
}

#[derive(Debug, Args)]
pub struct AssertArgs {
    #[arg(long = "not")]
    pub negate: bool,
    #[command(subcommand)]
    pub op: AssertSubcommand,
}

