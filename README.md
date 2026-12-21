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
  <a href="https://forge18.github.io/farsite/"><strong>Website</strong></a>
  &nbsp;·&nbsp;
  <a href="https://forge18.github.io/farsite/docs/"><strong>Docs</strong></a>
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

- **[Web CLI (`farsite-web`)](https://forge18.github.io/farsite/docs/web/installation/):** Drive real Chrome, Firefox, and WebKit — or attach to Edge, Electron, and WebView2.
- **[Game CLI (`farsite-game`)](https://forge18.github.io/farsite/docs/game/installation/):** Zero-injection playtesting and inspection for Defold, Godot 4, Unity, Unreal Engine 5, and 14 language SDKs.
- **[App CLI (`farsite-app`)](https://forge18.github.io/farsite/docs/app/roadmap/):** Planned native desktop app automation for Qt, WinUI, AppKit, and GTK.

## Install

Install `farsite-web` with one command (no Node.js, Python, or MCP server needed):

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

For `farsite-game` setup and host permissions, see [Game CLI Installation](https://forge18.github.io/farsite/docs/game/installation/).

## Quick start

Every Farsite tool uses the same three-step loop: **open a compact map**, **locate one target**, and **act with built-in checks**.

```sh
# 1. Open a real browser and get a compact region map (500-row tables stay collapsed)
farsite-web open https://app.example/orders

# 2. Locate a button by its accessible role and name
farsite-web find "Save Changes" --role button

# 3. Click and check the result in one step — returns only what changed
farsite-web act @g1:e2 click --expect "text~Saved"
```

```text
# Output from step 1
Orders Dashboard — https://app.example/orders [g1]
  r1 nav (3 interactive)
  r2 actions (1 interactive)
  r3 table "Orders (500)" (500 interactive) — table(500 rows)

# Output from step 3
g1 -> g2
  ~@t1:d1:g2:e14 text "Saved 1"
  expect PASS text~Saved: matched "Saved 1"
```

That whole 3-step run uses about **221 tokens** on a 500-row dashboard, compared with 35,908 to 134,123 tokens across traditional tools.

Read the full walkthroughs in [Web CLI Quickstart](https://forge18.github.io/farsite/docs/web/quickstart/) and [Game CLI Quickstart](https://forge18.github.io/farsite/docs/game/quickstart/).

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

## Security & stability

- **Predictable exit codes:** `0` for pass, `1` for failed checks or actions, `2` for bad arguments or connection errors.
- **Rules only get stricter:** Once you lock down allowed domains or read-only mode in a session, later commands cannot loosen them.
- **Secrets stay hidden:** The encrypted local vault types passwords and 2FA codes straight into the browser without printing them back to the AI, and scrubs secrets from saved HAR and trace files.
- **Local-only daemon:** Background sessions listen only on your local computer (`127.0.0.1` / owner-only sockets) with strict file permissions and symlink checks.
- **Verified releases:** Official binaries are built by GitHub Actions with SHA-256 checksums and automated dependency and license checks.

See [Architecture & Security](https://forge18.github.io/farsite/docs/architecture-and-security/) for full details.

## Documentation

- [Overview & Benchmarks](https://forge18.github.io/farsite/docs/)
- [Web CLI Docs & Command Reference](https://forge18.github.io/farsite/docs/web/installation/)
- [Game CLI Docs & Engine Guides](https://forge18.github.io/farsite/docs/game/installation/)
- [App CLI Roadmap](https://forge18.github.io/farsite/docs/app/roadmap/)
- [`llms.txt`](https://forge18.github.io/farsite/llms.txt) and [`llms-full.txt`](https://forge18.github.io/farsite/llms-full.txt) for coding agents

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option. See [CONTRIBUTING.md](CONTRIBUTING.md) to get involved.
