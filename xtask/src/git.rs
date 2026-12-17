//! Running `git` the same way everywhere.

use std::ffi::OsStr;
use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

/// A `git` command that runs in `folder`. A hook sets `GIT_*` variables that would point
/// it at another repository, so they are removed.
pub fn git_command(folder: &Path) -> Command {
    let mut command = Command::new("git");
    command.current_dir(folder);
    for (name, _) in std::env::vars_os() {
        if is_git_variable(&name) {
            command.env_remove(name);
        }
    }
    command
}

/// Runs `git` with `arguments` in `folder` and returns what it printed.
pub fn run_git(folder: &Path, arguments: &[&str]) -> Result<Vec<u8>> {
    let output = git_command(folder)
        .args(arguments)
        .output()
        .with_context(|| format!("cannot run git {}", arguments.join(" ")))?;
    if !output.status.success() {
        bail!(
            "git {} failed in {}: {}",
            arguments.join(" "),
            folder.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(output.stdout)
}

/// The commit where the branch left `origin/main`: what a pull request is compared with.
pub fn find_merge_base(root: &Path) -> Result<String> {
    let printed = run_git(root, &["merge-base", "origin/main", "HEAD"]).context(
        "cannot find where this branch left origin/main; fetch main first with `git fetch origin main`",
    )?;
    Ok(String::from_utf8_lossy(&printed).trim().to_string())
}

/// Refuses what could not be a revision, so that a revision is never read as an option.
pub fn check_revision(revision: &str) -> Result<()> {
    if revision.is_empty() || revision.starts_with('-') {
        bail!("`{revision}` is not a commit");
    }
    Ok(())
}

fn is_git_variable(name: &OsStr) -> bool {
    name.to_string_lossy().starts_with("GIT_")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_the_variables_a_hook_sets() {
        for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_PREFIX"] {
            assert!(is_git_variable(OsStr::new(name)), "{name}");
        }
        for name in ["PATH", "HOME", "MY_GIT_DIR", "git_dir"] {
            assert!(!is_git_variable(OsStr::new(name)), "{name}");
        }
    }

    #[test]
    fn refuses_a_revision_that_is_empty_or_looks_like_an_option() {
        assert!(check_revision("").is_err());
        assert!(check_revision("--all").is_err());
        assert!(check_revision("-p").is_err());
        assert!(check_revision("origin/main").is_ok());
        assert!(check_revision("ddf9d92").is_ok());
    }

    #[test]
    fn returns_what_git_printed() {
        let folder = tempfile::tempdir().unwrap();
        run_git(folder.path(), &["init", "--quiet"]).unwrap();
        let printed = run_git(folder.path(), &["rev-parse", "--is-inside-work-tree"]).unwrap();
        assert_eq!(String::from_utf8(printed).unwrap().trim(), "true");
    }

    #[test]
    fn says_which_command_failed_and_where() {
        let folder = tempfile::tempdir().unwrap();
        let error = run_git(folder.path(), &["rev-parse", "no-such-revision"]).unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("git rev-parse no-such-revision failed in"),
            "{message}"
        );
    }
}
