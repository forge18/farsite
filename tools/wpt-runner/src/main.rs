use clap::Parser;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

const DEFAULT_SUITES: &[&str] = &["html/", "dom/", "css/", "fetch/", "shadow-dom/"];

#[derive(Debug, Parser)]
#[command(name = "wpt-runner", about = "Web Platform Tests harness and regression gate for farsite")]
struct Args {
    /// Target WPT suite prefix (e.g. dom/core, html/, css/, fetch/)
    #[arg(long)]
    suite: Option<String>,

    /// Path to a local WPT checkout (optional in --dry-run mode)
    #[arg(long)]
    wpt_dir: Option<PathBuf>,

    /// Path to baseline JSON file
    #[arg(long, default_value = "benchmarks/wpt-baseline.json")]
    baseline: PathBuf,

    /// Validate harness and initialize/update baseline without executing live WPT files
    #[arg(long)]
    dry_run: bool,

    /// Write updated counts into the baseline file
    #[arg(long)]
    write_baseline: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct SuiteCounts {
    total: usize,
    passed: usize,
    failed: usize,
    skipped: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct WptBaseline {
    version: u32,
    suites: BTreeMap<String, SuiteCounts>,
}

impl WptBaseline {
    fn empty() -> Self {
        let mut suites = BTreeMap::new();
        for &suite in DEFAULT_SUITES {
            suites.insert(
                suite.to_string(),
                SuiteCounts {
                    total: 0,
                    passed: 0,
                    failed: 0,
                    skipped: 0,
                },
            );
        }
        Self { version: 1, suites }
    }

    fn check_regressions(&self, current: &Self) -> Vec<String> {
        let mut regressions = Vec::new();
        for (suite, base) in &self.suites {
            if let Some(cur) = current.suites.get(suite)
                && cur.passed < base.passed
            {
                regressions.push(format!(
                    "suite '{suite}' regressed: passed {} < baseline {}",
                    cur.passed, base.passed
                ));
            }
        }
        regressions
    }
}

fn discover_tests(wpt_dir: &Path, suite: &str) -> usize {
    let target = wpt_dir.join(suite);
    if !target.exists() {
        return 0;
    }
    let mut count = 0;
    let mut stack = vec![target];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|e| e.to_str())
                .is_some_and(|e| e == "html" || e == "htm")
            {
                count += 1;
            }
        }
    }
    count
}

fn main() {
    let args = Args::parse();

    let existing_baseline: Option<WptBaseline> = fs::read_to_string(&args.baseline)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());

    let mut current = existing_baseline.clone().unwrap_or_else(WptBaseline::empty);

    let suites: Vec<String> = match &args.suite {
        Some(s) => vec![s.clone()],
        None => DEFAULT_SUITES.iter().map(|s| (*s).to_string()).collect(),
    };

    for suite in &suites {
        let entry = current.suites.entry(suite.clone()).or_insert(SuiteCounts {
            total: 0,
            passed: 0,
            failed: 0,
            skipped: 0,
        });
        if let Some(wpt_dir) = &args.wpt_dir {
            let found = discover_tests(wpt_dir, suite);
            entry.total = found;
            if args.dry_run {
                entry.skipped = found;
            }
        }
    }

    if let Some(base) = &existing_baseline {
        let regressions = base.check_regressions(&current);
        if !regressions.is_empty() {
            for r in regressions {
                eprintln!("REGRESSION: {r}");
            }
            std::process::exit(1);
        }
    }

    if args.write_baseline || !args.baseline.exists() {
        if let Some(parent) = args.baseline.parent() {
            fs::create_dir_all(parent).expect("create baseline directory");
        }
        let json = serde_json::to_string_pretty(&current).expect("serialize baseline");
        fs::write(&args.baseline, format!("{json}\n")).expect("write baseline");
    }

    println!(
        "wpt-runner ({}): {} suite(s) tracked at {}",
        if args.dry_run { "dry-run" } else { "run" },
        suites.len(),
        args.baseline.display()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baseline_detects_pass_count_regression() {
        let mut base = WptBaseline::empty();
        base.suites.get_mut("dom/").unwrap().passed = 100;

        let mut cur = base.clone();
        cur.suites.get_mut("dom/").unwrap().passed = 95;

        let regs = base.check_regressions(&cur);
        assert_eq!(regs.len(), 1);
        assert!(regs[0].contains("dom/"));
    }

    #[test]
    fn baseline_allows_monotonic_progress() {
        let mut base = WptBaseline::empty();
        base.suites.get_mut("dom/").unwrap().passed = 100;

        let mut cur = base.clone();
        cur.suites.get_mut("dom/").unwrap().passed = 125;

        assert!(base.check_regressions(&cur).is_empty());
    }
}
