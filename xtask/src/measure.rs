//! The `measure` command: prints what is over a limit.

use std::path::Path;

use anyhow::Result;

use crate::functions::{ScopedFinding, find_scoped_problems};
use crate::sources::read_rust_files;

/// One line per finding: `place  key  measure value (limit n)`.
pub fn describe(problem: &ScopedFinding) -> String {
    let finding = &problem.finding;
    let limit = finding.measure.limit(problem.scope).unwrap_or_default();
    format!(
        "{}  {}  {} {} (limit {limit})",
        finding.place,
        finding.key,
        finding.measure.name(),
        finding.value
    )
}

/// Measures the tracked Rust files under `root` and describes every finding.
pub fn measure_repository(root: &Path) -> Result<Vec<String>> {
    let files = read_rust_files(root)?;
    let problems = find_scoped_problems(&files)?;
    Ok(problems.iter().map(describe).collect())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::git::run_git;
    use crate::limits::{Finding, Measure, Scope};

    #[test]
    fn describes_a_finding_with_its_place_key_value_and_limit() {
        let problem = |scope| ScopedFinding {
            finding: Finding {
                measure: Measure::Closures,
                key: "crates/push-bridge Bridge::run".to_string(),
                place: "crates/push-bridge/src/core.rs:42".to_string(),
                value: 6,
            },
            scope,
        };
        assert_eq!(
            describe(&problem(Scope::Product)),
            "crates/push-bridge/src/core.rs:42  crates/push-bridge Bridge::run  closures 6 (limit 3)"
        );
        assert!(describe(&problem(Scope::Test)).ends_with("closures 6 (limit 5)"));
    }

    #[test]
    fn measures_the_tracked_files_of_a_repository() {
        let folder = tempfile::tempdir().unwrap();
        let root = folder.path();
        run_git(root, &["init", "--quiet"]).unwrap();
        fs::create_dir_all(root.join("crates/a/src")).unwrap();
        let source =
            "fn fine() {}\n\nfn heavy(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) {}\n";
        fs::write(root.join("crates/a/src/lib.rs"), source).unwrap();
        run_git(root, &["add", "--", "crates"]).unwrap();
        let lines = measure_repository(root).unwrap();
        assert_eq!(
            lines,
            ["crates/a/src/lib.rs:3  crates/a heavy  parameters 6 (limit 5)"]
        );
    }
}
