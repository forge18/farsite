# farsite — Engineering Plan (v2)

**farsite** (`farsite`) is a standalone, cross-OS (macOS, Windows, Linux) agent-first browser automation engine and CLI written in Rust. It delivers:

1. **100% Playwright parity on real Chrome (direct Rust CDP) and real Firefox (direct Rust WebDriver BiDi)** — zero Playwright, zero Node, zero custom browser C++ forks, built-in stealth.
2. **A lightweight, zero-dependency native Rust engine (`--engine native`)** with browser/device emulation profiles (`--profile chrome|firefox|webkit`, `--device ...`) for sub-second scraping, static/SPA workflows, and high-concurrency fan-out.
3. **One unified, research-backed agent layer above every engine:** CLI-first (zero MCP), skeleton-and-drill `map`/`zoom`, programmatic DOM pruning (*Prune4Web* `find`), fail-closed `@g:e` refs, `O(changed)` causal diffs, hybrid UI + auto-discovered Shadow APIs (*Beyond Browsing* / *Kuri* `api`), HTTP-layer capability sandboxing (*ceLLMate*), Untrusted Content Masking (*UCM* `--mask-untrusted`), modal auto-scoping + card-equivalence collapsing (*WebOperator*), static JS scanning (`oxc_parser` `scan-js`), full CLI DevTools (`dom`, `eval`, `storage`, `perf`, `net`, `diag`), and PII-free verified recipe replay.

---

## 1. Design Invariants

- **One shared IR (`PageSnapshot`) across all engines:** `NativeBackend` (`blitz-dom` + `QuickJS-ng`), `ChromeCdpBackend` (direct CDP), and `FirefoxBidiBackend` (direct WebDriver BiDi) all emit the exact same `PageSnapshot` IR. All semantic, diffing, pruning, UCM masking, caching, guardrail, and CLI logic lives **once** in Rust.
- **100% real-browser parity without Playwright/Node:** Chrome uses a native Rust CDP WebSocket client (avoiding `Runtime.enable` and `--enable-automation` tells); Firefox uses a native Rust W3C WebDriver BiDi WebSocket client (no custom Firefox Juggler fork).
- **Shared preload observer for Chrome & Firefox:** A small preload script (`Page.addScriptToEvaluateOnNewDocument` in CDP / `script.addPreloadScript` in BiDi) wraps `EventTarget.prototype.addEventListener`, `Element.prototype.attachShadow`, and `MutationObserver` before page scripts run—giving uniform attached-listener visibility, closed Shadow DOM inspection, and dirty-node tracking on both browsers with zero C++ patches.
- **CLI-first, zero MCP:** Compact text output by default, `--json` for structured piping, talking to a local daemon over a Unix domain socket (macOS/Linux) or TCP loopback (Windows).
- **Chromeless viewport only:** No URL bar, back/forward buttons, tab strip, bookmarks, or daily-driver browser chrome—headed mode is strictly a bare page canvas.
- **Deterministic safety outside the LLM:** Fail-closed `@g<gen>:e<id>` refs, HTTP-layer capability policies (`--allow-origin`, `--block-origin`, `--read-only-http`, `--confirm-writes`), and DOM-level Untrusted Content Masking (`--mask-untrusted`).
- **PII-free structural caching:** Cross-session caches store only normalized route templates, structural fingerprints, overlay/settling rules, and parameterized recipes—never form inputs, credentials, or private page text.

---

## 2. Crate Architecture & Existing-Code Refactor Map

```mermaid
flowchart TD
    CLI["farsite-cli"] --> Daemon["farsite-daemon (BrowserBackend trait + sessions + TTL + guardrails)"]
    Daemon --> Semantic["farsite-semantic (PageSnapshot IR -> map/zoom/find/diff/UCM)"]
    Daemon --> Cache["farsite-cache (region hash + route recipes)"]
    Daemon --> Scan["farsite-scan (oxc_parser + Shadow-API synthesizer)"]
    Daemon --> Paint["farsite-paint (lazy Vello/vello_cpu + annotate + winit)"]

    Daemon --> Native["NativeBackend (farsite-dom + layout + js + net)"]
    Daemon --> Chrome["farsite-cdp (--engine chrome: direct Rust CDP)"]
    Daemon --> Firefox["farsite-bidi (--engine firefox: direct Rust WebDriver BiDi)"]

    Native --> Proto["farsite-proto (PageSnapshot IR + wire schemas + HttpPolicy)"]
    Chrome --> Proto
    Firefox --> Proto
    Semantic --> Proto
    Cache --> Proto
    Scan --> Proto
    Paint --> Proto
    CLI --> Proto
```

### Crate Inventory & Exact Refactor Delta (Phases 0–5 → v2)

