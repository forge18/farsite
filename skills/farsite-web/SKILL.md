---
name: farsite-web
description: Drive headless or chromeless web browsers (real Chrome via CDP (default), real Firefox via WebDriver BiDi, real WebKit via its inspector pipe or W3C WebDriver) purely through the `farsite-web` CLI with zero MCP, Playwright, or Node.js overhead.
---

# `farsite-web` — Agent-First Browser CLI Skill

`farsite-web` is a standalone Rust browser automation CLI + local daemon under the Farsite umbrella, designed for coding agents.
Default execution uses **real Chrome** through CDP (preferring `chrome-headless-shell` in headless mode when installed, unless `--headed`, `--extension`, or `FARSITE_CHROME_PATH` is set). Use `--engine firefox` for WebDriver BiDi or `--engine webkit` for the managed WebKit browser launched with its internal `--inspector-pipe` argument. Set `FARSITE_WEBKIT_WEBDRIVER=1` to use the WebDriver fallback.

## Core Agent Loop (Minimal Tokens)

1. **Open or navigate a page** -> receives a compact semantic `RegionMap` (stable region IDs such as `r123`):
   ```bash
   farsite-web open https://example.com
   farsite-web goto https://example.com/settings
   farsite-web open https://example.com --engine chrome --clear-overlays
   farsite-web open https://example.com --state auth.json --grant geolocation
   ```
2. **Locate actionable targets** -> get fresh snapshot-qualified refs (`@t<tab>:d<epoch>:g<gen>:e<id>`; legacy `@g<gen>:e<id>` is also accepted):
   ```bash
   farsite-web find "Sign in" --role button --exact --visible --strict
   farsite-web zoom r1
   farsite-web find --css ".row[data-id='42'] .edit"
   farsite-web find --xpath "//button[contains(.,'Save')]"
   ```
3. **Act & read causal semantic diff** (single turn, no full re-dump; optional inline `--expect` postconditions or `--wait-popup` for OAuth/SSO popups):
   ```bash
   farsite-web act @g1:e5 click --expect "url~/done" --expect "text~Saved" --expect "net-ok:/api/save"
   farsite-web act @g1:e6 --wait-popup --popup-timeout 5000 click  # adopts popup & auto-returns to opener on close
   farsite-web act @g1:e8 hover            # reveals dropdowns/tooltips inline in diff
   farsite-web act @g1:e9 type "alice" --clear
   farsite-web act @g1:e10 check           # idempotent checkbox check / uncheck
   farsite-web act @g1:e11 drag-to @g1:e20 # ref-to-ref drag and drop
   farsite-web press Tab                   # reports newly focused @g:e ref in diff
   farsite-web fill r1 email=a@b.com password=secret
   farsite-web pick @g2:e4 "Austin"
   farsite-web set-date @g2:e7 2026-12-25
   ```
4. **Wait deterministically** (race success vs. error states, or watch semantic region changes; auto-diagnoses timeouts):
   ```bash
   farsite-web wait --text "Order Confirmed" --url "**/checkout/done*" --any --timeout 8000
   farsite-web wait --ref @g2:e9 --state visible --network-idle
   farsite-web wait --region r3 --changed --settle 500
   ```
5. **Extract & collect structured data** (zero-LLM JSON Schema extraction, Markdown/Table/CSV/JSONL, or zero-context `--out` streaming):
   ```bash
   farsite-web extract r1 --format table
   farsite-web extract r1 --format csv --out table.csv
   farsite-web extract r1 --schema '{"type":"object","properties":{"title":{"type":"string"},"price":{"type":"number"}},"required":["title","price"]}'
   farsite-web collect r2 --limit 200 --out rows.jsonl --format jsonl
   ```

## High-Value Capabilities

