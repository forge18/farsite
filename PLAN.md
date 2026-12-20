# farsite — Engineering Plan

`farsite` is a Rust browser automation CLI and local daemon for coding agents. It drives managed Chrome over CDP, Firefox over WebDriver BiDi, and WebKit over its inspector pipe or the W3C WebDriver fallback. It has no MCP, Playwright, Puppeteer, or Node.js runtime dependency.

## Current product surface

- **Operations & CLI ergonomics:** `doctor`, `daemon status|logs|drain|stop`, `install --list|--update|--clean`, `session list --owner`, `.farsite.toml` / `farsite.toml` config, `completions bash|zsh|fish|powershell`, `skill print|install`, `--max-bytes`/`--cursor` output pagination, `eval --file`/`-`, `tail`, and `batch --continue-on-error` with `--save-as` / `$last_url` / `$last_text` / `$<name>`.
- **Agent workflows:** `handoff`; `wait --region <r> --changed --settle <ms>`; `collect <r> --scroll-all|--next-ref --max-pages --out <path>` and `extract <r> --format csv --out <path>`; `crawl --rps` with `429`/`503` `Retry-After` pacing; `act <ref> --wait-popup click`; `audit-ui` and `a11y --check-keyboard`; `diff-shot <baseline> --mask <ref>`; GraphQL `cassette record|stop|replay|status`; `har-replay`; `extension list|eval|open-popup`; `emulate --device <preset>`.
- **Capture, media & traces:** `shot --clip x,y,w,h --omit-background`; `pdf --page-ranges --scale`; `--fake-video` + `--fake-audio`; `video start|status|stop` (`ffmpeg` muxing with `.mkv` fallback); `trace start|stop|inspect|view --out report.html` (offline HTML trace viewer).
- **Cross-engine parity:** Chrome (CDP), Firefox (BiDi), and WebKit (`--inspector-pipe` on macOS/Linux/Windows with proxy-auth injection/redaction, `workers`/`worker-eval`, and IndexedDB storage-state support), plus shared `farsite-net` loopback mTLS proxy across engines.
- **Downloads and recipes:** `download wait [--out <path>]`; `export --recipe <path> --format json|shell|playwright`; `replay <path>`. The full command reference is [skills/farsite/SKILL.md](skills/farsite/SKILL.md).

## Architecture

The CLI sends typed `IpcRequest` messages to the local daemon. The daemon owns per-session concurrency (avoiding head-of-line blocking across independent sessions), graceful `SIGINT`/`SIGTERM` shutdown and `daemon drain`, bounded rotating logs, and shared dispatch/session-state layers. Chrome, Firefox, and WebKit adapters produce the common semantic snapshot and ref model. Semantic, policy, export, and workflow behavior stays above the browser-specific protocol adapters.

Managed browser hosts are pooled by launch configuration. Chrome, Firefox, and WebKit check `child.try_wait()` and probe protocol/driver health before reuse. An exited or unhealthy host is reaped and dropped so the next `open` launches a replacement. Chrome snapshot refresh keeps the last complete graph until a new snapshot succeeds and retries transient evaluation failures a bounded number of times.

## Production hardening

- `deny.toml` is checked with `cargo deny check advisories licenses bans sources` via the Ubuntu-only `.github/workflows/security.yml`.
- `factory.yml` defines the server-side Factory CI/CD pipeline (`security`, `hygiene-and-lint`, `unit-and-protocol`, plus manual `live-browsers` and `release-build` jobs with tarball + `SHA256SUMS.txt` outputs), alongside `scripts/install.sh` and `packaging/homebrew/farsite.rb`.
- Private exports, profile locks, encrypted `storage-state save --encrypt`, and sensitive state reject symlinked paths and use staged, atomic owner-only writes (`0o600` on Unix, owner-only DACL via Win32 `advapi32` on Windows). IPC socket directories and endpoints also enforce private permissions.
- Shared secret scrubbing (`redact.rs`) strips known vault secrets and sensitive headers from HAR exports and trace bundles before writing to disk.
- The CLI and daemon negotiate `IPC_PROTOCOL_VERSION = 2` (auto-restarting idle mismatched daemons) and enforce a 16 MiB IPC wire frame cap with malformed-input resilience.
- Browser installers verify SHA-256 digests (`farsite-cdp`, `farsite-bidi`, `farsite-webkit`), allowlist download hosts, validate ZIP member paths against traversal/symlinks, and map broader Linux distro families (`ID_LIKE` / `UBUNTU_CODENAME`) for WebKit.
- WebKit inspector base64-encoded request bodies (`postData`) are decoded into network history, route matching, upstream fetches, and GraphQL cassette signatures.

## Verification

```sh
cargo test -p farsite-testkit
cargo test -p farsite-game-testkit --lib
cargo test -p farsite-daemon --test integration lifecycle_and_settling
cargo clippy --workspace --all-targets -- -D warnings
cargo deny --frozen check advisories licenses bans sources
dx-pipeline validate
python3 -m py_compile tools/verify_web_features.py
FARSITE_BIN=target/debug/farsite python3 tools/verify_web_features.py
```
