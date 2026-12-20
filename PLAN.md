# farsite — Engineering Plan

`farsite` is a Rust browser automation CLI and local daemon for coding agents. It drives managed Chrome over CDP, Firefox over WebDriver BiDi, and WebKit over its inspector pipe or the W3C WebDriver fallback. It has no MCP, Playwright, Puppeteer, or Node.js runtime dependency.

## Current product surface

- **Agent workflows:** `handoff`; `wait --region <r> --changed --settle <ms>`; `collect <r> --out <path>` and `extract <r> --format csv --out <path>`; `act <ref> --wait-popup click`; `audit-ui`; `diff-shot <baseline> --mask <ref>`; GraphQL `cassette record|stop|replay|status`.
- **Browser and session workflows:** `open`, `map`, `zoom`, `find`, `act`, `tab`, `session`, `install --list`, `install chrome|firefox|webkit`, and per-session browser selection with `--engine chrome|firefox|webkit|auto`.
- **Downloads and recipes:** `download wait [--out <path>]`; `export --recipe <path> --format json|shell|playwright`; `replay <path>`.
- **Other agent tools:** extraction and collection, semantic waits, screenshots and masked visual diffs, storage, network inspection and replay, accessibility and security audits, and traces. The full command reference is [skills/farsite/SKILL.md](skills/farsite/SKILL.md).

## Architecture

The CLI sends typed `IpcRequest` messages to the local daemon. The daemon owns sessions and routes engine operations through shared dispatch and session-state layers. Chrome, Firefox, and WebKit adapters produce the common semantic snapshot and ref model. Semantic, policy, export, and workflow behavior stays above the browser-specific protocol adapters.

Managed browser hosts are pooled by launch configuration. Chrome and Firefox check their protocol connection before reusing a host; WebKit checks driver status. A failed health probe drops the host, and a subsequent `open` launches a replacement. Chrome snapshot refresh keeps the last complete graph until a new snapshot succeeds and retries transient evaluation failures a bounded number of times.

## Production hardening

- `deny.toml` is checked with `cargo deny check advisories licenses bans sources`.
- `.github/workflows/ci.yml` runs hygiene, security, clippy, test, and platform-matrix checks. `.github/workflows/release.yml` builds and publishes tagged platform artifacts.
- Private exports and sensitive state use staged, atomic owner-only writes; Unix files are created with mode `0o600`. IPC socket directories and endpoints also enforce private permissions.
- `farsite-proto` defines `IPC_PROTOCOL_VERSION = 2`. A CLI-to-daemon version handshake is not wired yet.
- WebKit archive extraction does not yet validate ZIP member paths before invoking the platform extractor. Add Zip-Slip validation before relying on the installer for untrusted archives.
- WebKit inspector network events can omit request bodies, so cassette replay may match by HTTP method and URL rather than GraphQL operation and variables.
- Browser wrapper crates keep their child handles private. Chrome and Firefox currently detect a crashed host through protocol health probes, then reap it in `close`; they do not directly call `child.try_wait()` from the daemon bridge.

## Remaining work

1. Add an IPC startup handshake that compares the CLI and daemon protocol versions and returns a clear mismatch error.
2. Validate every WebKit archive member path before extraction on macOS, Linux, and Windows.
3. Expose child-process liveness checks in the browser process APIs so daemon bridges can use `try_wait()` to reap an already-exited child before reuse.
4. Preserve WebKit request bodies in network history so its cassette recorder can use GraphQL operation and variable matching.

## Verification

```sh
cargo test -p farsite-testkit
cargo test -p farsite-daemon --test integration lifecycle_and_settling
cargo clippy --workspace --all-targets -- -D warnings
python3 -m py_compile tools/verify_web_features.py
FARSITE_BIN=target/debug/farsite python3 tools/verify_web_features.py
```
