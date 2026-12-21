# Contributing to Farsite

Farsite is a Rust workspace housing shared core utilities (`farsite-core`), the web automation CLI (`farsite-web`), and the game automation CLI (`farsite-game`).

## Development setup

- **Rust:** stable `>= 1.96` (edition 2024) with `clippy`
- **Optional security check:** `cargo-deny` (`cargo install cargo-deny`)
- **Browsers (for live web integration tests):** run `farsite-web install --list` and install Chrome, Firefox, or WebKit as needed.

```sh
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p farsite-testkit
cargo test -p farsite-game-testkit
```

## Workspace boundaries

- `farsite-core` is shared across Farsite CLIs and must never pull in browser/web or `wgpu` crates.
- Web crates (`farsite-proto`, `farsite-runtime`, `farsite-cdp`, `farsite-bidi`, `farsite-webkit`, `farsite-daemon`, `farsite-web`, etc.) and game crates (`farsite-game-*`) must remain isolated from each other.
- `farsite-game-testkit` enforces crate boundary isolation automatically during `cargo test`.

## Test hygiene rules

`farsite-testkit` enforces workspace-wide test invariants automatically (`cargo test -p farsite-testkit`):

- Unit tests (`src/`): **<= 40 lines**
- Integration tests (`tests/`): **<= 60 lines**
- Standalone test files: **<= 400 lines**
- Use `TestSandbox` / `GameSandbox` instead of `std::env::temp_dir()` or `"/tmp/"`.
- Avoid `sleep`, `.elapsed()`, `#[ignore]`, `#[cfg(target_os ...)]`, `Command::new(`, `set_var`, and `remove_var` in integration tests.

## Pull request checklist

1. Keep changes focused and scoped to the issue or feature.
2. Add regression tests for every bug fix and new behavior.
3. Verify locally before opening a PR:
   - `cargo clippy --workspace --all-targets -- -D warnings`
   - `cargo test -p farsite-testkit`
   - Affected crate test suites (`cargo test -p <crate>`)
   - `cargo deny check advisories bans licenses sources` (if `Cargo.toml` or `Cargo.lock` changed)
4. Never commit credentials, tokens, private keys, or live secrets.

## Security disclosures

Do not open public issues for security vulnerabilities. Report them privately to the repository maintainers with reproduction steps and impact.

## Licensing

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in Farsite is dual-licensed under **MIT OR Apache-2.0** (see [LICENSE-MIT](LICENSE-MIT) and [LICENSE-APACHE](LICENSE-APACHE)), without additional terms or conditions.
