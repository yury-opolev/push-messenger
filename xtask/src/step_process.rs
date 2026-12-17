//! Starting one step as a program.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result};

use crate::check::Step;

/// Runs `step` in `root`, with its output on the screen, and returns its exit code. A program
/// that cannot start is an error. A program that ends without a code counts as 1.
pub fn run_process(root: &Path, step: &Step) -> Result<i32> {
    let status = Command::new(step.program)
        .args(&step.arguments)
        .current_dir(root)
        .status()
        .with_context(|| format!("cannot start `{}` for step `{}`", step.program, step.name))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn step(program: &'static str, arguments: &[&str]) -> Step {
        Step {
            name: "test",
            program,
            arguments: arguments
                .iter()
                .map(|argument| argument.to_string())
                .collect(),
        }
    }

    #[test]
    fn returns_zero_for_a_program_that_succeeds() {
        let folder = tempfile::tempdir().unwrap();
        assert_eq!(
            run_process(folder.path(), &step("git", &["--version"])).unwrap(),
            0
        );
    }

    #[test]
    fn returns_the_code_of_a_program_that_fails() {
        let folder = tempfile::tempdir().unwrap();
        let code = run_process(folder.path(), &step("git", &["no-such-command-here"])).unwrap();
        assert_ne!(code, 0);
    }

    #[test]
    fn runs_in_the_folder_it_is_given() {
        let folder = tempfile::tempdir().unwrap();
        let code = run_process(folder.path(), &step("git", &["rev-parse", "--git-dir"])).unwrap();
        assert_ne!(code, 0, "a plain folder is not a repository");
    }

    #[test]
    fn names_a_program_that_cannot_start() {
        let folder = tempfile::tempdir().unwrap();
        let error = run_process(folder.path(), &step("xtask-no-such-program", &[])).unwrap_err();
        assert!(
            format!("{error:#}").contains("xtask-no-such-program"),
            "{error:#}"
        );
    }
}
