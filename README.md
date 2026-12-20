# farsite

`farsite` is a Rust CLI and local daemon for browser automation by coding agents. It drives Chrome through CDP, Firefox through WebDriver BiDi, and WebKit through its inspector pipe or W3C WebDriver fallback. There is no MCP, Playwright, Puppeteer, or Node.js runtime dependency.

## Quick start

```sh
farsite doctor
farsite install --list
farsite open https://example.com
farsite find "Sign in" --role button --strict
farsite act @g1:e5 click
```

Use `--json` for structured output, `--max-bytes <n>` / `--cursor <off>` for bounded output pagination, `--session <name>` + `--owner <tag>` to isolate and attribute browser state, and `.farsite.toml` / `farsite.toml` for project defaults (CLI flags always win). Select an engine with `--engine chrome|firefox|webkit`.

Generate shell completions with `farsite completions bash|zsh|fish|powershell` and install the built-in agent skill with `farsite skill install --target claude|codex|agents|all`.

## Agent workflows

- Environment preflight & browser lifecycle: `doctor`, `install --update <engine>`, `install --clean [engine]`, `daemon status|logs|drain|stop`
- Human login handoff & encrypted state: `handoff [--until-url "**/home"] [--keep-headed] [--save-state auth.json]`, `storage-state save auth.json --encrypt`
- Live event tailing & script evaluation: `tail [--console] [--network] [--errors]`, `eval --file script.js` or `eval -`
- Batch pipelines with named captures: `batch --file steps.jsonl [--continue-on-error]` (`--save-as`, `$last_ref`, `$last_url`, `$last_text`, `$<name>`)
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

Sensitive files, encrypted storage state, vault entries, and profile locks reject symlinked paths and enforce owner-only permissions (`0o600` on Unix, owner-only DACL on Windows). HAR exports and trace bundles automatically scrub known vault secrets and sensitive headers. The CLI and daemon negotiate `IPC_PROTOCOL_VERSION = 2` (restarting idle mismatched daemons automatically), run independent sessions concurrently without head-of-line blocking, handle `SIGINT`/`SIGTERM` cleanly, verify browser installer SHA-256 digests, and reap crashed browser processes before relaunch. See [PLAN.md](PLAN.md) for architecture and engine-specific details.