| Crate | Current Status (Phases 0–5) | Exact Update Needed for v2 |
|---|---|---|
| `farsite-proto` | Wire schemas, CLI IPC envelopes | Add `EngineKind` (`Native`/`Chrome`/`Firefox`/`Auto`), `BrowserProfile` (`Chrome`/`Firefox`/`WebKit`), `DeviceDescriptor`, `PageSnapshot`/`RawNode`/`FrameInfo` IR, `HttpPolicy`, `FindQuery`, `ApiAction`, `DialogAction`, `EmulateConfig`, and IPC commands (`Find`, `ApiList`, `ApiCall`, `Install`, `Emulate`, `Dialog`, `Pdf`, `Har`, `Back`, `Forward`, `Reload`, `StorageState`). |
| `farsite-net` | HTTP/1.1 `NetClient`, mocks, cookies | Enable `reqwest` **`http2`**, **`charset`**, **`system-proxy`** in root `Cargo.toml`; capture `http_version`; enforce `ceLLMate` `HttpPolicy` inside `NetClient::fetch`; apply per-profile `User-Agent`/`Sec-CH-UA` headers. |
| `farsite-dom` | `SimDocument` over `blitz-dom` (`Stylo` + `Taffy` + `Parley` + `AccessKit`) | Keep intact; add `to_page_snapshot()` adapter into `PageSnapshot` IR and per-profile UA stylesheet loading via `DocumentConfig::ua_stylesheets`. |
| `farsite-layout` | Bounding rects, `hit_test`, `check_occlusion` | Keep intact; feeds geometry + occlusion into `NativeBackend`'s `PageSnapshot`. |
| `farsite-paint` | Lazy `Vello`/`vello_cpu`, `annotate_frame`, chromeless `winit` viewport | Keep intact; reuse `annotate_frame` on decoded Chrome/Firefox PNG screenshots as well (`shot --annotate`). |
| `farsite-js` | `JsEngine` trait + `QuickJS-ng` (`rquickjs 0.15`) + WebIDL DOM/`fetch` | Keep intact; add optional profile globals (`navigator.userAgent`/`vendor`/`platform`, `window.chrome`/`webkit`, `matchMedia`) for `--profile`. |
| `farsite-semantic` | `map`, `zoom`, `validate`, `extract`, `diff`, `LoopDetector`, `dom` inspector | **Refactor core functions onto `&PageSnapshot` IR** (preserve thin `&SimDocument` wrappers so existing tests stay green). Add *Prune4Web* `find()`, *UCM* `--mask-untrusted` + hidden-text stripping, and *WebOperator* modal auto-scoping + repeating-card equivalence collapsing. |
| `farsite-cache` | Intra-session region hash + cross-session route/recipe cache | Keep intact — already engine-agnostic across Native, Chrome, and Firefox. |
| `farsite-scan` | `oxc_parser 0.158` static JS scanner | Extend with Shadow-API synthesizer merging `CapturedExchange` traffic (headers, CSRF tokens, JSON shapes) + scanned endpoints into callable `ApiAction`s. |
| `farsite-daemon` | Single-threaded actor, TTL/RAM caps, widgets, guardrails, checkpoints, traces | **Extract `BrowserBackend` trait**; wrap existing `Tab` as `NativeBackend`; plug in `ChromeCdpBackend` and `FirefoxBidiBackend`; enforce `HttpPolicy` and `UCM` uniformly across all engines. |
| `farsite-cli` | Auto-starting daemon CLI + compact/`--json` output | Add `--engine`, `--profile`, `--device`, `--allow-origin`, `--block-origin`, `--read-only-http`, `--mask-untrusted`, `find`, `api`, `install`, `emulate`, `dialog`, `pdf`, `har`, `back`/`forward`/`reload`, `storage-state`. |
| `farsite-cdp` *(new)* | — | Direct Rust CDP WebSocket client, stealth Chrome launcher, preload observer, OOPIF stitching, `install chrome`, 100% Chromium Playwright parity. |
| `farsite-bidi` *(new)* | — | Direct Rust WebDriver BiDi WebSocket client, Firefox profile launcher, shared preload observer, multi-frame stitching, `install firefox`, 100% Firefox Playwright parity. |

---

## 2.5 Verified Crate Matrix & Core Technical Notes

### Verified Crate Versions (crates.io, stable Rust 1.97.1)

| Role | Crate | Verified Version | Notes |
|---|---|---|---|
| DOM + Style + Layout + AX | `blitz-dom` | `0.3.0-beta.8` | MSRV 1.96; bundles `stylo 0.26.0`, `stylo_taffy`, `taffy 0.17`, `parley 0.14`, `accesskit 0.25`, `usvg 0.51`, `wuff 0.2` |
| HTML5 parser | `blitz-html` | `0.3.0-beta.8` | `html5ever 0.40` + `HtmlProvider` for `innerHTML` |
| Paint bridge | `blitz-paint` | `0.3.0-beta.8` | Emits `anyrender 0.16.0` `PaintScene` commands |
| GPU renderer | `anyrender_vello` | `0.17.0` | `vello 0.12.1` + `wgpu 30` |
| CPU fallback renderer | `anyrender_vello_cpu` | `0.20.0` | `vello_cpu 0.5`; same `anyrender 0.16` trait as GPU |
| Native viewport window | `winit` | `0.30.13` | `rwh_06` compatible with `wgpu 30` |
| JS runtime (`QuickJS-ng`) | `rquickjs` | `0.15.0` | MSRV 1.87; binds `QuickJS-ng` natively (`futures`, `loader`, `rust-alloc`, `classes`, `macro`, `array-buffer`, `properties`) |
| Static JS scanner | `oxc_parser` | `0.158.0` | MSRV 1.97; pure-Rust JS/TS AST scanner (`oxc_allocator`, `oxc_ast`, `oxc_ast_visit`, `oxc_span`) |
| HTTP/1.1 + HTTP/2 client | `reqwest` | `0.12.28` | `default-features = false`, features: `["rustls-tls", "http2", "charset", "system-proxy", "cookies", "gzip", "brotli", "deflate"]` |
| CDP / BiDi WebSocket client | `tokio-tungstenite` | `0.30.0` | MSRV 1.85; async WebSocket transport for `farsite-cdp` and `farsite-bidi` |

### `rquickjs` ↔ `farsite-dom` Ownership & Re-Entrancy Model (Native Backend)
- **Single-owner arena per tab:** `SimDocument` lives in one `Rc<RefCell<SimDocument>>` on the daemon's dedicated single-threaded engine actor thread.
- **Short-lived borrows:** Every `__sim_*` host function borrows `SimDocument` for one atomic read or `SimMutator` write and drops the borrow before returning to JS (zero re-entrancy panics).
- **Canonical element identity & GC safety:** JS `Element` wrappers live in a QuickJS `Map<NodeId, Element>` with listeners traced inside QuickJS's heap while `SimNodeMeta` mirrors registered event types in Rust.
- **Checkpointing & forking:** Native tier captures URL, serialized live DOM + values, and storage; Chrome/Firefox tiers capture `storageState` (cookies + `localStorage`/`sessionStorage` + URL + route mocks) spun into a fresh isolated `BrowserContext`.

---

## 3. Core Wire Contracts & Full CLI Surface

