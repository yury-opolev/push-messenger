//! Running the steps of the check, one after the other.

use anyhow::Result;

use crate::check::{COVERAGE_VERDICT, Step, pass_base, steps};

/// The two commands that install what the coverage step needs.
pub const INSTALL_COMMANDS: [&str; 2] = [
    "cargo install cargo-llvm-cov --version 0.9.4 --locked",
    "rustup component add llvm-tools",
];

/// Name of the step that asks whether `cargo-llvm-cov` is installed.
pub const COVERAGE_TOOL_PROBE: &str = "coverage-tool";

/// Runs the check and returns the exit code of the first step that fails, or 0. `run` starts
/// one step and returns its exit code. When `enforces_coverage` is false, a failing coverage
/// verdict is printed as a note: the floors come from Linux.
pub fn run_check(
    quick: bool,
    base: Option<&str>,
    enforces_coverage: bool,
    run: &mut dyn FnMut(&Step) -> Result<i32>,
) -> i32 {
    if !quick {
        let code = start(&coverage_tool_probe(), run);
        if code != 0 {
            eprintln!("{}", missing_tool_message());
            return code;
        }
    }
    for step in pass_base(steps(quick), base) {
        let code = start(&step, run);
        if code == 0 {
            continue;
        }
        if step.name == COVERAGE_VERDICT && !enforces_coverage {
            eprintln!(
                "note: the coverage floors come from Linux, so this does not fail the check here"
            );
            continue;
        }
        eprintln!("error: step `{}` failed with exit code {code}", step.name);
        return code;
    }
    0
}

/// Starts one step and returns its exit code. A step that cannot start is a failure.
fn start(step: &Step, run: &mut dyn FnMut(&Step) -> Result<i32>) -> i32 {
    match run(step) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("error: {error:#}");
            1
        }
    }
}

fn coverage_tool_probe() -> Step {
    Step {
        name: COVERAGE_TOOL_PROBE,
        program: "cargo",
        arguments: vec!["llvm-cov".to_string(), "--version".to_string()],
    }
}

/// Says what to install when the coverage tool is missing.
pub fn missing_tool_message() -> String {
    format!(
        "error: `cargo llvm-cov` is not ready. The full check needs it for coverage. Install it with:\n    {}\n    {}\nFor a quick look without coverage, run `cargo xtask check --quick`.",
        INSTALL_COMMANDS[0], INSTALL_COMMANDS[1]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs the check with a fake `run` that fails the steps named in `failing`.
    fn go(
        quick: bool,
        base: Option<&str>,
        enforces_coverage: bool,
        failing: &[(&str, i32)],
    ) -> (i32, Vec<String>) {
        let mut started = Vec::new();
        let code = run_check(quick, base, enforces_coverage, &mut |step: &Step| {
            started.push(format!("{} {}", step.name, step.arguments.join(" ")));
            let failure = failing.iter().find(|(name, _)| *name == step.name);
            Ok(failure.map_or(0, |(_, code)| *code))
        });
        (code, started)
    }

    fn names(started: &[String]) -> Vec<&str> {
        started
            .iter()
            .map(|line| line.split(' ').next().unwrap())
            .collect()
    }

    #[test]
    fn runs_the_quick_steps_in_order_without_asking_for_the_coverage_tool() {
        let (code, started) = go(true, None, true, &[]);
        assert_eq!(code, 0);
        assert_eq!(names(&started), ["format", "static"]);
    }

    #[test]
    fn asks_for_the_coverage_tool_first_and_then_runs_every_step() {
        let (code, started) = go(false, None, true, &[]);
        assert_eq!(code, 0);
        assert_eq!(
            names(&started),
            [
                "coverage-tool",
                "format",
                "static",
                "clippy",
                "clippy-bridge",
                "coverage",
                "coverage-verdict",
                "doc-tests"
            ]
        );
    }

    #[test]
    fn stops_at_the_first_failing_step_and_returns_its_code() {
        let (code, started) = go(false, None, true, &[("static", 3), ("coverage", 9)]);
        assert_eq!(code, 3);
        assert_eq!(names(&started), ["coverage-tool", "format", "static"]);
    }

    #[test]
    fn stops_when_the_format_check_fails() {
        let (code, started) = go(true, None, true, &[("format", 1)]);
        assert_eq!(code, 1);
        assert_eq!(names(&started), ["format"]);
    }

    #[test]
    fn stops_with_a_failure_when_a_step_cannot_start() {
        let mut count = 0;
        let code = run_check(true, None, true, &mut |_: &Step| {
            count += 1;
            anyhow::bail!("cannot start")
        });
        assert_eq!(code, 1);
        assert_eq!(count, 1);
    }

    #[test]
    fn returns_the_code_of_a_step_even_when_it_is_negative() {
        let code = run_check(true, None, true, &mut |_: &Step| Ok(-1));
        assert_ne!(code, 0);
    }

    #[test]
    fn stops_before_any_step_when_the_coverage_tool_is_missing() {
        let (code, started) = go(false, None, true, &[("coverage-tool", 101)]);
        assert_ne!(code, 0);
        assert_eq!(names(&started), ["coverage-tool"]);
    }

    #[test]
    fn names_both_install_commands_for_the_missing_tool() {
        let message = missing_tool_message();
        assert!(
            message.contains("cargo install cargo-llvm-cov --version 0.9.4 --locked"),
            "{message}"
        );
        assert!(
            message.contains("rustup component add llvm-tools"),
            "{message}"
        );
    }

    #[test]
    fn passes_the_base_to_the_steps_of_xtask() {
        let (_, started) = go(false, Some("abc123"), true, &[]);
        assert!(
            started.contains(&"static xtask static --base abc123".to_string()),
            "{started:?}"
        );
        assert!(
            started.iter().any(|line| line
                == "coverage-verdict xtask coverage --report target/coverage.lcov --base abc123"),
            "{started:?}"
        );
    }

    #[test]
    fn fails_on_a_verdict_where_the_floors_apply() {
        let (code, started) = go(false, None, true, &[("coverage-verdict", 1)]);
        assert_eq!(code, 1);
        assert_eq!(names(&started).last(), Some(&"coverage-verdict"));
    }

    #[test]
    fn only_notes_a_failing_verdict_where_the_floors_do_not_apply() {
        let (code, started) = go(false, None, false, &[("coverage-verdict", 1)]);
        assert_eq!(code, 0);
        assert_eq!(names(&started).last(), Some(&"doc-tests"));
    }

    #[test]
    fn always_fails_a_failing_test_run() {
        let (code, started) = go(false, None, false, &[("coverage", 101)]);
        assert_eq!(code, 101);
        assert_eq!(names(&started).last(), Some(&"coverage"));
    }
}
