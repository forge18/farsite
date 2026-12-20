# farsite

`farsite` is a Rust CLI and local daemon for browser automation by coding agents. It drives Chrome through CDP, Firefox through WebDriver BiDi, and WebKit through its inspector pipe or W3C WebDriver fallback. There is no MCP, Playwright, Puppeteer, or Node.js runtime dependency.

## Quick start

```sh
farsite install --list
farsite open https://example.com
farsite find "Sign in" --role button --strict
farsite act @g1:e5 click
```

Use `--json` for structured output and `--session <name>` to isolate browser state. Select an engine with `--engine chrome|firefox|webkit|auto`.

## Agent workflows

- Human login handoff: `handoff [--until-url "**/home"] [--keep-headed] [--save-state auth.json]`
- Wait for a semantic change: `wait --region <r> --changed --settle 200`
- Export compact data: `collect <r> --out rows.jsonl` or `extract <r> --format csv --out rows.csv`
- Adopt and close OAuth popups: `act <ref> --wait-popup click`, then `tab close`
- Audit layout and assets: `audit-ui`
- Ignore a changing area in screenshot comparison: `diff-shot baseline.png --mask <ref>`
- Record and replay GraphQL traffic: `cassette record file.json`, `cassette stop`, `cassette replay file.json`
- Wait for a browser download: `download wait [--out <path>]`
- Export a replayable recipe or a script: `export --recipe flow.json --format json|shell|playwright`

See [the farsite skill](skills/farsite/SKILL.md) for the command reference and agent workflow details.

## Build and release safeguards

`deny.toml` configures `cargo deny check advisories licenses bans sources`, enforced by the Ubuntu-only [security workflow](.github/workflows/security.yml). Server-side CI/CD jobs are prepared in [factory.yml](factory.yml) for when Factory is enabled. Sensitive files are staged and atomically published with owner-only permissions (`0o600` on Unix) and symlink path checks.

The CLI and daemon negotiate `IPC_PROTOCOL_VERSION = 2` (restarting idle mismatched daemons automatically), enforce a 16 MiB IPC frame limit, validate WebKit archive ZIP member paths and download hosts before extraction, and reap crashed browser processes before relaunch. See [PLAN.md](PLAN.md) for architecture and remaining engine-specific caveats.
