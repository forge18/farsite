---
name: farsite
description: Drive headless or chromeless web browsers (native Rust engine, real Chrome via CDP, real Firefox via WebDriver BiDi, real WebKit/Safari via W3C WebDriver) purely through the `farsite` CLI with zero MCP, Playwright, or Node.js overhead.
---

# `farsite` — Agent-First Browser CLI Skill

`farsite` is a standalone Rust browser automation CLI + local daemon designed for coding agents.
Default execution uses the fast built-in **native Rust engine** (`--engine native`); switch to `--engine chrome`, `--engine firefox`, `--engine webkit`, or `--engine auto` when real Chromium/Gecko/WebKit rendering, WebGL, WebAuthn, or browser extensions are needed.

## Core Agent Loop (Minimal Tokens)

1. **Open a page** -> receives a compact semantic `RegionMap` (`r0`, `r1`, ...):
   ```bash
   farsite open https://example.com
   farsite open https://example.com --engine chrome --clear-overlays
   farsite open https://example.com --state auth.json --grant geolocation
   ```
2. **Locate actionable targets** -> get fresh snapshot-qualified refs (`@g<gen>:e<id>`):
   ```bash
   farsite find "Sign in" --role button --limit 5
   farsite zoom r1
   farsite find --css ".row[data-id='42'] .edit"
   farsite find --xpath "//button[contains(.,'Save')]"
   ```
3. **Act & read causal semantic diff** (single turn, no full re-dump; optional inline `--expect` postconditions):
   ```bash
   farsite act @g1:e5 click --expect "url~/done" --expect "text~Saved" --expect "net-ok:/api/save"
   farsite act @g1:e8 hover            # reveals dropdowns/tooltips inline in diff
   farsite act @g1:e9 type "alice" --clear
   farsite act @g1:e10 check           # idempotent checkbox check / uncheck
   farsite act @g1:e11 drag-to @g1:e20 # ref-to-ref drag and drop
   farsite press Tab                   # reports newly focused @g:e ref in diff
   farsite fill r1 email=a@b.com password=secret
   farsite pick @g2:e4 "Austin"
   farsite set-date @g2:e7 2026-12-25
   ```
4. **Wait deterministically** (race success vs. error states; auto-diagnoses timeouts):
   ```bash
   farsite wait --text "Order Confirmed" --url "**/checkout/done*" --any --timeout 8000
   farsite wait --ref @g2:e9 --state visible --network-idle
   ```
5. **Extract structured data** (zero-LLM JSON Schema extraction or Markdown/Table):
   ```bash
   farsite extract r1 --format table
   farsite extract r1 --schema '{"type":"object","properties":{"title":{"type":"string"},"price":{"type":"number"}},"required":["title","price"]}'
   ```

## High-Value Capabilities

