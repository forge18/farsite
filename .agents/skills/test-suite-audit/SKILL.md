---
name: test-suite-audit
description: "Audit a repository's test suite against 16 reliability, isolation, speed, and seam-coverage principles, producing an evidence-backed scorecard, leak and sleep inventories, a legacy-removal list, a file-by-file disposition plan, and prioritized remediation waves without editing code. Use when asked to audit a test suite, evaluate test health or bloat, plan a test-suite cleanup or sharding effort, or check a repo against the 16 testing principles."
---

# Test Suite Audit

Produce a verified, read-only audit of a repository's test suite against the 16 guiding principles.
Default to audit-only (no code edits) unless the person explicitly asks to execute remediation.
Pair with `effective-testing` when implementing stack-specific fixes.

## Process

1. **Pin the checkout.** Record repo path, branch, HEAD commit, and working-tree state. Never audit a
   stale worktree.
2. **Inventory every test surface.** Count files, lines, classes, and test methods across all test
   languages (`tests/`, `web/test/`, helpers, scripts, fixtures, linters, runners). Check whether
   shared fixture modules exist.
3. **Scan quantitatively against all 16 principles.** Load
   [references/principles-rubric.md](references/principles-rubric.md) and gather exact `file:line`
   evidence for every dimension:
   - File sizes (`>400` lines) and unit test lengths (`>40` lines, megatests)
   - Direct seam coverage (`domain/`, `store/`, `services/`, API `TestClient`, renderers, adapters)
     versus CLI/E2E subprocess calls
   - Every sleep/wait site (`time.sleep`, `asyncio.sleep`, `setTimeout`, `setInterval`,
     `waitForTimeout`, `Start-Sleep`, shell `sleep`) and whether the test linter bans them
   - Global leaks (unrestored env vars, import-time temp dirs, unsandboxed `HOME`, hardcoded shared
     DB names, uncleaned temp dirs, un-restored module globals)
   - Legacy surfaces to remove unconditionally (retired UI/HTML scrapers, duplicated legacy runners,
     legacy HTTP handlers, compatibility-shim imports, harness self-checks, redundant prose checks)
   - Misplaced `.sh` linters and shell check scripts (`linters/**/*.sh`, `scripts/verify-*.sh`,
     `scripts/check-*.sh`) that enforce application behavior, API/data contracts, or domain invariants
     via grep/regex instead of real unit tests in the repo's test runner
   - Slow boundaries & batching (`git init` loops, `git worktree`, `Popen`, real HTTP servers,
     multi-minute external CLIs, sequential monoliths, `workers: 1`)
   - Container standardization (`LOCAL_DX_CONTAINER_ENGINE` defaulting to `podman`,
     `host.containers.internal` vs hardcoded `docker` / `host.docker.internal`)
   - Platform skips (`skipIf`/`skipUnless` on OS), wall-clock timers inside unit tests (`Stopwatch`,
     `perf_counter`, `performance.now`, `DateTime.Now`/`UtcNow` elapsed checks — even warn-only),
     and runner-level time-budget enforcement (suite budgets should emit warnings, not hard build
     failures)
4. **Verify before claiming.** Inspect surrounding cleanup/context (`patch.dict`, `addCleanup`,
   `tearDown`) before reporting a leak, and check runner/linter sources before claiming absence.
5. **Build a file-by-file disposition plan.** Classify every test file as **Delete**,
   **Port & Delete**, **Consolidate**, **Shard**, or **Refactor/Keep**, with transparent file-count
   math showing how the suite reaches a lean, focused footprint.
6. **Group remediation into ordered waves.** Each wave ships a concrete `verify:` command.

## Audit Report Structure

Write the report to the feature folder under `specs/` when tied to a spec, or present it directly as
a markdown report when run standalone:

1. **Executive Snapshot** — checkout/commit and key surface counts vs. targets.
2. **16-Principle Compliance Scorecard** — `Red` / `Yellow` / `Green` status and `file:line`
   evidence per principle.
3. **Deep-Dive Findings** — monoliths & sharding proposal, seam-coverage table, complete sleep/wait
   inventory, verified global leaks, unconditional legacy-removal list, slow boundaries/Podman/skips,
   and warn-only time-budget findings.
4. **File-by-File Disposition Plan** — exact Delete / Consolidate / Shard / Keep mapping and net
   file-count arithmetic.
5. **Prioritized Remediation Waves** — ordered waves with runnable `verify:` commands.

## Rules

- **Legacy goes, never stays.** Mark legacy test suites, HTML scrapers, duplicate runners, and
  compatibility-shim test paths for removal (porting any unique behavior to the owning layer first).
- **No `.sh` linters in place of unit tests.** Flag any `.sh` linter or shell grep script asserting
  behavior, contracts, or domain invariants as **Port & Delete** — replace it with a real unit or
  contract test in the repo's test runner (pytest, Vitest, etc.) and remove the shell linter.
- **No wall-clock timing in unit tests.** Flag any `Stopwatch`, `perf_counter`, `performance.now`,
  or elapsed-ms timer inside unit tests (including warn-only `Console.WriteLine` / `print` logs) for
  removal; unit tests should assert deterministic behavior, work bounds, or allocation counts, while
  latency budgets belong in dedicated `Release` benchmarks.
- **Runner time budgets warn, never block.** Flag hard-failing suite or per-file runtime budgets in
  test runners and rules docs to be downgraded to non-blocking warnings.
- **No fabricated numbers.** Every count, line range, and leak must come from inspecting files on
  disk in the audited checkout.
