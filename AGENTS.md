# farsite — Project Conventions

Agent-first, cross-OS (macOS, Linux, Windows) browser automation engine and CLI written in Rust.

## Non-Negotiable Product Boundaries

- **CLI + `skills/farsite/SKILL.md` only — zero MCP / WebMCP.** Never add an MCP server or MCP transport.
- **Zero Playwright, Puppeteer, or Node.js dependencies.** Chrome is the default and uses direct CDP (`farsite-cdp`), Firefox uses direct W3C WebDriver BiDi (`farsite-bidi`), and WebKit uses W3C WebDriver (`farsite-webkit`).
- **Zero browser UI chrome** in headed/attached mode.
- **Cross-OS paths:** Normalize every user-supplied path via `farsite_proto::normalize_os_path` and `format_display_path`. Keep Windows `x86_64-pc-windows-gnu` clippy green.
- **No GitHub Actions workflows** (`.github/workflows/`).

## Testing Rules (Enforced Mechanically by `farsite-testkit`)

See [.agents/rules/testing.md](.agents/rules/testing.md) for the full checklist. Every test change must pass:

- `cargo test --workspace` (includes `farsite_testkit::tests::workspace_integration_tests_enforce_hygiene_invariants`)
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo clippy --workspace --all-targets --features live-chrome -- -D warnings`
- `cargo clippy --workspace --all-targets --target x86_64-pc-windows-gnu -- -D warnings`

## Neutral Search & Anti-Smuggling

    **Why this rule exists (search smuggling):** Models routinely leak their
    own guesses into search queries—embedding estimated numbers, price bands,
    or expected conclusions as query terms. Search engines return pages that
    echo those terms, turning an unverified hunch into circular confirmation.
    Treat every search query as an unbiased measurement, never a confirmation
    check.

    ### Rules

    1. **No hypothesis injection.** Never put guessed numbers, price ranges,
    thresholds, dates, or expected conclusions inside search parameters.
    Query for the metric or fact itself, not your estimate of it.
       - Bad: `average SaaS churn rate 5% to 7%` / `why X is slower than Y`
       - Good: `B2B SaaS annual churn rate benchmark` / `X vs Y latency
       benchmark`

    2. **Query authoritative sources first.** Before searching for individual
    examples or blog posts, identify and query primary repositories—official
    statistics, government or standards-body datasets, peer-reviewed studies,
    industry surveys, and public directories. Use individual examples only to
    illustrate a pattern already established by a primary source.

    3. **Run a falsification check before finalizing.** Before concluding any
    factual, numeric, or comparative claim, run at least one query explicitly
    designed to surface higher, lower, or contradictory figures (e.g.,
    searching for counterexamples, criticisms, alternative methodologies, or
    outlier ranges). If conflicting figures exist, report the range and the
    source differences rather than picking the one that fits your initial
    framing.
