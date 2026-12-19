# 16-Principle Test Suite Audit Rubric

Score every principle `Green`, `Yellow`, or `Red` using verified counts and `file:line` evidence
from the audited checkout.

## The 16 Principles

| # | Principle | What to Inspect | Target / Passing Bar |
|---|---|---|---|
| 1 | **Re-usable fixtures & parameters** | Shared `tests/fixtures/` (`SandboxCase`, `RepoTemplate`, `FakeApi`, `FakeClock`, `FakeProcessTable`, API/page `TestClient`); `subTest` / parametrize; `setUpClass` / class-scoped read-only setup. | Shared fixture builders exist; variant loops parameterized; read-only setup shared once per class/module. |
| 2 | **Remove non-meaningful, legacy & shell-linter tests** | Legacy suites, harness self-checks, duplicate coverage across runners/layers, trivial string-greps, static checks owned by JSON Schema / real linters / `dx-doctor`, and misplaced `.sh` linters (`linters/**/*.sh`, `scripts/verify-*.sh`) checking behavior/contracts/invariants via grep instead of unit tests. | All legacy suites, duplicates, and static/prose checks listed for unconditional removal; behavioral `.sh` linters flagged **Port & Delete** into real unit tests (port unique behavior first). |
| 3 | **Test boundaries/seams over E2E** | Direct imports of `domain/`, `store/`, `services/`, API `TestClient`, and renderers vs. subprocess/CLI/E2E wrappers. | Logic tested at lowest faithful seam; at most one thin real-process smoke test per external integration. |
| 4 | **Keep unit tests small** | AST line counts of every test file and every `test_*` method; I/O calls inside `domain/` unit tests. | `<=40` lines per unit test, `<=400` lines per file, one behavior per test; pure `domain/` tests use zero git, filesystem, or subprocess calls. |
| 5 | **Parallelize and shard** | Parallel file execution in the test runner; monolithic integration files sharded concurrently; Playwright/Vitest `workers` config. | No sequential monoliths; slow integration suites sharded across concurrent workers; no hardcoded `workers: 1`. |
| 6 | **Cache when it makes sense** | Venv/dependency/bytecode caches; `prebuilt()` git/repo templates vs. raw `git init` counts; DB migrations/seeding per container run. | Immutable templates built once and copied/cloned (template DBs, prebuilt git repos); minimal `git init` calls. |
| 7 | **Avoid reruns** | Changed-file / dependency-scoped runner mode (e.g., `--changed [base]`, `vitest related`, `pytest-testmon`). | Incremental selection available for normal edits, falling back to full suite on core/fixture/config changes. |
| 8 | **Mock slow external boundaries** | Real spawns of `node`, `bash`, `git worktree`, `Popen` sleepers, `HTTPServer`, or multi-minute external CLIs vs. mocked adapters, clocks, and process tables. | Slow external boundaries mocked via adapter/port seams; real processes reserved for genuine process-boundary tests. |
| 9 | **Make tests independent** | Unrestored `os.environ` mutations, import-time `mkdtemp`, unsandboxed `Path.home()`, hardcoded shared DB names (`dbname="postgres"`), uncleaned temp dirs, un-restored module globals. | Zero global leaks; every test isolates state, restores env/globals on teardown, and passes in any order or shard. |
| 10 | **Headless browser** | Pinned headless Chromium runner outside fast unit loops; backend or VM tests scraping `index.html`/CSS/JS by regex or string slicing. | Real UI/layout verified via headless browser or component tests; zero HTML/inline-JS regex scraping. |
| 11 | **Podman containers when necessary** | Container commands and hostnames across test runners and screenshot tools. | Standardized on `LOCAL_DX_CONTAINER_ENGINE` (default `podman`) and `host.containers.internal`; zero containers in unit tests. |
| 12 | **Branch by abstraction** | Raw `SourceFileLoader` / compatibility-shim imports, legacy stdlib HTTP handlers, legacy world harnesses, uninjected clocks/processes. | Thin adapters/ports (`CliRunner`, `TestClient`, `Clock`, `Process`, `ServerWorld`) decouple tests from internals and legacy paths. |
| 13 | **Ban wait/sleep statements** | All `time.sleep`, `asyncio.sleep`, `setTimeout`, `setInterval`, `waitForTimeout`, `Start-Sleep`, shell `sleep` sites; diff-scoped test linter rules. | Zero sleeps in tests; diff-scoped test linter blocks new sleeps (explicit `# test-practice: ok <why>` only for unavoidable external boot readiness). |
| 14 | **Batch operations** | Loops creating N repos, full app environments, or N sequential API writes for fixture setup. | Seed DBs and repo templates once; parameterize matrix cases on shared fixtures. |
| 15 | **Focus on happy path + high-harm boundaries** | Harm statements in test docstrings; high-harm coverage (auth/origin, secret redaction, lease/FIFO races, data loss, cross-platform path/process safety) vs. error-prose/low-harm permutations. | Primary happy paths plus real-harm failure modes covered; brittle prose and low-harm permutations pruned. |
| 16 | **Reliability over quantity** | Total test file count vs. lean target, sleep count, platform skips (`skipIf`/`skipUnless` on OS), megatests, wall-clock timers in unit tests (`Stopwatch`, `perf_counter`, `performance.now` — even warn-only), and runner time-budget behavior. | Zero sleeps, zero platform skips, zero megatests, zero wall-clock timers in unit tests (keep latency budgets in dedicated `Release` benchmarks); runner time budgets emit non-blocking warnings rather than hard failures. |

## Verification & Disposition Rules

- **Verify before claiming a leak:** Inspect `setUp`, `setUpClass`, `setUpModule`, `tearDown*`,
  `addCleanup`, and `mock.patch.dict` before flagging an `os.environ` or global write.
- **Check time-budget gates:** Inspect test runners and test-rule docs; flag any per-file or
  whole-suite time budget that exits non-zero so it is changed to a warning.
- **Classify every file explicitly:**
  - **Delete:** Legacy suites, duplicates, static/prose checks, or harness self-checks.
  - **Port & Delete:** Legacy UI/HTML scrapers or behavioral `.sh` linters (`linters/**/*.sh`,
    `scripts/verify-*.sh`) whose unique behavioral/contract checks belong in the repo's real unit
    test runner (e.g., pytest, Vitest) before deletion.
  - **Consolidate:** Small fragmented files covering the same domain/module that belong together
    under a single `<=400`-line file.
  - **Shard:** Monolithic files (`>400` lines or slow integration suites) split into concurrent
    domain shards.
  - **Refactor / Keep:** Focused files kept in place after fixing leaks, sleeps, fixtures, or
    imports.
