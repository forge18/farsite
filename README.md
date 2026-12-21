# farsite

`farsite` is a Rust CLI and local daemon for browser automation by coding agents. It drives Chrome through CDP, Firefox through WebDriver BiDi, and WebKit through its inspector pipe or W3C WebDriver fallback. There is no MCP, Playwright, Puppeteer, or Node.js runtime dependency.

## Quick start

```sh
farsite doctor
farsite install --list
farsite open https://example.com
farsite goto https://example.com/login
farsite find "Sign in" --role button --strict
farsite act @g1:e5 click
```

Use `--json` for structured output, `--max-bytes <n>` / `--cursor <off>` for bounded output pagination, `--session <name>` + `--owner <tag>` to isolate and attribute browser state, and `.farsite.toml` / `farsite.toml` for project defaults (CLI flags always win). Select an engine with `--engine chrome|firefox|webkit` (headless Chrome automatically prefers `chrome-headless-shell` when installed unless `--headed`, `--extension`, or `FARSITE_CHROME_PATH` is used). For low-latency multi-command loops over a persistent socket, run `farsite stdio` with one CLI or JSON command per line.

Generate shell completions with `farsite completions bash|zsh|fish|powershell` and install the built-in agent skill with `farsite skill install --target claude|codex|agents|all`.

## Agent workflows

- Environment preflight & browser lifecycle: `doctor`, `install --update <engine>`, `install --clean [engine]`, `daemon status|logs|drain|stop`
- Persistent streaming & batch pipelines: `stdio` (NDJSON stdin/stdout over a persistent daemon connection), `batch --file steps.jsonl [--continue-on-error]` (`--save-as`, `$last_ref`, `$last_url`, `$last_text`, `$<name>`), `goto <url>` (in-place tab navigation)
- Human login handoff & encrypted state: `handoff [--until-url "**/home"] [--keep-headed] [--save-state auth.json]`, `storage-state save auth.json --encrypt`
- Live event tailing & script evaluation: `tail [--console] [--network] [--errors]`, `eval --file script.js` or `eval -`
- Wait for a semantic change: `wait --region <r> --changed --settle 200`
- Paginated collection & polite crawling: `collect <r> --scroll-all|--next-ref <ref> --max-pages 10 --out rows.jsonl`, `crawl <url> --rps 2`
- Visual capture, PDF & offline trace viewer: `shot --clip x,y,w,h --omit-background`, `diff-shot baseline.png --mask <ref>`, `pdf out.pdf --page-ranges 1-3 --scale 0.8`, `trace view run.json --out report.html`
- Emulation, extensions & HAR replay: `emulate --device "iPhone 15"`, `extension list|eval|open-popup`, `har-replay capture.har`
- Accessibility & layout audits: `a11y --wcag aa --check-pixels --check-keyboard --diff`, `audit-ui`
- Record and replay GraphQL traffic: `cassette record file.json`, `cassette stop`, `cassette replay file.json`
- Wait for a browser download & export recipes: `download wait [--out <path>]`, `export --recipe flow.json --format json|shell|playwright`

See [the farsite skill](skills/farsite/SKILL.md) for the full command reference and agent workflow details.

## Packaging and release safeguards

Pre-staged distribution helpers live in [scripts/install.sh](scripts/install.sh) (SHA-256 verified release download) and [packaging/homebrew/farsite.rb](packaging/homebrew/farsite.rb). `deny.toml` configures `cargo deny check advisories licenses bans sources`, enforced by the Ubuntu-only [security workflow](.github/workflows/security.yml). Server-side CI/CD jobs (including tarball + `SHA256SUMS.txt` release builds) are prepared in [factory.yml](factory.yml) for when Factory is enabled.

Sensitive files, encrypted storage state, vault entries, and profile locks reject symlinked paths and enforce owner-only permissions (`0o600` on Unix, owner-only DACL on Windows). HAR exports and trace bundles automatically scrub known vault secrets and sensitive headers. The CLI and daemon negotiate `IPC_PROTOCOL_VERSION = 2` (restarting idle mismatched daemons automatically), run independent sessions concurrently without head-of-line blocking, handle `SIGINT`/`SIGTERM` cleanly, verify browser installer SHA-256 digests, and reap crashed browser processes before relaunch.

## 1.0 stability contract

- **Exit codes:** `0` success, `1` failed assertion / expectation / step failure, `2` usage / transport / runtime error.
- **Wire protocol:** `IPC_PROTOCOL_VERSION = 2` with a 16 MiB line cap, automatic restart of idle mismatched daemons, and additive JSON envelope evolution.
- **Security defaults:** monotonic `HttpPolicy` / guardrail enforcement across sessions, batches, and `stdio`; authenticated loopback mTLS proxy with SSRF & framing checks; owner-only permissions (`0o600`/`0o700` on Unix, owner DACL on Windows) and symlink rejection on sensitive paths, profiles, and archives.

See [CHANGELOG.md](CHANGELOG.md) for release notes and [PLAN.md](PLAN.md) for architecture and engine-specific details.