### Core Wire Types (`farsite-proto`)
- **`PageSnapshot` (Shared IR):** `{ url, title, generation, engine, frames: Vec<FrameInfo>, nodes: Vec<RawNode>, dirty_ids: Vec<u64>, removed_refs: Vec<SnapshotRef>, active_dialog: Option<String> }`.
- **`RawNode`:** `{ id, parent_id, frame_id, tag, role, name, value, attrs, text, states, rect, occluded_by, listeners, opacity, offscreen, untrusted_content }`.
- **`SnapshotRef`:** `@g<generation>:e<node_id>` — fails closed (`STALE_REF`) if generation drifted.
- **`RegionMap` & `ZoomView`:** Skeleton-and-drill landmarks/forms/dialogs/tables/lists, modal-scoped when `aria-modal="true"` is open, with collapsed repeating-item schemas.
- **`SemanticDiff`:** `{ from_gen, to_gen, url_changed?, added[], removed[], updated[], dialogs_opened[], errors_appeared[], no_effect }`.
- **`ActionDiagnostic`:** `{ code, message, target?, blocking_ref?, suggested_ref? }` (`OCCLUDED`, `DISABLED`, `DETACHED`, `STALE_REF`, `NO_LISTENER`, `LOOP_DETECTED`, `BLOCKED_BY_GUARDRAIL`, `SETTLE_TIMEOUT`).
- **`HttpPolicy` (*ceLLMate*):** `{ allow_origins[], block_origins[], read_only_http, gate_mutations }`.
- **`ApiAction` (Shadow API):** `{ id, method, url_template, sample_url, content_type, csrf_header?, sample_body_schema? }`.

### Global CLI Flags
- `--session <id>` — isolated session namespace (cookies, tabs, storage, context)
- `--engine native|chrome|firefox|auto` — browser engine selection (default `native`)
- `--profile chrome|firefox|webkit` / `--device <name>` / `--landscape` — desktop, tablet (`ipad-air`, `ipad-pro`, `galaxy-tab`), and mobile (`iphone-15`, `pixel-8`) descriptors & orientation
- `--json` — machine-readable JSON stdout
- `--fields <k1,k2,...>` — lightweight JSON field projection to trim response tokens
- `--dry-run` / `--confirm-writes` / `--read-only-http` / `--allow-origin <origin>` — *ceLLMate* guardrails & HTTP capability policies
- `--clear-overlays` — auto-dismiss cookie banners and blocking modal overlays
- `--mask-untrusted` — *UCM* prompt-injection defense (strip hidden text + mask untrusted content regions)
- `--extension <dir>` — opt-in unpacked browser extension directory on `--engine chrome` (disabled by default)
- `--fake-audio <wav>` — feed a 16-bit PCM WAV file into Chrome's fake microphone (`getUserMedia`)

### Full CLI Command Table (`farsite`)
| Command | Purpose |
|---|---|
| `open <url> [--headed]` / `back` / `forward` / `reload` | Navigate in active tab; returns compact `RegionMap`. |
| `tabs` / `attach <tab>` / `detach <tab>` | List tabs; attach/detach bare chromeless viewport mid-session. |
| `map` / `zoom <region>` / `find <query> [--role R] [--limit N]` | Skeleton-and-drill inspection + *Prune4Web* programmatic candidate pruning. |
| `query --include <slices>` | Batched single-roundtrip read (`map`, `net`, `net:failed`, `console`, `console:error`, `storage`, `perf`, `api`, `frames`). |
| `act <ref> click\|tap\|swipe\|dblclick\|hover\|drag\|type\|press\|select\|scroll\|upload` | Trusted native input (`isTrusted = true`) including real touch gestures (`tap`/`swipe`); settles and returns `SemanticDiff` + `ActionDiagnostic`. |
| `fill <form> k=v...` / `pick <ref> <val>` / `set-date <ref> <iso>` | Composite widget primitives. |
| `extract <region> [--format md\|json\|table]` / `collect <list> [--limit N]` | Structured extraction and paginated/virtualized list collection. |
| `net list\|body\|mock\|curl <id>` / `har <path>` | Network telemetry (with HTTP version), mocking, safe `curl` export, and HAR export. |
| `scan-js [--endpoints\|--routes\|--graphql]` | Pure-Rust `oxc_parser` AST scan over loaded inline + bundle JS. |
| `api list` / `api call <id> [--data <json>] [--assert <expr>]` | Hybrid UI + auto-discovered Shadow-API execution using live session auth/CSRF + inline assertions. |
| `req <METHOD> <url> [-H k:v] [-d body] [--assert <expr>]` | Authenticated ad-hoc HTTP request reusing live session cookies, `{{var}}` env interpolation, and `HttpPolicy`. |
| `env [list\|get\|set\|clear\|load <file>]` | Session-scoped `{{var}}` environment variables (kept out of saved recipes). |
| `dom <ref> [--styles\|--html\|--listeners]` / `eval <js>` / `perf` / `diag` | CLI DevTools (Elements/Styles, Console REPL, Performance, Console/JS/Network errors). |
| `storage <cookies\|local\|session> [list\|get\|set\|clear]` / `storage-state save\|load <path>` | Web Storage, cookies, and Playwright-compatible auth state persistence. |
| `emulate [--viewport WxH] [--landscape] [--color-scheme dark\|light] [--reduced-motion] [--throttle slow-3g\|4g] [--locale L] [--tz TZ] [--geo LAT,LON] [--offline]` | Desktop/tablet/mobile device, media, network throttling, and environment emulation. |
| `dialog accept\|dismiss [--prompt <text>]` | Handle native JS `alert`/`confirm`/`prompt`/`beforeunload` dialogs. |
| `speech <transcript> [--interim] [--confidence F] [--lang L] [--wav-out <path>]` | Emit synthetic `SpeechRecognition` voice transcripts across all engines and/or synthesize a 16 kHz PCM WAV for `--fake-audio`. |
| `shot [--annotate] [--filmstrip] [--full-page] [--ref <ref>] [--out <path>] [--base64\|--stdout] [--format webp\|jpeg\|png] [--quality 1-100] [--max-width PX]` / `pdf <path>` | Optimized screenshots (auto-downscaled + WebP/JPEG/compressed-PNG) or change-triggered timestamped keyframe **filmstrips** (`--filmstrip`), returned as path, inline `--base64`, or `--stdout`, with optional `@g:e` overlays; plus PDF export. |
| `diff-shot <baseline> [--threshold F] [--out <path>] [--base64]` | Perceptual visual diff (Playwright `toHaveScreenshot()` parity) returning `{ match, changed_pct, diff_boxes, affected_refs }` plus an optional highlighted diff image for the agent. |
| `checkpoint <name>` / `fork <name>` / `rewind <name>` | Snapshot, branch, or roll back tab/context state. |
| `export --recipe <path>` / `replay <path>` | Graduate verified traces to PII-free, fail-closed native-speed replays. |
| `install chrome\|firefox` | Fetch and pin official Chrome for Testing and Firefox binaries. |
| `session close [name]` / `daemon status\|stop` | Immediately tear down a session, inspect daemon PID/RSS/tabs, or cleanly stop daemon + child browsers. |

