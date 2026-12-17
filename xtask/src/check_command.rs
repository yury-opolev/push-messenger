//! The `check` command: every gate in one run.

use std::path::Path;
use std::process::ExitCode;

use crate::arguments::Options;
use crate::check::Step;
use crate::check_run::run_check;
use crate::hook::is_hook_installed;
use crate::step_process::run_process;

/// Runs the check in `root`. It only says when the pre-push hook is off; it never changes a
/// git setting.
pub fn run_check_command(root: &Path, options: &Options) -> ExitCode {
    if !is_hook_installed(root) {
        eprintln!("note: the pre-push hook is off. Turn it on with `cargo xtask hook`.");
    }
    let mut run = |step: &Step| run_process(root, step);
    let enforces_coverage = cfg!(target_os = "linux");
    let code = run_check(
        options.is_quick,
        options.base.as_deref(),
        enforces_coverage,
        &mut run,
    );
    ExitCode::from(exit_byte(code))
}

/// An exit code as the one byte a process can return. What does not fit is a plain failure.
fn exit_byte(code: i32) -> u8 {
    u8::try_from(code).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_a_code_that_fits_in_a_byte() {
        assert_eq!(exit_byte(0), 0);
        assert_eq!(exit_byte(101), 101);
        assert_eq!(exit_byte(255), 255);
    }

    #[test]
    fn turns_a_code_that_does_not_fit_into_one() {
        assert_eq!(exit_byte(256), 1);
        assert_eq!(exit_byte(-1), 1);
        assert_eq!(exit_byte(i32::MIN), 1);
    }
}
