<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/logo-light.svg" />
    <img alt="Farsite" src="docs/assets/logo-dark.svg" width="260" />
  </picture>
</p>

<h3 align="center">Let your agents do the driving.</h3>

<p align="center">
  Farsite is a set of token-efficient automation tools that let AI agents interact with and verify real software across web, games, and desktop apps — returning only what matters.
</p>

<p align="center">
  <a href="https://forge18.github.io/farsite/"><strong>Website &amp; Docs</strong></a>
  &nbsp;·&nbsp;
  <a href="#install">Install</a>
  &nbsp;·&nbsp;
  <a href="#how-farsite-compares">Benchmarks</a>
  &nbsp;·&nbsp;
  <a href="CHANGELOG.md">Changelog</a>
  &nbsp;·&nbsp;
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

---

## The Farsite Suite

One shared foundation across every surface. Three focused CLI tools, written in Rust.

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/umbrella-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/umbrella-light.svg" />
    <img alt="The Farsite Suite: farsite-core powering farsite-web, farsite-game, and farsite-app" src="docs/assets/umbrella-dark.svg" width="100%" />
  </picture>
</p>

## Install (`farsite-web` v0.9.0)

**curl (macOS / Linux):**

```sh
curl -fsSL https://raw.githubusercontent.com/forge18/farsite/main/scripts/install.sh | sh
```

**Homebrew:**

```sh
brew install forge18/tap/farsite-web
```

**Cargo (macOS / Linux / Windows):**

```sh
cargo install --git https://github.com/forge18/farsite farsite-web
```

## Quick start

```sh
# Open real Chrome, Firefox, or WebKit — returns a compact region map
farsite-web open https://app.example/orders

# Locate a control by accessible role & name
farsite-web find "Save Changes" --role button

# Click and verify in one turn — returns only what changed
farsite-web act @g1:e2 click --expect "text~Saved"
```

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/perception-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/perception-light.svg" />
    <img alt="ARIA/DOM snapshot vs Farsite compact map and diff" src="docs/assets/perception-dark.svg" width="100%" />
  </picture>
</p>

## How Farsite compares

### Benchmarks

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/benchmarks-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/benchmarks-light.svg" />
    <img alt="5-tool benchmark comparing farsite-web, Playwright CLI, Stagehand, Puppeteer, and WebdriverIO" src="docs/assets/benchmarks-dark.svg" width="100%" />
  </picture>
</p>

Reproduce locally with `python3 benchmarks/compare_browsers.py` (raw data in [benchmarks/browser_comparison.json](benchmarks/browser_comparison.json)).

### Features

| Dimension | Farsite | Playwright CLI | Stagehand | Puppeteer | WebdriverIO |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Surfaces covered** | Web (ready), Games (alpha), Desktop apps (roadmap) | Web browsers only | Web browsers only | Web browsers only | Web, mobile, Electron / desktop |
| **Runtime & setup** | Single native Rust binary | Node.js + Playwright | Node.js / Python SDK + LLM API key | Node.js library | Node.js + WebDriver / BiDi |
| **Default output per turn** | Compact region map + action diffs | Full YAML accessibility snapshot | Trimmed accessibility tree + LLM calls | Raw accessibility JSON / DOM | Scripted runner / raw page source |
| **Verify on action** | Inline `--expect` on any click/submit | Separate snapshot or eval turn | Separate extract / observe call | Manual script assertions | Test-file assertion chains |
| **Model / vendor lock-in** | None — works with any agent | None | Requires configured LLM for `act`/`observe` | None | None |
| **Unattended agent guardrails** | Origin allowlist, read-only HTTP, confirm-writes, secret vault & TOTP | External / manual | Domain policy hooks | Manual / external | External / manual |

## Agent workflows (`farsite-web`)

- **Real engines & attach:** Chrome (CDP), Firefox (WebDriver BiDi), WebKit (inspector pipe / WebDriver), or `--connect` to running Chrome, Edge, Electron, or Windows WebView2 targets.
- **Low-latency loops:** `stdio` persistent NDJSON socket (`~3.3 ms` perceive), `batch --file steps.jsonl` (`--save-as`, `$last_ref`, `$last_url`, `$last_text`), and `goto` in-place navigation.
- **Guardrails & handoff:** `--allow-origin`, `--read-only-http`, `--confirm-writes`, encrypted credential & TOTP `vault`, `handoff --until-url "**/home" --save-state auth.json`, and encrypted `storage-state`.
- **Verification & debugging:** inline `--expect`, `query --include health,net:failed,console:error`, `diff-shot --mask`, `a11y --wcag aa --check-pixels`, `audit-ui`, `har-replay`, `cassette` GraphQL record/replay, `pdf`, and offline HTML `trace view`.
- **Agent integration:** install the built-in skill with `farsite-web skill install --target claude|codex|agents|all` and shell completions with `farsite-web completions bash|zsh|fish|powershell`.

See [skills/farsite-web/SKILL.md](skills/farsite-web/SKILL.md) for the full command reference.

## Security & stability contract

- **Exit codes:** `0` success, `1` failed assertion / expectation / step failure, `2` usage / transport / runtime error.
- **Wire protocol:** `IPC_PROTOCOL_VERSION = 2` with a 16 MiB line cap, automatic restart of idle mismatched daemons, and additive JSON envelope evolution.
- **Security defaults:** monotonic `HttpPolicy` guardrails across CLI, batch, and `stdio`; authenticated loopback mTLS proxy with SSRF & framing checks; owner-only permissions (`0o600`/`0o700` on Unix, owner DACL on Windows) and symlink rejection on sensitive paths; automatic redaction of vault secrets in HAR exports and trace bundles.
- **Release verification:** SHA-256 verified release binaries built by [.github/workflows/release-web.yml](.github/workflows/release-web.yml) on `farsite-web-v*` tags; dependency & license checks enforced via `deny.toml` and [.github/workflows/security.yml](.github/workflows/security.yml).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option. See [CONTRIBUTING.md](CONTRIBUTING.md) to get involved.
