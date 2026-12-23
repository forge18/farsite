# Changelog

All notable changes to `farsite` are documented in this file.

## [farsite-game 0.2.0] - 2026-12-22

### Added
- **GUI-editor game engine adapters (`--engine`):** Added zero-injection adapters for **GameMaker** (native runner log parsing + OS capture/input/audio + same-PID C SDK composition), **RPG Maker MV/MZ** (loopback CDP scene/map/player/events/variables/switches + `_windowLayer` canvas UI extraction and `ui click`/`ui focus`), and **GDevelop 5** (loopback CDP `GDJS/Runtime` instances, camera, properties, clock timescale, scene loading, and audio) alongside Godot 4, Unity, Unreal Engine 5, SDK, and External.
- **Code-only framework adapters (`--framework <fw> --ui <ui> --language <lang>`):** Added out-of-process, zero-injection adapters for **SDL3**, **Raylib**, **MonoGame**, **LibGDX**, **LÖVE**, **Bevy** (native Bevy Remote Protocol `bevy_remote` + `bevy_ui` + `invoke` + tracing fallback), **Phaser** (loopback CDP scene/camera/DOM UI/clock/audio), **SFML**, **FNA**, **Pygame**, **Cocos2d-x**, and **Ren'Py**, with per-framework default UI suggestions (`imgui`, `rmlui`, `raygui`, `myra`, `pygame_gui`, `bevy-ui`, `egui`, `scene2d`, `dom`, `cocos-ui`, `renpy-screens`, `custom`).
- **Shared runtime inspection service (`farsite-game-runtime`):** Reusable `RuntimeInspectorRegistry` covering `.NET Diagnostics IPC` (`--language csharp`), HotSpot JVM `hsperfdata` v2 (`--language java`), and Go `.go.buildinfo` (`--language go`), plus official zero-injection per-language launch env defaults and hardened project-manifest detection.
- **Automatic same-PID Language SDK composition (`SdkOverlayAdapter`):** Any engine or framework session automatically composes a matching same-PID Language SDK (`127.0.0.1:9911` / `FARSITE_GAME_PORT`) with capability merging and SDK-to-inner fallback chaining, plus updates across all 14 language SDKs.
- **Release distribution:** Added `.github/workflows/release-game.yml` and `packaging/homebrew/farsite-game.rb` for `farsite-game-v*` releases across macOS (`arm64`/`x64`), Linux (`x64`/`arm64`), and Windows (`x64`).

### Security
- Rejected symlinked local `.html`/`.htm` launch targets and encoded `file://` URLs via `url::Url::from_file_path` in `farsite-game-webengines`.
- Validated finite non-negative `ClockOp::TimeScale` values before JS interpolation in web/CDP adapters.
- Added RAII `Drop` cleanup (`ManagedBrowser`) for spawned Chromium processes and `0o700` temp profile directories.
- Enforced loopback-only endpoints across CDP and BRP adapters, symlink rejection on `.NET`/`hsperfdata`/manifest/trace paths, and strict crate isolation between `farsite-game-*` and web/browser crates.

### Changed
- Folded Phaser into `farsite-game-webengines`, split `web_cdp.rs` into `browser.rs` and `snapshot.rs`, deduplicated `SdkOverlayAdapter` fallback dispatch, unified daemon launch target URL/path normalization (`normalize_launch_target`), and modularized `farsite-game-cli` `commands` and `convert` into domain submodules.

## [0.9.1] - 2026-12-22

### Fixed
- **Windows WebView2 live attach verification:** Fixed `tools/verify_webview2_attach.ps1` for Windows PowerShell 5.1 and paths containing spaces (`.zip` archive extraction, quoted `Start-Process` arguments, `CoreWebView2CreationProperties.AdditionalBrowserArguments`, explicit `attach-target`, and `farsite-web --json` field handling).
- **CI & security:** Added post-release `curl` and Homebrew install smoke tests (trusting `forge18/tap`) and updated Astro, Starlight, and Sharp dependencies in the documentation site to clear production advisories.

## [0.9.0] - 2026-12-21

