# farsite — Engineering Plan

`farsite` is a Rust browser automation CLI and local daemon for coding agents. It drives managed Chrome over CDP, Firefox over WebDriver BiDi, and WebKit over its inspector pipe or the W3C WebDriver fallback. It has no MCP, Playwright, Puppeteer, or Node.js runtime dependency.

## Current product surface

- **Agent workflows:** `handoff`; `wait --region <r> --changed --settle <ms>`; `collect <r> --out <path>` and `extract <r> --format csv --out <path>`; `act <ref> --wait-popup click`; `audit-ui`; `diff-shot <baseline> --mask <ref>`; GraphQL `cassette record|stop|replay|status`.
- **Browser and session workflows:** `open`, `map`, `zoom`, `find`, `act`, `tab`, `session`, `install --list`, `install chrome|firefox|webkit`, and per-session browser selection with `--engine chrome|firefox|webkit|auto`.
- **Downloads and recipes:** `download wait [--out <path>]`; `export --recipe <path> --format json|shell|playwright`; `replay <path>`.
- **Other agent tools:** extraction and collection, semantic waits, screenshots and masked visual diffs, storage, network inspection and replay, accessibility and security audits, and traces. The full command reference is [skills/farsite/SKILL.md](skills/farsite/SKILL.md).

## Architecture

The CLI sends typed `IpcRequest` messages to the local daemon. The daemon owns sessions and routes engine operations through shared dispatch and session-state layers. Chrome, Firefox, and WebKit adapters produce the common semantic snapshot and ref model. Semantic, policy, export, and workflow behavior stays above the browser-specific protocol adapters.

Managed browser hosts are pooled by launch configuration. Chrome, Firefox, and WebKit check `child.try_wait()` and probe their protocol/driver before reuse. An exited or unhealthy host is reaped and dropped so the next `open` launches a replacement. Chrome snapshot refresh keeps the last complete graph until a new snapshot succeeds and retries transient evaluation failures a bounded number of times.

## Production hardening

- `deny.toml` is checked with `cargo deny check advisories licenses bans sources`.
- `.github/workflows/ci.yml` runs hygiene, security, clippy, test, and platform-matrix checks. `.github/workflows/release.yml` builds and publishes tagged platform artifacts.
- Private exports, profile locks, and sensitive state reject symlinked paths and use staged, atomic owner-only writes (`0o600` on Unix). IPC socket directories and endpoints also enforce private permissions.
- The CLI and daemon negotiate `IPC_PROTOCOL_VERSION = 2` (auto-restarting idle mismatched daemons) and enforce a 16 MiB IPC wire frame cap with malformed-input resilience.
- The WebKit installer enforces a `cdn.playwright.dev` host allowlist and validates every ZIP member path against traversal and symlinks before invoking extraction.
- WebKit inspector network events can omit request bodies, so cassette replay may match by HTTP method and URL rather than GraphQL operation and variables.

## Known engine caveat

- Preserve WebKit request bodies in network history (via `Network.getRequestPostData`) when WebKit inspector omits `postData`, so cassette replay can always match by GraphQL operation and variables on WebKit as well as Chrome and Firefox.

## Verification

```sh
cargo test -p farsite-testkit
cargo test -p farsite-daemon --test integration lifecycle_and_settling
cargo clippy --workspace --all-targets -- -D warnings
python3 -m py_compile tools/verify_web_features.py
FARSITE_BIN=target/debug/farsite python3 tools/verify_web_features.py
```
