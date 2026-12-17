//! Files that git sees as renamed since the base commit.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result};

use crate::baseline::Baseline;
use crate::git::{check_revision, find_merge_base, run_git};
use crate::scope_keys::{scoped_key, split_scoped_key};

/// Old path to new path for every file that was renamed between `base` and the folder. A
/// rename that is only staged (`git mv`) counts, and so does a file that was renamed and
/// changed a little, as git sees it. A new file that is not staged is invisible to git.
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

/// The renames for a command that writes a list: since `base`, or since where the branch left
/// `origin/main`, or, when that is not known, since the last commit. A repository without a
/// commit has no renames.
pub fn read_renames_for_writing(
    root: &Path,
    base: Option<&str>,
) -> Result<BTreeMap<String, String>> {
    let commit = match base {
        Some(commit) => commit.to_string(),
        None => find_merge_base(root).unwrap_or_else(|_| "HEAD".to_string()),
    };
    if base.is_none() && run_git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err() {
        return Ok(BTreeMap::new());
    }
    read_renames(root, &commit)
}

/// The old paths of renamed files that `list` still holds entries for, once each.
pub fn find_renamed_paths(list: &Baseline, renames: &BTreeMap<String, String>) -> Vec<String> {
    let paths: BTreeSet<&str> = list
        .0
        .keys()
        .map(|(_, key)| split_scoped_key(key).0)
        .filter(|path| renames.contains_key(*path))
        .collect();
    paths.into_iter().map(str::to_string).collect()
}

/// One problem when `list` (the file `file`) still holds the old path of a renamed file:
/// the list is in step with the files only after `cargo xtask baseline` wrote the new path.
pub fn describe_old_paths(
    file: &str,
    list: &Baseline,
    renames: &BTreeMap<String, String>,
) -> Option<String> {
    let old_paths = find_renamed_paths(list, renames);
    if old_paths.is_empty() {
        return None;
    }
    let named: Vec<String> = old_paths
        .iter()
        .map(|old| format!("{old} (now {})", renames[old]))
        .collect();
    Some(format!(
        "{file}: the list still has the old path of a renamed file: {}. Write the new path: run \"cargo xtask baseline\".",
        named.join(", ")
    ))
}

/// `list` with the entries of every renamed file moved to its new path. Only keys that are a
/// path change, with or without the ` (tests)` ending; the name of a function or a rule never
/// equals a path. An entry that already sits at the new path stays as it is.
pub fn follow_renames(list: &Baseline, renames: &BTreeMap<String, String>) -> Baseline {
    let mut entries = BTreeMap::new();
    let mut moved = Vec::new();
    for ((measure, key), values) in &list.0 {
        let (path, scope) = split_scoped_key(key);
        match renames.get(path) {
            Some(new_path) => moved.push((measure, scoped_key(new_path, scope), values)),
            None => {
                entries.insert((measure.clone(), key.clone()), values.clone());
            }
        }
    }
    for (measure, key, values) in moved {
        entries
            .entry((measure.clone(), key))
            .or_insert_with(|| values.clone());
    }
    Baseline(entries)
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
    fn finds_a_rename_that_is_staged_and_not_committed() {
        let repository = TestRepository::new();
        repository.track("docs/a.md", TEXT);
        let base = repository.commit_all("first");
        repository.move_file("docs/a.md", "docs/b.md");
        assert_eq!(
            renamed(&repository, &base),
            [("docs/a.md".to_string(), "docs/b.md".to_string())]
        );
    }

    #[test]
    fn finds_a_rename_that_was_committed_before_a_later_change() {
        let repository = TestRepository::new();
        repository.track("docs/a.md", TEXT);
        let base = repository.commit_all("first");
        repository.move_file("docs/a.md", "docs/b.md");
        repository.commit_all("second");
        repository.write("docs/b.md", &format!("{TEXT}nine\n"));
        assert_eq!(
            renamed(&repository, &base),
            [("docs/a.md".to_string(), "docs/b.md".to_string())]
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

    fn list(text: &str) -> Baseline {
        Baseline::parse(text).unwrap()
    }

    fn renames(from: &str, to: &str) -> BTreeMap<String, String> {
        BTreeMap::from([(from.to_string(), to.to_string())])
    }

    #[test]
    fn moves_the_entries_of_a_renamed_file_to_the_new_path() {
        let old = list("coverage\ta.rs\t72\ndoc-word\ta.rs\t2\nfile-lines\tz.rs\t600\n");
        let followed = follow_renames(&old, &renames("a.rs", "b.rs"));
        assert_eq!(
            followed.to_text(),
            "coverage\tb.rs\t72\ndoc-word\tb.rs\t2\nfile-lines\tz.rs\t600\n"
        );
    }

    #[test]
    fn keeps_the_test_ending_of_a_key_when_the_file_is_renamed() {
        let old = list("file-lines\ta.rs (tests)\t1200\n");
        let followed = follow_renames(&old, &renames("a.rs", "b.rs"));
        assert_eq!(followed.to_text(), "file-lines\tb.rs (tests)\t1200\n");
    }

    #[test]
    fn does_not_use_a_rename_for_the_name_of_a_function_or_a_rule() {
        let old = list("cyclomatic\tcrates/a run\t12\nsilenced\tcrates/a ignore (test, item)\t1\n");
        let followed = follow_renames(&old, &renames("crates/a", "crates/b"));
        assert_eq!(followed, old);
    }

    #[test]
    fn finds_the_old_paths_that_a_list_still_holds() {
        let old = list(
            "coverage\ta.rs\t72\ncoverage\tc.rs\t1\ncyclomatic\tcrates/a run\t12\nfile-lines\ta.rs\t600\nfile-lines\ta.rs (tests)\t1200\n",
        );
        let found = find_renamed_paths(&old, &renames("a.rs", "b.rs"));
        assert_eq!(found, ["a.rs"]);
        assert!(
            find_renamed_paths(
                &follow_renames(&old, &renames("a.rs", "b.rs")),
                &renames("a.rs", "b.rs")
            )
            .is_empty()
        );
    }

    #[test]
    fn prefers_an_entry_that_is_already_at_the_new_path() {
        let old = list("coverage\ta.rs\t10\ncoverage\tb.rs\t80\n");
        let followed = follow_renames(&old, &renames("a.rs", "b.rs"));
        assert_eq!(followed.to_text(), "coverage\tb.rs\t80\n");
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