| Capability | Commands |
| :--- | :--- |
| **Batched reads, stdio, tail & handoff** | `farsite-web stdio` (persistent NDJSON stdin/stdout command loop over one daemon socket, preserving outer session/policy/guardrail restrictions) · `farsite-web query --include map,health,net:failed,console:error,shot` (`RegionMap` auto-flags `soft_404`/`login_wall`/`challenge_gate`/`empty_shell`/`rate_limited` with `handoff=human` when non-ready, 0 extra tokens on healthy pages) · `farsite-web tail [--console] [--network] [--errors] [--duration 1500] [--limit 100]` (live event stream) · `farsite-web handoff [--until-url "**/home"] [--keep-headed] [--save-state auth.json]` (opens headed window with session state, waits until gate clears, saves private state, returns headless) · `farsite-web batch --file steps.jsonl [--continue-on-error]` (supports `--save-as <name>`, `$last_ref`, `$last_url`, `$last_text`, `$<name>`) |
| **Bidirectional visual probe** | `farsite-web probe @g1:e2 @g1:e5 --padding 8 --base64` (stitched labeled micro-crop strip) · `farsite-web probe --at 120,240` (reverse hit-test -> stacked `@g:e` refs) · `farsite-web probe --box 10,20,300,150` (spatial box query) |
| **Tabs & OAuth popups** | `farsite-web tab list\|new <url>\|switch <id>\|close [id]` · `farsite-web act @ref [--popup-timeout 5000] --wait-popup click` (adopts popup tab, activates it, and auto-returns focus to the opener tab when the popup closes) |
| **Frames** | `farsite-web frames` · `farsite-web frame switch <id>\|main\|current` · `farsite-web --frame 1 eval "document.title"` |
| **Element queries & input** | `farsite-web get text\|html\|value\|attr\|box\|styles\|title\|url\|count` · `farsite-web is visible\|enabled\|checked @ref` · `farsite-web find --label\|--placeholder\|--testid\|--alt\|--title` · `farsite-web find "Save" --role button --has-text "Save" --visible --strict` · `farsite-web find --role button --nth 0` (zero-based document order; negative indices count from the end) · `farsite-web find --above\|--below\|--left-of\|--right-of\|--near @ref` · `farsite-web find --css "host >>> .btn"` (deep open/closed Shadow DOM piercing by default) · `farsite-web find --adaptive <key>` / `farsite-web act @ref --adaptive <key> click` · `farsite-web mouse move\|down\|up\|wheel` · `farsite-web touch tap 120 240` · `farsite-web touch pinch 120 240 --start-distance 40 --end-distance 100` · `farsite-web file-chooser set ./report.csv` / `status` / `clear` (set before clicking the chooser trigger) · `farsite-web scroll down\|up 500 [--ref @container]` · `farsite-web scrollintoview @ref` · `farsite-web type "text"` (React/Vue native value setter + `contenteditable` `beforeinput`/`InputEvent` support) |
| **Content, links, collect & crawl** | `farsite-web read --format md\|text\|json` (Readability boilerplate-stripped Markdown) · `farsite-web collect <r> --scroll-all\|--next-ref @ref --max-pages 10 --out rows.jsonl` (paginated/virtualized deduped list collection) · `farsite-web links --same-origin --check-broken --sitemap` · `farsite-web crawl <url> --max-pages 20 --max-depth 2 --rps 2` (per-origin `robots.txt` cache, Crawl-delay + `429`/`503` `Retry-After` pacing, final redirect URL checks, and `HttpPolicy`) |
| **DevTools, vitals, extensions & eval** | `farsite-web eval --file script.js` / `eval -` (stdin) · `farsite-web vitals` (`LCP`, `CLS`, `INP`, `FCP`, `TTFB` + Good/Poor grades) · `farsite-web assert vitals --lcp-ms 2500 --cls 0.1` · `farsite-web memory --set-baseline` / `--diff-baseline` · `farsite-web --engine chrome cdp Page.getNavigationHistory` · `farsite-web --engine firefox bidi browsingContext.getTree` · `farsite-web workers` (Chrome, Firefox, and WebKit) / `farsite-web worker-eval <worker-id> "self.location.href"` (Chrome and WebKit; Firefox Gecko BiDi currently rejects `script.evaluate` on worker realms) · `farsite-web extension list\|eval <expr>\|open-popup <id>` (Chrome MV3 extensions) · `farsite-web audit-security` · `farsite-web window get\|maximize\|minimize\|fullscreen\|restore\|rect` |
| **Downloads & clipboard** | `farsite-web download get @g1:e3 --out report.csv` (SHA-256 + CSV/JSON preview) · `farsite-web download wait [--out report.csv]` (wait for the next action-triggered download) · `farsite-web clipboard write\|read\|copy\|paste` (session-isolated) |
| **Visuals, PDF & audio/video** | `farsite-web shot --annotate --clip 0,0,640,480 --omit-background --mask @g1:e2 --animations disabled --base64` · `--filmstrip --shot-start before --shot-duration 1500` · `farsite-web diff-shot base.png [--mask @g1:e2]` · `farsite-web pdf out.pdf --format A4 --landscape --margin 12mm --page-ranges 1-3 --scale 0.8` · `farsite-web highlight @ref` · `farsite-web listen --duration 2000 --transcribe` · `farsite-web speech "search flights"` · `--fake-audio mic.wav` / `--fake-video cam.y4m` · `farsite-web video start recording.mp4` (`ffmpeg` muxing with `.mkv` fallback) / `status` / `stop` |
| **Canvas/WebGL/SVG scenes** | `farsite-web scene [@canvas_or_svg_ref] [--limit 64]` (auto-inspects custom `window.__farsiteScene()`, Phaser 3, Three.js 3D->2D projection + raycast occlusion, PixiJS, and D3/SVG `__data__`; `webglcontextlost` captured in `diag`) · `farsite-web media list` · `farsite-web media play @ref` / `pause @ref` / `seek @ref 10` / `mute @ref true` / `volume @ref 0.5` / `rate @ref 1.5` · `farsite-web clock step [FRAMES] [--fps 60]` (deterministic `requestAnimationFrame` frame stepping) |
| **Virtual clock & coverage** | `farsite-web clock freeze\|set\|pending\|next\|fast-forward 5000\|step 3 --fps 60\|resume` · `farsite-web coverage start\|stop` (V8 precise JS coverage and native CSS rule coverage on Chromium; Firefox/WebKit return `supported: false` for coverage results) |
| **Network, HAR, Cassettes & WS** | `farsite-web net list\|inspect <id>\|body <id>\|curl <id>\|route-list\|route-hits [pat]\|unroute [pat]\|headers set\|intercept <pat> [--stage response --patch-json <json>\|--replace-body <str>]` · `farsite-web assert route-hits <pat> <n>` · `farsite-web wait --request <glob> --response <glob> --status 200` · `farsite-web har out.har --scrub-pii` (auto-scrubs vault secrets) · `farsite-web har-replay out.har --ignore-params ts,utm_* --strict` (alias for `net replay-har`) · `farsite-web cassette record <file>\|stop\|replay <file> [--passthrough]\|status` · `farsite-web ws list\|messages\|mock\|send\|wait --match <pat>` |
| **Storage, vault & connect** | `farsite-web storage cookies\|local\|session list\|get\|set\|delete\|clear` · `farsite-web storage indexeddb list\|inspect <db> <store>\|get <db> <store> <key>\|put <db> <store> <value>\|delete-key <db> <store> <key>\|delete <db>\|clear` · `farsite-web storage cache list\|inspect <cache> <url>\|delete <cache>\|clear` · `farsite-web storage-state save auth.json [--encrypt]` / `load auth.json` (Chrome, Firefox, and WebKit capture cookies, storage, and IndexedDB; encrypted files decrypt automatically) · `farsite-web vault set\|set-totp <name> <val> [--origin https://app.example.com]` · `farsite-web vault list\|delete\|fill\|fill-totp <name> <ref>` · `--proxy <url> --http-auth user:pass --client-cert origin=cert.pem --client-key key.pem --ignore-https-errors` · `farsite-web targets --connect <url>` + `farsite-web attach-target [<id> \| --url-match <pat>] --connect <url>` · `farsite-web session detach` · `--profile-dir ./my-profile` |
| **Emulation & injection** | `farsite-web emulate --device "iPhone 15" [--viewport 1280x720] [--media print]` (named presets with field overrides; inspect `applied`, `js_shimmed`, and `unsupported` in JSON; actual CPU throttling is Chromium-only) · `farsite-web set-content "<h1>Hi</h1>"` · `farsite-web add-style-tag --content "..."` · `farsite-web add-script-tag --path ./s.js` |
| **Security & guardrails** | `--dry-run` · `--confirm-writes` · `--expect <url~\|url=\|text~\|!text~\|title~\|selector=\|net-ok:\|no-net-error>` · `--allow-origin https://app.test` · `--block-origin analytics.test` · `--read-only-http` · `--mask-untrusted` (UCM v2 also masks prompt-injected `aria-label`/`title` divergence) |
| **Testing, a11y & traces** | `farsite-web a11y --wcag aa --check-pixels --check-keyboard --diff` · `farsite-web audit-ui [--no-contrast]` (overflow, clipped text, overlapping interactive controls, broken images/fonts, keyboard focus traps, and contrast) · `farsite-web assert [--not] [--timeout 3000] text\|url\|title\|visible\|value\|attr\|css\|class\|focused\|editable\|checked\|enabled\|count\|a11y\|snapshot` (exit `0` pass, `1` fail, `2` error) · `farsite-web webauthn enable\|add-credential\|list\|clear` · `farsite-web trace start\|stop out.json\|inspect out.json --failures\|view out.json --out report.html` |
| **Checkpoints & recipes** | `farsite-web checkpoint <name>` · `farsite-web fork <name>` · `farsite-web rewind <name>` · `farsite-web export --recipe flow.json --format json\|shell\|playwright` · `farsite-web replay flow.json` (verifies the recorded origin and unique live targets; stops on any failed step with exit 1) |
| **Shadow API & scripts** | `farsite-web scan-js` · `farsite-web api list` · `farsite-web api call <id>` · `farsite-web init-script add "window.__flag=1"` · `farsite-web sw list\|clear\|block` |
| **Ops, config & browsers** | `farsite-web doctor` · `farsite-web install --list\|--update <engine>\|--clean [engine]` · `farsite-web session list [--owner <tag>]\|close [name]\|close-all` · `farsite-web daemon status\|logs [--lines 100]\|drain [--timeout-ms 30000]\|stop` · `farsite-web completions bash\|zsh\|fish\|powershell` · `farsite-web skill print\|install [--target claude\|codex\|agents\|all]` · `.farsite.toml` / `farsite.toml` project defaults · `--max-bytes <n> --cursor <off>` output budgeting |