---

## 4. 100% Playwright Parity Checklist (Chrome CDP + Firefox BiDi)

Both `--engine chrome` and `--engine firefox` must cover all seven Playwright capability groups:

1. **Contexts & Auth:** Isolated `BrowserContext`s, cookies, `localStorage`/`sessionStorage`, HTTP basic auth, per-context proxy, extra HTTP headers, offline/network throttling, `storageState` save/load, multi-tab/popup lifecycle, `back`/`forward`/`reload`.
2. **Frames & Encapsulation:** Out-of-process cross-origin iframes (OOPIFs) and open + closed Shadow DOM stitched transparently into one unified `PageSnapshot` and coordinate space.
3. **Trusted Input & Dialogs:** Mouse (`click`, `dblclick`, `hover`, `drag-and-drop`), keyboard (`type`, `press` chords/shortcuts), touch, wheel scroll, file choosers/uploads, `<select>`, `contenteditable`, native JS dialogs (`alert`, `confirm`, `prompt`, `beforeunload`).
4. **Full Network Control:** Request/response interception (`continue`, `fulfill`, `abort`, header/body modification via CDP `Fetch` / BiDi `network.addIntercept`), WebSocket frame capture, HAR export, native HTTP/2 and HTTP/3.
5. **Device & Environment Emulation:** Viewport, DPR, `isMobile`/`hasTouch`, User-Agent, locale, timezone, geolocation, color scheme, reduced motion, and permissions (`clipboard`, `notifications`, `camera`, `geolocation`).
6. **Media & QA Artifacts:** Viewport/full-page/element screenshots (+ `shot --annotate`), PDF export, download capture, console/pageerror/failed-request streams, traces, and screencast/video frames.
7. **Binary Management:** Pinned `farsite install chrome|firefox` zero-setup downloads plus system browser auto-detection.

---

## 5. Phased Build Plan

### Completed Phases (Phases 0–5 — 40 Tests Passing, Zero Clippy Warnings)

- [x] **Phase 0 — Contracts, Workspace & Harness:**
  - [x] **0.1** Root `Cargo.toml` workspace, 10 crates + `tools/wpt-runner`, MSRV `1.96+`, strict clippy lints.
  - [x] **0.2** `farsite-proto` wire schemas + `farsite-cli` `clap` grammar.
  - [x] **0.3** 25-page local fixture corpus (`fixtures/corpus/`) + `CorpusServer` (`corpus_smoke`).
  - [x] **0.4** `tools/wpt-runner` + `benchmarks/wpt-baseline.json` regression gate.
- [x] **Phase 1 — Static Native Engine:**
  - [x] **1.1** `farsite-net` isolated cookie jars, redirects, request capture, `MockRule`.
  - [x] **1.2** `farsite-dom` (`SimDocument`/`SimMutator` over `blitz-dom` + `Stylo 0.26` + `AccessKit`, dirty bits, generations, listeners).
  - [x] **1.3** `farsite-layout` (`Taffy 0.17` + `Parley 0.14` rects, `hit_test`, `check_occlusion`).
  - [x] **1.4** End-to-end 25-page static corpus test (`phase1_static_corpus`).
- [x] **Phase 2 — Lazy Paint & Chromeless Viewport:**
  - [x] **2.1** `farsite-paint` lazy offscreen renderer (`anyrender_vello` GPU + `anyrender_vello_cpu` software fallback).
  - [x] **2.2** Annotated screenshots (`shot --annotate` stamping `@g:e` badges).
  - [x] **2.3** Chromeless attachable/detachable `winit` viewport host (`attach_detach_lifecycle`).
  - [x] **2.4** Trusted viewport input forwarding (`headed_input_forwarding`).
- [x] **Phase 3 — Semantic Layer, Daemon & CLI v1:**
  - [x] **3.1** `farsite-semantic` skeleton-and-drill `map`/`zoom` (`token_budget`: <500 / <1,000 tokens across all 25 corpus pages).
  - [x] **3.2** Fail-closed snapshot refs + occlusion dismiss suggestion (`stale_ref_fail_closed`).
  - [x] **3.3** Structured extraction (Markdown/JSON/Table), JSON-LD/`<form toolname>` hints, DevTools `dom` inspector (`extraction_accuracy`).
  - [x] **3.4** Multi-session `farsite-daemon` (actor thread, Unix socket/TCP, RAM cap, TTL auto-reaping).
  - [x] **3.5** End-to-end `farsite` CLI v1 over live daemon socket (`cli_v1_e2e`).
- [x] **Phase 4 — Dynamic SPAs, Settling & JS Scanner:**
  - [x] **4.1–4.3** `farsite-js` (`JsEngine` + `QuickJS-ng` `rquickjs 0.15`, WebIDL DOM, `MutationObserver`, `fetch`/`XHR`, storage, console).
  - [x] **4.4 & 4.6** Trusted `act`, live `eval`/`diag`/`storage`, and bounded settling (`phase4_trusted_input`, `settling_heuristics`).
  - [x] **4.5** `O(changed)` causal diff engine + `LoopDetector` (`causal_diffs_and_loops`).
  - [x] **4.7** `farsite-scan` pure-Rust `oxc_parser 0.158` AST scanner + `farsite scan-js`.
- [x] **Phase 5 — Composite Widgets, Guardrails, Checkpoints & Caching:**
  - [x] **5.1** `fill`, `pick`, `set-date`, `collect`, `--clear-overlays` (`phase5_composite_widgets`).
  - [x] **5.2** `--dry-run` and `--confirm-writes` guardrails (`mutation_guardrails`).
  - [x] **5.3** `checkpoint`, `fork` (5 parallel branches, zero re-auth), `rewind` (`checkpoint_fork_rewind`).
  - [x] **5.4–5.5** `farsite-cache` intra-session region hash + PII-free route-template cache & fail-closed fallback.
  - [x] **5.6** Trace recorder, `export --recipe`, and <1s deterministic `replay` (`trace_and_recipe_replay`).

---

### Phase 6 — Core Refactor, HTTP/2, Emulation Profiles & Research-Backed Agent Layer
Upgrade our existing codebase cleanly so every semantic, security, and API capability runs identically across Native, Chrome, and Firefox.

