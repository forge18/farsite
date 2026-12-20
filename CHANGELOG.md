# Changelog

All notable changes to `farsite` are documented in this file.

## [1.0.0] - 2026-12-20

### Added
- **Multi-engine browser runtime:** Real Chrome via CDP (with automatic `chrome-headless-shell` preference for headless runs), real Firefox via W3C WebDriver BiDi, and real WebKit via Playwright inspector pipe (with W3C WebDriver fallback).
- **Agent-first perception and execution:** Semantic `RegionMap`, snapshot-qualified element refs (`@t<tab>:d<epoch>:g<gen>:e<id>`), causal `SemanticDiff` on actions, inline `--expect` postconditions, `query --include`, `probe` (micro-crops, hit-test, spatial box), `extract` (Markdown/Table/CSV/JSONL/JSON Schema), `collect`, `crawl`, `tail`, `handoff`, `batch` (named captures and reference substitution), `goto`, and persistent `stdio` NDJSON streaming mode.
- **Full automation parity:** Tabs and OAuth popup adoption (`--wait-popup`), iframes/OOPIFs (`--frame`), open/closed Shadow DOM piercing, virtual clock, V8/CSS coverage, HAR capture/replay, GraphQL cassettes, WebSocket capture/mocking, IndexedDB/CacheStorage/storage-state encryption, WebAuthn virtual authenticators, MV3 Chrome extensions, WCAG accessibility and UI layout audits, PDF export, visual diffing, offline HTML trace viewer, shell completions, and built-in skill installer.
- **1.0 stability contract:** `IPC_PROTOCOL_VERSION = 2` with 16 MiB frame cap and automatic idle-daemon upgrade, exit codes (`0` pass, `1` assertion/expectation failure, `2` error), project `.farsite.toml` / `farsite.toml` config, and output budgeting (`--max-bytes` / `--cursor` / `--fields`).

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
- `cargo deny check advisories bans licenses sources` clean with zero advisories.
