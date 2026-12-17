//! Files that git sees as renamed since the base commit.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::git::{check_revision, run_git};

/// Old path to new path for every file that was renamed between `base` and `HEAD`. A file
/// that was renamed and changed a little counts too, as git sees it.
pub fn read_renames(root: &Path, base: &str) -> Result<BTreeMap<String, String>> {
    check_revision(base)?;
    let arguments = [
        "diff",
        "--no-ext-diff",
        "-M",
        "--name-status",
        "-z",
        "--diff-filter=R",
        base,
        "HEAD",
        "--",
    ];
    let listing = String::from_utf8(run_git(root, &arguments)?)
        .context("git printed a path that is not UTF-8")?;
    let mut fields = listing.split('\0').filter(|field| !field.is_empty());
    let mut renames = BTreeMap::new();
    while let Some(_status) = fields.next() {
        if let (Some(old), Some(new)) = (fields.next(), fields.next()) {
            renames.insert(old.to_string(), new.to_string());
        }
    }
    Ok(renames)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_repository::TestRepository;

    const TEXT: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\neight\n";

    fn renamed(repository: &TestRepository, base: &str) -> Vec<(String, String)> {
        read_renames(repository.root(), base)
            .unwrap()
            .into_iter()
            .collect()
    }

    #[test]
    fn finds_a_renamed_file() {
        let repository = TestRepository::new();
        repository.track("docs/a.md", TEXT);
        let base = repository.commit_all("first");
        repository.write("docs/sub/b.md", TEXT);
        repository.remove("docs/a.md");
        repository.commit_all("second");
        assert_eq!(
            renamed(&repository, &base),
            [("docs/a.md".to_string(), "docs/sub/b.md".to_string())]
        );
    }

    #[test]
    fn finds_a_file_that_was_renamed_and_changed_a_little() {
        let repository = TestRepository::new();
        repository.track("a.md", TEXT);
        let base = repository.commit_all("first");
        repository.remove("a.md");
        repository.write("b.md", &format!("{TEXT}nine\n"));
        repository.commit_all("second");
        assert_eq!(
            renamed(&repository, &base),
            [("a.md".to_string(), "b.md".to_string())]
        );
    }

    #[test]
    fn finds_nothing_for_a_file_that_was_only_changed_copied_or_replaced() {
        let repository = TestRepository::new();
        repository.track("a.md", TEXT);
        let base = repository.commit_all("first");
        repository.write("a.md", &format!("{TEXT}more\n"));
        repository.write("copy.md", TEXT);
        repository.commit_all("second");
        assert!(renamed(&repository, &base).is_empty());
    }

    #[test]
    fn finds_nothing_when_nothing_changed() {
        let repository = TestRepository::new();
        repository.track("a.md", TEXT);
        let base = repository.commit_all("first");
        assert!(renamed(&repository, &base).is_empty());
    }

    #[test]
    fn handles_paths_with_spaces_and_unusual_letters() {
        let repository = TestRepository::new();
        repository.track("my docs/ä.md", TEXT);
        let base = repository.commit_all("first");
        repository.remove("my docs/ä.md");
        repository.write("my docs/ö b.md", TEXT);
        repository.commit_all("second");
        assert_eq!(
            renamed(&repository, &base),
            [("my docs/ä.md".to_string(), "my docs/ö b.md".to_string())]
        );
    }

    #[test]
    fn fails_for_a_commit_that_does_not_exist() {
        let repository = TestRepository::new();
        repository.track("a.md", TEXT);
        repository.commit_all("first");
        assert!(read_renames(repository.root(), "no-such-commit").is_err());
        assert!(read_renames(repository.root(), "--cached").is_err());
    }
}