- **6.1 HTTP/2 + `ceLLMate` HTTP-layer capability policies (`farsite-net`, `farsite-proto`)**
  - Enable `http2`, `charset`, and `system-proxy` on `reqwest` in root `Cargo.toml`; capture `http_version` on `CapturedExchange` and expose in `net list`.
  - Add `HttpPolicy` (`allow_origins`, `block_origins`, `read_only_http`, `gate_mutations`) and enforce it deterministically inside `NetClient::fetch` (blocking unauthorized mutations and cross-origin exfiltration at the HTTP layer).
  - `verify: cargo test -p farsite-net --test net_transport_and_cache http_policy`

- **6.2 Unified `PageSnapshot` IR & `farsite-semantic` refactor**
  - Define `PageSnapshot`, `RawNode`, and `FrameInfo` in `farsite-proto`.
  - Add `to_page_snapshot()` adapter over `SimDocument` + `farsite-layout`.
  - Refactor `SemanticGraph::build`, `compute_causal_diff`, `validate_action_target`, and `extract_region` onto `&PageSnapshot` (keeping thin `&SimDocument` wrappers so all 40 existing tests stay green).
  - `verify: cargo test -p farsite-semantic`

- **6.3 Research perception & security upgrades (*Prune4Web*, *UCM*, *WebOperator*)**
  - **Programmatic DOM pruning (`farsite find`):** Score interactive nodes locally by role, label/text keywords, region, proximity, and visibility to return only the top N `@g:e` refs (25x–50x candidate reduction).
  - **Untrusted Content Masking (`--mask-untrusted`):** Strip invisible/zero-opacity/off-screen hidden prompt-injection text automatically and mask untrusted user-content regions (`article`, comments, user posts, third-party frames) in `map`/`zoom` until explicitly read via `extract`.
  - **Modal auto-scoping & card-equivalence collapsing:** Auto-scope `map`/`zoom` strictly to active `aria-modal="true"` dialogs when open, and collapse repeating equivalent card/row lists into parameterized schemas.
  - `verify: cargo test -p farsite-semantic --test semantic_suite perception_and_ucm`

- **6.4 Hybrid UI + Shadow-API synthesizer (`farsite-scan`, `farsite-daemon`, `farsite-cli`)**
  - Synthesize callable `ApiAction`s by merging live `CapturedExchange` traffic (methods, paths, CSRF headers, JSON shapes) with `oxc_parser` static JS scan.
  - Wire `farsite api list` and `farsite api call <id> [--data <json>]` executing authenticated calls through the session's live cookie jar and `HttpPolicy`.
  - `verify: cargo test -p farsite-scan --test shadow_api_synthesis`

- **6.5 Browser emulation profiles & device descriptors (`--profile`, `--device`)**
  - Add built-in `BrowserProfile` (`chrome`, `firefox`, `webkit`) and `DeviceDescriptor` presets (`desktop-chrome`, `desktop-firefox`, `iphone-15`, `pixel-8`):
    - Profile HTTP headers (`User-Agent`, `Sec-CH-UA*`) in `farsite-net`,
    - Profile UA stylesheets via `DocumentConfig::ua_stylesheets` in `farsite-dom`,
    - Profile JS globals (`navigator.*`, `window.chrome`/`webkit`, `matchMedia`) in `farsite-js`,
    - Viewport, DPR, `isMobile`, and `hasTouch` applied to layout and media queries.
  - `verify: cargo test -p farsite-daemon --test integration emulation_profiles`

- **6.6 Extract `BrowserBackend` trait in `farsite-daemon` & extend CLI**
  - Define `BrowserBackend` trait (`open`, `back`, `forward`, `reload`, `snapshot`, `act`, `eval`, `set_http_policy`, `emulate`, `handle_dialog`, `screenshot`, `pdf`, `har`, `settle`, `storage_state`, `attach`/`detach`) and wrap existing `Tab` as `NativeBackend`.
  - Upgrade `shot` with an image optimization pipeline (`farsite-paint::optimize`) before delivery: auto-downscale high-DPI/large frames (`--max-width`, default `1280` for inline agent shots), strip opaque alpha channels, and encode as compact WebP/JPEG (`--format webp|jpeg|png`, `--quality`, defaulting to compact lossy for `--base64` and lossless PNG when requested for pixel diffs). Deliver via `--base64` (inline data URI/JSON), `--stdout` (raw bytes), or `--out <path>`, supporting `--ref <ref>`, `--full-page`, `--annotate`, and **`--filmstrip`** (change-triggered keyframes stitched into one timestamped contact sheet) across all backends.
  - Add **`diff-shot`** (`farsite-paint::diff`): perceptual pixel diff (YIQ color-delta tolerance ignoring subpixel anti-aliasing noise) returning `{ match, changed_pct, diff_boxes, affected_refs }` (mapping changed pixel regions back to `@g:e` refs) plus an optional compact highlighted diff image (`--out` / `--base64`).
  - Add `--engine native|chrome|firefox|auto`, `--profile`, `--device`, `--allow-origin`, `--block-origin`, `--read-only-http`, `--mask-untrusted`, `find`, `api`, `emulate`, `dialog`, `pdf`, `har`, `install`, and `storage-state` to `farsite-cli`.
  - `verify: cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings`

---

### Phase 7 — Real Chrome Backend (`farsite-cdp`) — 100% Chromium Playwright Parity
Drive real Chrome/Chromium natively from Rust over CDP WebSockets with built-in stealth and zero Playwright/Node.

- **7.1 Native Rust CDP client, stealth launcher & `farsite install chrome`**
  - Create `crates/farsite-cdp` using `tokio-tungstenite 0.30.0` with multiplexed CDP `sessionId` routing (for OOPIFs).
  - Launch Chrome/Chromium cleanly without `--enable-automation` and avoid `Runtime.enable` detection leaks (isolated execution worlds).
  - Implement `farsite install chrome` downloading pinned **Chrome for Testing** builds (plus auto-detecting existing Chrome).
  - `verify: cargo test -p farsite-cdp --test cdp_mock mock_suite::protocol_and_launch`

