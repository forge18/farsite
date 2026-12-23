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
  <a href="#web-benchmarks">Benchmarks</a>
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

| Tool | Status | Surface | Docs |
| :--- | :--- | :--- | :--- |
| **`farsite-web`** | Available | Chrome, Firefox, WebKit, Edge, Electron, and WebView2 | [Web CLI Docs →](https://forge18.github.io/farsite/docs/web/installation/) |
| **`farsite-game`** | Beta (`v0.2`) | Defold, Godot 4, Unity, Unreal Engine 5, GameMaker, RPG Maker MV/MZ, GDevelop 5, 12 frameworks (SDL3, Raylib, MonoGame, Bevy, Phaser, LibGDX, LÖVE, SFML, FNA, Pygame, Cocos2d-x, Ren'Py), and 14 language SDKs | [Game CLI Docs →](https://forge18.github.io/farsite/docs/game/installation/) |
| **`farsite-app`** | Roadmap | Native desktop apps — Qt, WinUI, AppKit, and GTK | [App Roadmap →](https://forge18.github.io/farsite/docs/app/roadmap/) |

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

**Install `farsite-game` (Beta — `v0.2`):**

```sh
# Homebrew (macOS / Linux):
brew install forge18/tap/farsite-game

# Or build from source with Cargo:
cargo install --git https://github.com/forge18/farsite farsite-game-cli
```

Prebuilt archives for macOS (`arm64`/`x64`), Linux (`x64`/`arm64`), and Windows (`x64`) are also attached to [`farsite-game-v0.2.0` releases](https://github.com/forge18/farsite/releases). See [Game CLI Installation](https://forge18.github.io/farsite/docs/game/installation/) for host permissions and engine/framework setup.

## Web Benchmarks

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/benchmarks-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="docs/assets/benchmarks-light.svg" />
    <img alt="5-tool benchmark comparing farsite-web, Playwright CLI, Stagehand, Puppeteer, and WebdriverIO" src="docs/assets/benchmarks-dark.svg" width="100%" />
  </picture>
</p>

Reproduce locally with `python3 benchmarks/compare_browsers.py` (raw data in [benchmarks/browser_comparison.json](benchmarks/browser_comparison.json)).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE) at your option. See [CONTRIBUTING.md](CONTRIBUTING.md) to get involved.
