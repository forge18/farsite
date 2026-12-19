---
name: security-review
model: sonnet
description: "AI-powered security analysis of code changes — traces data flow, detects injection, auth bypass, secrets exposure, and unsafe deserialization across files. Use when reviewing pending changes, during QA on a security-sensitive or dependency-changing PR, when the Planner threat-models a high-risk feature, or when the user says \"security review\" or \"scan for vulns\"."
---


# Security Review

> **HARD GATE** — Requires git context (branch with merge-base or diff). Writes
> nothing in the repo: findings go in QA's evidence comment, and each HIGH one
> becomes a PostgreSQL bug (`dx-factory bug file`). Findings below confidence 8/10 are suppressed. Pre-flight: `git rev-parse HEAD >/dev/null 2>&1`

## 5-phase scan

| # | Phase | What |
|---|-------|------|
| 1 | **Scope Resolution** | Detect diff via `git diff --merge-base origin/HEAD`; resolve languages/frameworks from dependency files |
| 2 | **Context Research** | Identify existing security patterns, sanitization, auth model in the codebase |
| 3 | **Vulnerability Assessment** | Trace user input → sink; check auth boundaries, crypto, deserialization, path ops |
| 4 | **False-Positive Filtering** | Cross-check each finding against exclusion rules; reject confidence < 8 |
| 5 | **Report Generation** | Output structured markdown: file:line, severity, category, exploit scenario, fix |

## Categories

Covered: SQLi, XSS, SSRF, command injection, auth bypass, unsafe deserialization, path traversal, IDOR, crypto flaws, secrets exposure, template injection, NoSQLi

## CWE mapping mandate

Every **new detection rule** added to this skill MUST:

1. Map to a [CWE](https://cwe.mitre.org/) ID in `REFERENCE-vuln-categories.md` (e.g. SQLi → CWE-89, XSS → CWE-79).
2. Ship **two fixture pairs** under `skills/security-review/fixtures/`:
   - **Positive** — minimal code the rule MUST flag (vulnerable pattern present).
   - **Negative** — structurally similar code the rule MUST NOT flag (safe pattern / false-positive guard).

| Rule | CWE | Positive example | Negative example |
|------|-----|------------------|------------------|
| SQL injection | CWE-89 | String-interpolated user SQL | Parameterized query / bound params |
| XSS (DOM) | CWE-79 | `dangerouslySetInnerHTML` with user input | Auto-escaped JSX / `textContent` |
| Missing tenant scoping (IDOR) | CWE-639 | Query by `id` without `tenant_id` check | Query scoped by authenticated `tenant_id` |
| Fail-open verify directive | CWE-754 | Silent fallback skipping verification | Explicit error on failed verification |

When adding a new rule category to a repository, include both positive and negative regression tests in that repo's test suite.

## SQL-safety doctrine (proven authorship)

Formal rule for SQL injection classification:

| SQL source | Attacker-reachable input? | Verdict |
|------------|---------------------------|---------|
| Hardcoded / compile-time constant string | N/A | **Safe** — proven authorship |
| Developer-authored query with bound parameters only | No dynamic fragments from user input | **Safe** |
| String concatenation / template with user-controlled values | Yes | **Unsafe** — report as SQLi |
| ORM query builder with user input in WHERE/JOIN | Yes | **Unsafe** unless parameterized |
| Stored procedure call with bound args | Args from trusted constants only | **Safe** |
| Stored procedure with dynamic SQL inside | User input reaches EXEC | **Unsafe** |

**Provenance test:** If the agent cannot prove the query string was authored entirely by the developer (no attacker-reachable interpolation), treat as vulnerable. Hardcoded SQL in migrations, seeds, and admin scripts is safe; anything reachable from HTTP/CLI/user input is not.

## Integration points

| Where | Touchpoint |
|-------|------------|
| `role-planner` | Threat-model a high-risk feature in its `plan.md`; its tasks get `complexity:security-sensitive` |
| `role-qa` | Runs on security-sensitive PRs and on any PR that changes a manifest or lockfile; an unresolved HIGH finding (confidence 8 or more) is a bug that blocks the merge |
| `adversarial-reviewer` | Gets the threat-model categories and the false-positive rules in its brief |
| `investigate-bug` | Security-impact assessment in the root cause (none to critical) |
| `validate-fix` | Recurrence hardening check for security bugs |

## Report format

Each finding: **`File:Line` — Severity — Category**
- Description: how the vulnerability manifests
- Exploit scenario: concrete attack path
- Recommendation: fix with code example

## Reference files (load only when needed)

- [Vuln categories](references/vuln-categories.md) — detection guidance per vuln type
- [False positives](references/false-positives.md) — hard exclusions + precedent
- [Confidence rubric](references/confidence-rubric.md) — scoring methodology (0–10)