- **7.2 Shared preload observer, OOPIF stitching & `PageSnapshot` IR adapter**
  - Inject shared preload script via `Page.addScriptToEvaluateOnNewDocument` wrapping `addEventListener`, `attachShadow` (closed shadow roots), and `MutationObserver` dirty IDs.
  - Fuse `Accessibility.getFullAXTree` + `DOMSnapshot.captureSnapshot` + `Target.attachToTarget` (stitched OOPIFs with parent-viewport coordinate transforms) into `PageSnapshot` IR.
  - `verify: cargo test -p farsite-cdp --test cdp_mock mock_suite::snapshot_and_oopif`

- **7.3 Full Playwright Chromium parity**
  - Contexts & auth: `Target.createBrowserContext`, per-context proxy/auth/headers, `Network.emulateNetworkConditions` (offline/throttling), `storageState` save/load, popups/tabs, `back`/`forward`/`reload`.
  - Input & dialogs: Trusted `Input` (`click`, `dblclick`, `hover`, `drag`, keyboard chords, touch, wheel), `Page.setInterceptFileChooserDialog` (uploads), `Browser.setDownloadBehavior` (downloads), `Page.handleJavaScriptDialog` (`alert`/`confirm`/`prompt`/`beforeunload`).
  - Network & security: `Fetch` request/response interception (`net mock` + `ceLLMate` `HttpPolicy` enforcement at HTTP layer), WebSocket frame capture, HAR export, native HTTP/2 & HTTP/3.
  - Emulation & artifacts: `Emulation` (device/viewport/DPR/touch/UA/locale/tz/geo/color-scheme/reduced-motion), `Browser.grantPermissions`, `Page.printToPDF`, full-page/element `shot --annotate` (reusing `farsite-paint::annotate_frame`), and `Page.startScreencast` / trace capture.
  - `verify: cargo test --features live-chrome -p farsite-cdp --test cdp_live`

- **7.4 Event-driven settling & `storageState` checkpoints/forks on Chrome**
  - Drive `settle()` from CDP `Network` + `Page` + preload `MutationObserver` events (no blind sleeps).
  - Implement `checkpoint`/`fork`/`rewind` via `storageState` + cached route mocks spun into isolated `BrowserContext`s.
  - `verify: cargo test --features live-chrome -p farsite-cdp --test cdp_live live_suite::settling_and_forks`

- **7.5 End-to-end `--engine chrome` CLI suite**
  - Wire `ChromeCdpBackend` into `farsite-daemon` and run the full CLI (`open`, `map`, `zoom`, `find`, `act`, `fill`, `pick`, `api`, `--mask-untrusted`, `--confirm-writes`, `shot --annotate`, `pdf`, `har`, `replay`) against real Chrome.
  - `verify: cargo test -p farsite-cli --test cli_e2e`

---

### Phase 8 — Real Firefox Backend (`farsite-bidi`) — 100% Gecko Playwright Parity & Auto-Escalation
Drive real Firefox natively from Rust over official W3C **WebDriver BiDi** with zero custom Firefox C++ forks.

- **8.1 Native Rust WebDriver BiDi client, profile launcher & `farsite install firefox`**
  - Create `crates/farsite-bidi` using `tokio-tungstenite 0.30.0` speaking W3C WebDriver BiDi (`session.new`, `session.subscribe`, multiplexed event routing).
  - Launch Firefox with clean temporary/persistent profile (`prefs.js` configuring downloads, telemetry off, remote BiDi port) and implement `farsite install firefox`.
  - `verify: cargo test -p farsite-bidi --test bidi_suite suite::protocol_and_launch`

- **8.2 Shared preload observer, multi-frame stitching & `PageSnapshot` IR adapter**
  - Inject the exact same preload script (`addEventListener`, `attachShadow`, `MutationObserver`) via `script.addPreloadScript` across all realms.
  - Traverse `browsingContext.getTree` + computed layout/occlusion/ARIA extraction across cross-origin frames to produce our unified `PageSnapshot` IR.
  - `verify: cargo test -p farsite-bidi --test bidi_suite suite::snapshot_and_frames`

- **8.3 Full Playwright Firefox parity**
  - Contexts & auth: `browser.createUserContext`, `storage.getCookies`/`setCookie`, `storageState` save/load, proxy/headers/offline, popups/tabs, `browsingContext.traverseHistory`/`reload`.
  - Input & dialogs: Trusted `input.performActions` (mouse/dblclick/hover/drag/keyboard chords/touch/wheel), `input.setFiles` (uploads), profile-managed downloads, `browsingContext.handleUserPrompt` (`alert`/`confirm`/`prompt`/`beforeunload`).
  - Network & security: `network.addIntercept` (`continueRequest`, `provideResponse`, `failRequest` powering `net mock` + `ceLLMate` `HttpPolicy`), HAR export, native HTTP/2 & HTTP/3.
  - Emulation & artifacts: `browsingContext.setViewport`, `emulation` (UA, locale, timezone, geolocation, permissions, color scheme), `browsingContext.print` (PDF), `browsingContext.captureScreenshot` (+ `shot --annotate`), `log.entryAdded` telemetry, and frame/trace capture.
  - `verify: cargo test -p farsite-bidi --test bidi_suite suite::firefox_live`

- **8.4 Event-driven settling & `storageState` checkpoints/forks on Firefox**
  - Drive `settle()` from BiDi `network` + `browsingContext` + preload `MutationObserver` events.
  - Implement `checkpoint`/`fork`/`rewind` via `storageState` + cached route intercepts in isolated `UserContext`s.
  - `verify: cargo test -p farsite-bidi --test bidi_suite suite::firefox_live`

- **8.5 Cross-engine parity, `--engine auto` escalation & 100-site agent benchmark**
  - Implement `--engine auto`: start in `native` for speed and escalate seamlessly to `chrome` (transferring URL, cookies, and storage) when hitting unsupported Web APIs, WebGL/canvas, or anti-bot walls.
  - Run cross-engine parity tests verifying identical CLI semantics across `native`, `chrome`, and `firefox`, plus a 100-site benchmark tracking **task success rate**, **turns/task**, **tokens/task**, **MB/session**, and **latency**.
  - `verify: cargo test -p farsite-cli --test cli_e2e cross_engine && cargo run -p bench-runner -- --corpus 100 --report benchmarks/latest.json`

---

