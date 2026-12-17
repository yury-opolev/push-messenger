//! The pre-push hook: one setting that points git at `.githooks`.

use std::path::Path;

use anyhow::{Result, bail};

use crate::git::run_git;

/// The folder of the hooks, from the root of the repository.
pub const HOOKS_FOLDER: &str = ".githooks";

/// Sets `core.hooksPath` of the repository at `root` to `.githooks`.
pub fn install_hook(root: &Path) -> Result<()> {
    if !root.join(HOOKS_FOLDER).is_dir() {
        bail!("there is no {HOOKS_FOLDER} folder in {}", root.display());
    }
    run_git(root, &["config", "core.hooksPath", HOOKS_FOLDER])?;
    Ok(())
}

/// Whether `core.hooksPath` of the repository at `root` is `.githooks`.
pub fn is_hook_installed(root: &Path) -> bool {
    run_git(root, &["config", "--get", "core.hooksPath"])
        .is_ok_and(|printed| String::from_utf8_lossy(&printed).trim() == HOOKS_FOLDER)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_repository::TestRepository;

    fn repository_with_hooks() -> TestRepository {
        let repository = TestRepository::new();
        repository.track(".githooks/pre-push", "#!/bin/sh\n");
        repository
    }

    #[test]
    fn is_not_installed_in_a_new_repository() {
        assert!(!is_hook_installed(repository_with_hooks().root()));
    }

    #[test]
    fn installs_the_hook_in_this_repository_only() {
        let repository = repository_with_hooks();
        install_hook(repository.root()).unwrap();
        assert!(is_hook_installed(repository.root()));
        let printed = run_git(repository.root(), &["config", "--local", "core.hooksPath"]).unwrap();
        assert_eq!(String::from_utf8(printed).unwrap().trim(), ".githooks");
    }

    #[test]
    fn is_not_installed_when_the_setting_names_another_folder() {
        let repository = repository_with_hooks();
        run_git(repository.root(), &["config", "core.hooksPath", "other"]).unwrap();
        assert!(!is_hook_installed(repository.root()));
    }

    #[test]
    fn refuses_a_repository_without_the_hooks_folder() {
        let repository = TestRepository::new();
        let message = format!("{:#}", install_hook(repository.root()).unwrap_err());
        assert!(message.contains(".githooks"), "{message}");
        assert!(!is_hook_installed(repository.root()));
    }

    #[test]
    fn is_not_installed_outside_a_repository() {
        let folder = tempfile::tempdir().unwrap();
        assert!(!is_hook_installed(folder.path()));
    }
}