| Capability | Commands |
| :--- | :--- |
| **Batched reads & health** | `farsite query --include map,health,net:failed,console:error,shot` (`RegionMap` auto-flags `soft_404`/`login_wall`/`challenge_gate`/`empty_shell`/`rate_limited` with `handoff=human` when non-ready, 0 extra tokens on healthy pages) · `farsite batch --file steps.jsonl` |
| **Bidirectional visual probe** | `farsite probe @g1:e2 @g1:e5 --padding 8 --base64` (stitched labeled micro-crop strip) · `farsite probe --at 120,240` (reverse hit-test -> stacked `@g:e` refs) · `farsite probe --box 10,20,300,150` (spatial box query) |
| **Tabs & auto-popups** | `farsite tab list\|new <url>\|switch <id>\|close [id]` (`window.open` popups auto-attach and appear as `popup_opened` in diffs) |
| **Frames** | `farsite frames` · `farsite frame switch <id>\|main\|current` · `farsite --frame 1 eval "document.title"` |
| **Element queries & input** | `farsite get text\|html\|value\|attr\|box\|styles\|title\|url\|count` · `farsite is visible\|enabled\|checked @ref` · `farsite find --label\|--placeholder\|--testid\|--alt\|--title` · `farsite find --above\|--below\|--left-of\|--right-of\|--near @ref` · `farsite find --css "host >>> .btn"` (deep open/closed Shadow DOM piercing by default) · `farsite find --adaptive <key>` / `farsite act @ref --adaptive <key> click` · `farsite mouse move\|down\|up\|wheel` · `farsite scroll down\|up 500 [--ref @container]` · `farsite scrollintoview @ref` · `farsite type "text"` (React/Vue native value setter + `contenteditable` `beforeinput`/`InputEvent` support) |
| **Content, links & crawl** | `farsite read --format md\|text\|json` (Readability boilerplate-stripped Markdown) · `farsite links --same-origin --check-broken --sitemap` · `farsite crawl <url> --max-pages 20 --max-depth 2` (respects `robots.txt` & `HttpPolicy`) |
| **DevTools, vitals & memory** | `farsite vitals` (`LCP`, `CLS`, `INP`, `FCP`, `TTFB` + Good/Poor grades) · `farsite assert vitals --lcp-ms 2500 --cls 0.1` · `farsite memory --set-baseline` / `--diff-baseline` (JS heap, DOM nodes, event listeners, detached-DOM leak probe) · `farsite audit-security` (CSP, HSTS, XFO, nosniff, mixed content, CORS, cookie flags) · `farsite window get\|maximize\|minimize\|fullscreen\|restore\|rect` |
| **Downloads & clipboard** | `farsite download get @g1:e3 --out report.csv` (SHA-256 + CSV/JSON preview) · `farsite clipboard write\|read\|copy\|paste` (session-isolated) |
| **Visuals, PDF & audio** | `farsite shot --annotate --mask @g1:e2 --animations disabled --base64` · `--filmstrip --shot-start before --shot-duration 1500` · `farsite diff-shot base.png` · `farsite pdf out.pdf --format A4 --landscape --margin 12mm` · `farsite highlight @ref` · `farsite listen --duration 2000 --transcribe` · `farsite speech "search flights"` |
| **Canvas/WebGL/SVG scenes** | `farsite scene [@canvas_or_svg_ref] [--limit 64]` (auto-inspects custom `window.__farsiteScene()`, Phaser 3, Three.js 3D->2D projection + raycast occlusion, PixiJS, and D3/SVG `__data__`; `webglcontextlost` captured in `diag`) · `farsite clock step [FRAMES] [--fps 60]` (deterministic `requestAnimationFrame` frame stepping) |
| **Virtual clock & coverage** | `farsite clock freeze\|set\|pending\|next\|fast-forward 5000\|step 3 --fps 60\|resume` · `farsite coverage start\|stop` |
| **Network, HAR & WS** | `farsite net list\|inspect <id>\|body <id>\|curl <id>\|route-list\|route-hits [pat]\|unroute [pat]\|headers set\|intercept <pat> [--stage response --patch-json <json>\|--replace-body <str>]` · `farsite assert route-hits <pat> <n>` · `farsite wait --request <glob> --response <glob> --status 200` · `farsite har out.har --scrub-pii` · `farsite net replay-har out.har --ignore-params ts,utm_* --strict` · `farsite ws list\|messages\|mock\|send\|wait --match <pat>` |
| **Storage, vault & connect** | `farsite storage cookies\|local\|session\|indexeddb\|cache list\|get\|set\|delete\|clear` · `farsite vault set\|set-totp <name> <val> [--origin https://app.example.com]` · `farsite vault list\|delete\|fill\|fill-totp <name> <ref>` (HMAC-authenticated origin binding fails closed on wrong origin) · `--proxy <url> --http-auth user:pass --ignore-https-errors` · `farsite targets --connect <url>` + `farsite attach-target [<id> \| --url-match <pat>] --connect <url>` (attach directly to existing Electron, WebView2/Tauri, CEF, Qt WebEngine, Android/MAUI WebView, or extension windows; Linux Tauri via `FARSITE_TAURI_APP` / `FARSITE_WEBKIT_CAPABILITIES`) · `farsite session detach` · `--profile-dir ./my-profile` |
| **Emulation & injection** | `farsite emulate --viewport 1280x720 --media print --cpu-throttle 4 --clear-permissions` · `farsite set-content "<h1>Hi</h1>"` · `farsite add-style-tag --content "..."` · `farsite add-script-tag --path ./s.js` |
| **Security & guardrails** | `--dry-run` · `--confirm-writes` · `--expect <url~\|url=\|text~\|!text~\|title~\|selector=\|net-ok:\|no-net-error>` · `--allow-origin https://app.test` · `--block-origin analytics.test` · `--read-only-http` · `--mask-untrusted` (UCM v2 also masks prompt-injected `aria-label`/`title` divergence) |
| **Testing & auditing** | `farsite a11y --wcag aa --check-pixels --diff` · `farsite assert [--not] text\|url\|title\|visible\|value\|attr\|css\|checked\|enabled\|count\|a11y\|snapshot` (exit `0` pass, `1` fail, `2` error) · `farsite webauthn enable\|add-credential\|list\|clear` · `farsite trace start\|stop out.json\|inspect out.json --failures` |
| **Checkpoints & recipes** | `farsite checkpoint <name>` · `farsite fork <name>` · `farsite rewind <name>` · `farsite export --recipe flow.json` · `farsite replay flow.json` |
| **Shadow API & scripts** | `farsite scan-js` · `farsite api list` · `farsite api call <id>` · `farsite init-script add "window.__flag=1"` · `farsite sw list\|clear\|block` |
| **Lifecycle & browsers** | `farsite install --list` · `farsite install chrome\|firefox\|webkit` · `farsite session list\|close [name]\|close-all` · `farsite daemon status\|stop` |

## Agent Best Practices

- **Prefer `native` first** (sub-millisecond startup, <1 MB/session); escalate to `--engine chrome` or `--engine firefox` only when needed.
- **Always pass `--session <name>`** when running parallel agent tasks so cookies, storage, clipboard, and tabs stay strictly isolated.
- **Use `--fields` with `--json`** (e.g. `farsite --json --fields hits,url find "Checkout"`) to keep responses compact.
- **Never ignore `StaleRef`:** after any mutation or navigation, use the new `@g<next>:e<id>` refs from the causal diff or run `find`/`zoom`.
- **Clean up long-lived sessions** with `farsite session close <name>` (or `session detach` for `--connect` external browsers).