### Added
- **Multi-engine browser runtime (`farsite-web`):** Real Chrome via CDP (with automatic `chrome-headless-shell` preference for headless runs), real Firefox via W3C WebDriver BiDi, and real WebKit via Playwright inspector pipe (with W3C WebDriver fallback), plus `--connect` attach to running Chrome, Edge, Electron, and WebView2 targets.
- **Agent-first perception and execution:** Semantic `RegionMap`, snapshot-qualified element refs (`@t<tab>:d<epoch>:g<gen>:e<id>`), causal `SemanticDiff` on actions, inline `--expect` postconditions, `query --include`, `probe` (micro-crops, hit-test, spatial box), `extract` (Markdown/Table/CSV/JSONL/JSON Schema), `collect`, `crawl`, `tail`, `handoff`, `batch` (named captures and reference substitution), `goto`, and persistent `stdio` NDJSON streaming mode.
- **Full automation parity:** Tabs and OAuth popup adoption (`--wait-popup`), iframes/OOPIFs (`--frame`), open/closed Shadow DOM piercing, virtual clock, V8/CSS coverage, HAR capture/replay, GraphQL cassettes, WebSocket capture/mocking, IndexedDB/CacheStorage/storage-state encryption, WebAuthn virtual authenticators, MV3 Chrome extensions, WCAG accessibility and UI layout audits, PDF export, visual diffing, offline HTML trace viewer, shell completions, and built-in skill installer.
- **Stability contract:** `IPC_PROTOCOL_VERSION = 2` with 16 MiB frame cap and automatic idle-daemon upgrade, exit codes (`0` pass, `1` assertion/expectation failure, `2` error), project `.farsite.toml` / `farsite.toml` config, and output budgeting (`--max-bytes` / `--cursor` / `--fields`).
- **Release distribution & documentation:** GitHub Actions release pipeline for 5 OS/arch targets (`macOS arm64/x64`, `Linux x64/arm64`, `Windows x64`), SHA-256 checksum verification (`scripts/install.sh`), automated Homebrew tap publishing (`forge18/homebrew-tap`), reproducible 5-tool browser benchmarks, and the Astro + Starlight marketing and documentation site with `/llms.txt` and `/llms-full.txt`.
- **Game development preview (`farsite-game` Alpha):** Zero-injection playtesting and inspection across Defold, Godot 4, Unity, and Unreal Engine 5, plus 14 zero-dependency opt-in language Dev SDKs (`farsite-game sdk install`).

### Performance
- Automatic `chrome-headless-shell` selection and download alongside Chrome for Testing.
- Zero-recode PNG screenshot passthrough and `--enable-features=CDPScreenshotNewSurface`.
- Parallel CDP tab setup, browser-side quiet-window settling, stationary click fast-path, same-origin storage-capture skipping, O(N) inherited-state DOM traversal, and unchanged-snapshot caching (`domVersion`/`docToken`).

### Security
- Monotonic `HttpPolicy` and guardrail enforcement across sessions, `batch`, and `stdio`.
- Authenticated per-session loopback mTLS proxy with HTTP policy enforcement, SSRF loopback/link-local `CONNECT` blocks, trailing-dot host canonicalization, bounded header/body/chunked framing, and CRLF header filtering.
- Hardened `--confirm-writes` / `--dry-run` guardrails covering `<input type="image">`, external `form="<id>"` (fail-closed), `formmethod`, and read-only `collect`.
- Same-origin enforcement on `robots.txt` `Sitemap:` enrichment in `links`.
- Hardened browser installers (manifest HTTPS/redirect allowlist, bounded response sizes, ZIP central-directory symlink-traversal and special-file validation, private `0o700` staging directories, and post-extraction symlink confinement) plus unpredictable `0o700` ephemeral browser profile directories.
- `cargo deny check advisories bans licenses sources` enforced in CI with zero advisories.

### Fixed
- **Cross-OS & multi-engine reliability:**
  - `shot --animations` validates values (`allow` / `disabled`) and rejects unknown options.
  - `--connect` + `--client-cert` fails immediately with `InvalidQuery` before mutating transport state.
  - Cross-origin OOPIF navigation handoff in Chrome clears `in_flight` requests by `requestId`/`loaderId`, preventing settle timeouts on Linux Chromium.
  - External Firefox `--connect` initializes idle `/session` endpoints via `session.new`/`session.subscribe` and releases cleanly via `session.end`.
  - Firefox BiDi `socks5://` / `socks5h://` proxies emit `socksProxy` + `socksVersion: 5`.
- **Native Windows runtime (verified on Windows 11 x64 across Chrome, Firefox, WebKit, and Edge CDP attach):**
  - Fixed `STARTUPINFO.lpReserved2` UCRT handle-count layout (`u32`) for `Playwright.exe` WebKit inspector pipes and added a `CURL_CA_BUNDLE` TLS fallback.
  - Added 150 ms loopback connect probe timeouts so stale Windows socket files do not stall daemon startup.
  - Switched managed Firefox Windows installation to a silent NSIS `/INI="..."` config so paths with spaces install cleanly under `%LOCALAPPDATA%\farsite`.
  - Configured an 8 MiB stack on Windows targets (`msvc` and `gnu`) to match Linux/macOS defaults.