## Runtime and release notes

Managed hosts check `try_wait()` and protocol/driver health before reuse. Exited or unhealthy browser hosts are reaped and dropped so the next `open` launches a replacement. Chrome snapshot refresh retries transient evaluation failures and retains the last completed graph until refresh succeeds.

`deny.toml` is checked by `cargo deny check advisories licenses bans sources` (automated on GitHub Actions only for security via `.github/workflows/security.yml`); server-side CI/CD is pre-staged in `factory.yml`. Sensitive files and profile locks reject symlinked paths and use staged atomic writes (`0o600` on Unix). The CLI and daemon negotiate `IPC_PROTOCOL_VERSION = 2` with a 16 MiB frame cap and automatic restart on idle version mismatch. The WebKit installer validates download hosts and ZIP member paths before extraction.

## Batch reference substitution

For `farsite-web batch --file steps.jsonl`, command lines can resolve refs from previous steps:

```text
find "Sign in" --role button --exact --strict
act $last_ref click
```

A failed step or unresolved reference stops the batch. Use a unique find before an action so the ref is unambiguous.

## Parameterized recipes

Exported recipes retain parameter slot names instead of typed values or file paths. Supply values in the session with `farsite-web env set input_value "alice"` (and `option_value` or `file_path` for select/upload). A recipe can use `{{key}}` in an inline action such as `type:Hello {{name}}`, a target name, the initial `route_template`, or an `expected_url_pattern`. Set the corresponding session variable before running `farsite-web replay flow.json`. A recipe may also supply a top-level `params` object of string values, overridden by session variables. Missing parameters fail before any action runs. Replay applies the current session HTTP policy and action guardrails.

## Agent Best Practices

- **Chrome is the default.** Inspect adapter-specific capabilities before relying on browser emulation, coverage, or worker access.
- **Always pass `--session <name>`** when running parallel agent tasks to isolate managed sessions, including cookies, storage, virtual clipboard, and tabs. WebKit WebDriver isolation depends on the driver (Safari permits one concurrent automation session); attached browsers and persistent profiles retain their existing browser state.
- **Use `--fields` with `--json`** (e.g. `farsite-web --json --fields hits,count find "Checkout"`) to keep responses compact.
- **Never ignore `StaleRef`:** after any mutation or navigation, copy the new qualified refs from the causal diff or run `find`/`zoom`.
- **Clean up long-lived sessions** with `farsite-web session close <name>` (or `session detach` for `--connect` external browsers).