### Phase 9 — Agent-First Core Ergonomics (Inputs, Racing Wait, Tabs/Popups, Downloads, Virtual Clipboard)
*Goal: close every everyday Playwright & `agent-browser` interaction gap while returning single-turn causal feedback and zero-leak isolation across `native`, `chrome`, and `firefox`.*

- **9.1 Enhanced input primitives with single-turn reveal diffs**
  - Extend `ActionOp` and CLI with `hover`, `dblclick`, `rightclick`, `focus`, `blur`, idempotent `check`/`uncheck`, ref-to-ref `drag-to <dst_ref>`, and keyboard `press <key|combo>` / `keydown` / `keyup` (both element-scoped and page-level).
  - Return causal semantic diffs inline so `hover` / `rightclick` immediately expose newly revealed menus/tooltips with fresh `@g:e` refs, and `press Tab` / `focus` reports the newly focused element's `@g:e` ref, role, and name.
  - `verify: cargo test -p farsite-daemon --test integration forms_and_wait`

- **9.2 Multi-condition racing `wait` with automatic root-cause timeout diagnosis**
  - Implement `farsite wait` supporting `--ref <ref> --state visible|hidden|detached`, `--url <glob>`, `--text <str>`, `--fn <js>`, `--network-idle`, `--timeout <ms>`, and `--any` (race success vs. error states in one call).
  - On timeout, automatically return a compact failure diagnosis (last failed HTTP request, uncaught JS errors, current URL, active dialog/modal) so agents never need a follow-up `diag` round-trip.
  - `verify: cargo test -p farsite-daemon --test integration forms_and_wait`

- **9.3 Full tab lifecycle & zero-setup automatic popup capture**
  - Implement `farsite tab list|new <url>|switch <id>|close [id]` across `native`, `chrome` (CDP `Target.createTarget`/`closeTarget`), and `firefox` (BiDi `browsingContext.create`/`close`).
  - Automatically capture `window.open()` / `<a target="_blank">` popups into the active session without pre-registration and report `popup_opened` directly in the triggering action's diff.
  - `verify: cargo test -p farsite-daemon --test integration tabs_download_clipboard`

- **9.4 Content-aware file downloads & session-isolated virtual clipboard**
  - Implement `farsite download <ref> --out <path>` and `farsite download list`: enforce *ceLLMate* `HttpPolicy`, save to OS-normalized path, and return SHA-256, MIME, byte size, and a bounded agent-readable preview (CSV headers + sample rows, JSON keys/summary, text snippet).
  - Implement `farsite clipboard read|write|copy|paste` backed by a **per-session isolated virtual clipboard** in memory (never touching or leaking the host OS clipboard across parallel sessions).
  - `verify: cargo test -p farsite-daemon --test integration tabs_download_clipboard && cargo test --features live-chrome -p farsite-daemon --test integration tabs_download_clipboard`

---

### Phase 9.5 — Cross-Engine Parity Closure (`native` = `chrome` = `firefox`)
*Goal: close every internal command and emulation gap so switching `--engine native|chrome|firefox` never surprises an agent.*

- **9.5.1 Composite widgets & `--clear-overlays` across Chrome and Firefox**
  - Wire `pick`, `set-date`, `collect`, and `--clear-overlays` on `chrome_bridge.rs` and `firefox_bridge.rs` using the same semantic snapshot + action primitives as `native`.
  - `verify: cargo test -p farsite-daemon --test integration action_ergonomics::chrome_parity_overlays_widgets_and_shadow_api`

- **9.5.2 Shadow API & PII-free Recipe `export`/`replay` across Chrome and Firefox**
  - Wire `api list`, `api call`, `export --recipe`, and `replay` on Chrome and Firefox, recording PII-free `RecipeStep`s on every successful `Act` and replaying against fresh semantic fingerprints with fail-closed drift fallback.
  - `verify: cargo test -p farsite-daemon --test integration action_ergonomics::chrome_recipe_record_export_and_replay && cargo test -p farsite-cli --test cli_e2e trace_and_recipe_replay`

- **9.5.3 Firefox emulation parity (`is_mobile`, `has_touch`, `offline`, `color_scheme`, `reduced_motion`, `throttle`, `grant_permissions`)**
  - Implement full `EmulateConfig` coverage on `farsite-bidi` via W3C BiDi `permissions.setPermission` + `network.addIntercept` offline/throttle handling + `matchMedia`/touch/mobile preload overrides.
  - `verify: cargo test -p farsite-bidi && cargo test -p farsite-daemon --test integration emulation_profiles && cargo test --features live-chrome -p farsite-daemon --test integration emulation_profiles`

---

### Phase 10 — Determinism & Enterprise Networking (Virtual Clock, HAR Replay, WebSocket/SSE, Proxy/Auth/Permissions)
*Goal: deterministic time and offline network control plus enterprise proxy/auth/TLS/Service-Worker parity with automatic secret redaction.*

- **10.1 Virtual clock control (`clock`) with timer inspection & jump-to-next**
  - Implement `farsite clock freeze|set <iso|ms>|fast-forward <ms>|pending|next|resume` across `native`, `chrome`, and `firefox` (`bootstrap.js` + opt-in `preload.js` controller, zero overhead when unused).
  - `clock pending` lists scheduled timeouts/intervals (`due_in_ms`); `clock next` jumps cleanly to the next due timer without guessing durations.
  - `verify: cargo test -p farsite-daemon --test integration clock_and_har`

- **10.2 PII-scrubbed, parameter-resilient HAR replay (`net replay-har`)**
  - Parse HAR 1.2 archives into `MockRule`s wired across `native`, `chrome`, and `firefox`; support `--scrub-pii` on export/replay and `--ignore-params ts,nonce,utm_*` plus explicit unmatched-request diagnostics.
  - `verify: cargo test -p farsite-daemon --test integration clock_and_har`

- **10.3 WebSocket & SSE inspection, heartbeat coalescing, mocking & stream wait (`ws`)**
  - Wrap `WebSocket` and `EventSource` in `bootstrap.js` + `preload.js` with bounded frame ring buffers, automatic heartbeat/keepalive filtering, SSE/JSON-RPC decoding, `ws list|messages|mock|send`, and `ws wait --match <pattern>`.
  - `verify: cargo test -p farsite-daemon --test integration ws_and_enterprise`

