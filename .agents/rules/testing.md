---
paths:
  - "crates/*/tests/**/*.rs"
  - "crates/*/src/**/*.rs"
  - "tools/*/src/**/*.rs"
---

# farsite Test Suite Rules

Follow these rules whenever adding or modifying tests. Several are enforced mechanically by
`farsite_testkit::tests::workspace_integration_tests_enforce_hygiene_invariants` on every `cargo test --workspace`.

## 1. Size & Structure
- **Integration test files:** `<= 400` lines per file. Shard new phase tests by domain rather than appending to a monolith.
- **Unit tests (`#[cfg(test)]` / `src/tests.rs`):** `<= 40` lines per test function, one focused behavior per test, zero filesystem/git/subprocess I/O in pure domain crates.
- **Keep CLI/crate unit tests modular:** Move `#[cfg(test)]` modules above ~150 lines into a sibling `tests.rs` file.

## 2. Reuse Shared Fixtures (No Copy-Pasted Boilerplate)
- Use `farsite_testkit::{TestSandbox, corpus_root, ipc_req, ipc_req_with, start_html_server, start_http_server, start_stub_server, parse_http_header}`.
- In `crates/farsite-daemon/tests/`, import `mod common;` and use `common::{isolated_daemon, req, session_req, find_first_ref, eval_text}` instead of defining local `DaemonState::new` or `req` wrappers.
- Test at the lowest faithful seam (in-memory `DaemonState`, `Cli::try_parse_from` + `SocketTransport`/`MockTransport`, mock CDP/BiDi WebSockets). Never spawn `Command::new` subprocesses when an in-process seam exists.

## 3. Isolation & Determinism
- **Zero sleeps:** Never call `thread::sleep`, `tokio::time::sleep`, or `time::sleep` in tests.
- **Zero wall-clock timers in unit/integration tests:** Never assert on `.elapsed()` or `SystemTime::now()` deltas (latency benchmarks belong in `tools/bench-runner`, not tests). Use injected clocks such as `reap_expired_at(now)` or virtual `clock`.
- **Zero unsandboxed disk paths:** Never call `std::env::temp_dir()` or hardcode `"/tmp/..."` in tests. Always create files/sockets/caches inside `TestSandbox` (`sandbox.file(...)`, `sandbox.dir(...)`, `sandbox.runtime_dir()`, `sandbox.chrome_cache_dir()`).
- **Zero global state leaks:** Never mutate `HOME`, `USERPROFILE`, or process env vars without teardown restoration; never write to host browser cache directories.

## 4. Live Browser Tests & Cross-OS
- **No OS platform skips:** Never gate tests with `#[cfg(target_os = ...)]` or `#[ignore]`.
- **Feature-gate real browsers:** Gate Chrome tests behind `#[cfg(feature = "live-chrome")]` and Firefox tests behind `#[cfg(feature = "live-firefox")]`.
- **No silent skips:** Every live-browser test must loudly `assert!(find_chrome_binary().is_some(), ...)` (or `find_firefox_binary().is_some()`), never early-return when a binary is missing.
- **No `.sh` behavioral linters:** Enforce test and contract invariants as real Rust tests under `cargo test`.
