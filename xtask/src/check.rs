//! The steps of `cargo xtask check`.

/// Name of the step that judges the coverage report.
pub const COVERAGE_VERDICT: &str = "coverage-verdict";

/// Where the coverage step writes its report, from the root of the repository.
pub const COVERAGE_REPORT_PATH: &str = "target/coverage.lcov";

/// One program to run, in the root of the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub name: &'static str,
    pub program: &'static str,
    pub arguments: Vec<String>,
}

/// The steps of the check, in the order they run. `quick` is only the format check and the
/// static checks: what a pre-push hook can do in seconds.
pub fn steps(quick: bool) -> Vec<Step> {
    let mut steps = vec![
        step("format", "cargo", &["fmt", "--all", "--", "--check"]),
        step("static", "cargo", &["xtask", "static"]),
    ];
    if !quick {
        steps.extend(slow_steps());
    }
    steps
}

/// What the full check adds: lints, tests with coverage, the verdict and the doc tests.
fn slow_steps() -> Vec<Step> {
    let lint = ["--all-targets", "--locked", "--", "-D", "warnings"];
    let mut workspace_lint = vec!["clippy", "--workspace"];
    workspace_lint.extend(lint);
    // push-smoke's tests turn on push-bridge's `voice` feature in the workspace run, so the
    // crate is linted a second time without it.
    let mut bridge_lint = vec!["clippy", "-p", "push-bridge"];
    bridge_lint.extend(lint);
    vec![
        step("clippy", "cargo", &workspace_lint),
        step("clippy-bridge", "cargo", &bridge_lint),
        step(
            "coverage",
            "cargo",
            &[
                "llvm-cov",
                "--workspace",
                "--locked",
                "--lcov",
                "--output-path",
                COVERAGE_REPORT_PATH,
            ],
        ),
        step(
            COVERAGE_VERDICT,
            "cargo",
            &["xtask", "coverage", "--report", COVERAGE_REPORT_PATH],
        ),
        step(
            "doc-tests",
            "cargo",
            &["test", "--doc", "--workspace", "--locked"],
        ),
    ]
}

fn step(name: &'static str, program: &'static str, arguments: &[&str]) -> Step {
    Step {
        name,
        program,
        arguments: arguments
            .iter()
            .map(|argument| argument.to_string())
            .collect(),
    }
}

/// The same steps, where each `xtask` step compares with `base` instead of the commit where
/// the branch left `origin/main`.
pub fn pass_base(steps: Vec<Step>, base: Option<&str>) -> Vec<Step> {
    let Some(base) = base else {
        return steps;
    };
    steps
        .into_iter()
        .map(|mut step| {
            if step.arguments.first().is_some_and(|first| first == "xtask") {
                step.arguments
                    .extend(["--base".to_string(), base.to_string()]);
            }
            step
        })
        .collect()
}
#[cfg(test)]
mod tests {
    use super::*;

    fn listed(steps: &[Step]) -> Vec<(&'static str, String)> {
        steps
            .iter()
            .map(|step| {
                (
                    step.name,
                    format!("{} {}", step.program, step.arguments.join(" ")),
                )
            })
            .collect()
    }

    fn expected(rows: &[(&'static str, &str)]) -> Vec<(&'static str, String)> {
        rows.iter()
            .map(|(name, line)| (*name, line.to_string()))
            .collect()
    }

    #[test]
    fn lists_the_quick_steps() {
        assert_eq!(
            listed(&steps(true)),
            expected(&[
                ("format", "cargo fmt --all -- --check"),
                ("static", "cargo xtask static"),
            ])
        );
    }

    #[test]
    fn lists_every_step_of_the_full_check() {
        assert_eq!(
            listed(&steps(false)),
            expected(&[
                ("format", "cargo fmt --all -- --check"),
                ("static", "cargo xtask static"),
                (
                    "clippy",
                    "cargo clippy --workspace --all-targets --locked -- -D warnings"
                ),
                (
                    "clippy-bridge",
                    "cargo clippy -p push-bridge --all-targets --locked -- -D warnings"
                ),
                (
                    "coverage",
                    "cargo llvm-cov --workspace --locked --lcov --output-path target/coverage.lcov"
                ),
                (
                    "coverage-verdict",
                    "cargo xtask coverage --report target/coverage.lcov"
                ),
                ("doc-tests", "cargo test --doc --workspace --locked"),
            ])
        );
    }

    #[test]
    fn names_the_verdict_and_the_report() {
        assert!(
            steps(false)
                .iter()
                .any(|step| step.name == COVERAGE_VERDICT)
        );
        assert!(
            steps(false)
                .iter()
                .any(|step| step.arguments.contains(&COVERAGE_REPORT_PATH.to_string()))
        );
    }

    #[test]
    fn passes_the_base_to_the_steps_of_xtask_only() {
        let with_base = pass_base(steps(false), Some("abc123"));
        for step in &with_base {
            let has_base = step
                .arguments
                .ends_with(&["--base".to_string(), "abc123".to_string()]);
            let is_xtask = step.arguments.first().is_some_and(|first| first == "xtask");
            assert_eq!(has_base, is_xtask, "{}", step.name);
        }
    }

    #[test]
    fn leaves_the_steps_alone_without_a_base() {
        assert_eq!(pass_base(steps(false), None), steps(false));
    }
}
