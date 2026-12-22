//! Whether a new Coda process has a goal from its start.

use std::ffi::OsStr;

/// The variable Coda reads a goal from; `--goal` sets it.
pub(super) const GOAL_ENV: &str = "CODA_SERVE_GOAL";

/// `args` (after `coda serve`) or `inherited`, the value of [`GOAL_ENV`], set a goal. An
/// argument that switches approvals off needs no check: next to the bridge's own
/// `--permission-mode` Coda refuses it and does not start.
pub(super) fn starts_with_goal(args: &[String], inherited: Option<&OsStr>) -> bool {
    let is_goal = |arg: &String| arg == "--goal" || arg.starts_with("--goal=");
    args.iter().any(is_goal) || inherited.is_some_and(|goal| !goal.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Backend;
    use crate::coda::CodaBackend;
    use crate::config::CodaConfig;

    fn with_args(args: &[&str]) -> bool {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        starts_with_goal(&args, None)
    }

    #[test]
    fn a_goal_comes_from_the_arguments_or_the_environment() {
        assert!(with_args(&["--model", "m", "--goal", "ship"]));
        assert!(with_args(&["--goal=ship"]));
        assert!(!with_args(&["--goal-timeout", "2h"]));
        assert!(!with_args(&[]));
        assert!(starts_with_goal(&[], Some(OsStr::new("ship"))));
        assert!(!starts_with_goal(&[], Some(OsStr::new(""))));
    }

    #[test]
    fn the_backend_says_that_its_arguments_set_a_goal() {
        let backend = |args: &[&str]| {
            let config = CodaConfig {
                exe: "coda".into(),
                args: args.iter().map(|arg| (*arg).to_owned()).collect(),
            };
            CodaBackend::new(config, tokio::sync::mpsc::unbounded_channel().0)
        };
        assert!(backend(&["--goal", "ship"]).starts_with_goal());
        assert!(!backend(&["--model", "m"]).starts_with_goal());
    }
}