- **10.4 Enterprise proxy, HTTP Basic auth, TLS, `--state`, `--grant`, and Service Workers**
  - Add `--proxy <url>`, `--proxy-bypass`, `--http-auth user:pass`, `--ignore-https-errors`, `--state <auth.json>` on `open`, `--grant <perm>` wired end-to-end, and `sw list|clear|block`.
  - Guarantee proxy/auth credentials are automatically redacted from `net`, `har`, `net curl`, and `trace` outputs.
  - `verify: cargo test -p farsite-daemon --test integration ws_and_enterprise`

---

### Phase 11 — Auditing, Passkeys & Testing Differentiators (`a11y`, WebAuthn, Assertions, Schema Extract, Trace Digest)
*Goal: ship pure-Rust accessibility/assertion/schema/trace capabilities and WebAuthn passkeys that outperform JS-injected or GUI-only tools.*

- **11.1 Zero-JS Rust accessibility audit (`a11y`) with real pixel contrast & diffing**
  - Implement `farsite a11y [--wcag aa|aaa] [--check-pixels] [--diff]` over unified `PageSnapshot` (missing accessible names/alt, duplicate IDs, broken `aria-*` refs, heading order, landmarks, and optional rendered-pixel contrast behind text) mapping every violation to `@g:e` refs.
  - `verify: cargo test -p farsite-semantic --test semantic_suite a11y_audit`

- **11.2 WebAuthn / Passkey virtual authenticator (`webauthn`)**
  - Implement `farsite webauthn enable|add-credential|list|clear` via CDP `WebAuthn.*` on Chrome with transparent `--engine auto` escalation and checkpoint credential persistence.
  - `verify: cargo test --features live-chrome -p farsite-daemon --test integration webauthn_and_trace`

- **11.3 CLI assertions (`assert`), ARIA snapshot diffing & zero-LLM schema extraction (`extract --schema`)**
  - Implement `farsite assert text|url|visible|count|a11y|snapshot <region> <baseline.yml>` with compact `+`/`-`/`~` diffs and clean exit codes (`0` pass, `1` fail, `2` error).
  - Add `--schema <json>` to `extract` for deterministic zero-LLM JSON Schema mapping + explicit `missing_fields` gap report.
  - `verify: cargo test -p farsite-semantic --test semantic_suite a11y_audit && cargo test -p farsite-daemon --test integration assertions_and_workflows && cargo test -p farsite-cli --lib parse_a11y_webauthn_assert_schema_and_trace`

- **11.4 Agent-readable Trace Bundle & Post-Mortem Digest (`trace`)**
  - Implement `farsite trace start|stop <out.json>` and `farsite trace inspect <file> [--failures]` producing a `<400`-token root-cause summary (steps, causal diffs, failed requests, JS errors, filmstrip thumbnails).
  - `verify: cargo test -p farsite-daemon --test integration webauthn_and_trace`

---

### Phase 12 — Round 2 Playwright 1.55+ Parity, Batching & Agent CLI Skill (Zero MCP)
*Goal: close the remaining Playwright 1.55+, Puppeteer, and agent-ergonomics gaps while shipping a first-class CLI agent skill instead of any MCP server.*

- **12.1 Attach to existing browser (`--connect`) & persistent profiles (`--profile-dir`)**
  - Support `farsite open --connect <ws-url|http://host:port>` (auto-discovering `/json/version` CDP endpoint) and `farsite session detach` (disconnects cleanly without terminating the external browser).
  - Support `--profile-dir <path>` (OS-normalized persistent Chrome/Firefox user profile with lockfile conflict guard) so IndexedDB, CacheStorage, Service Workers, and device-trust state persist cleanly across runs.
  - `verify: cargo test -p farsite-daemon --test integration connect_and_profiles`

- **12.2 Custom init scripts (`init-script`), extra HTTP headers (`net headers`) & dynamic interception (`net intercept`)**
  - Implement `farsite init-script add|clear <js|@file>` and `farsite net headers set|clear` (auto-redacted in logs/HAR) across `native`, `chrome`, and `firefox`.
  - Upgrade `MockRule` / `net intercept` to support `abort`, `fulfill`, and `continue` with request/response header patching and latency/chaos injection (`--delay-ms`, `--fail-rate`).
  - `verify: cargo test -p farsite-daemon --test integration init_scripts_and_headers`

- **12.3 Pipelined batch execution (`batch`) & iframe-scoped operations (`frames`, `--frame`)**
  - Implement `farsite batch` (JSONL / line-delimited commands over stdin or file) running in a single IPC round-trip with fail-closed short-circuiting and merged causal diff output.
  - Add `farsite frames` listing stitched frame IDs/URLs and `--frame <id|url>` scoping for `eval`, `wait --fn`, and `extract`.
  - `verify: cargo test -p farsite-daemon --test integration batch_and_frames`

- **12.4 Playwright 1.50–1.55 ergonomics & `farsite` CLI Agent Skill (`SKILL.md`)**
  - Add `find --css <sel>` / `--xpath <expr>` escape hatch returning fresh `@g:e` refs, multi-file upload (`ActionOp::Upload { paths: Vec<String> }`), `prefers-contrast` / `forced-colors` emulation, partitioned cookies (`partitionKey` / CHIPS), and `farsite install --list`.
  - Ship a complete, self-contained `skills/farsite/SKILL.md` (and `farsite skill print`) teaching any coding agent how to drive `farsite` purely via CLI with zero MCP overhead.
  - `verify: cargo test --workspace && cargo clippy --workspace --all-targets -- -D warnings`

---

### Future Extension (Post-v1)
- **`--engine webkit` (`farsite-webkit`):** Optional Safari/WebKit parity behind the same `BrowserBackend` trait (`WKWebView` on macOS, `WPE WebKit` on Linux, WebKit Win on Windows).
  - `verify: cargo test -p farsite-webkit --test webkit_suite`

---

## 6. Explicit Non-Goals (v1)

- No browser UI chrome (no URL bar, back/forward buttons, tab strip, bookmarks, or human daily-driver browser features).
- No MCP server or MCP protocol layer.
- No Playwright, Puppeteer, or Node.js runtime dependency.
- No custom C++ browser forks (use official Chrome for Testing via CDP and official Firefox via WebDriver BiDi).
- No PII, credentials, or private page text stored in cross-session caches.
- No silent "self-healing" that loosens checks or clicks unverified fallback targets without failing closed.
