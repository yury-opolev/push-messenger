//! A pull request may only make the list of old problems smaller.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::baseline::{Baseline, join_values};
use crate::git::{check_revision, run_git};
use crate::limits::Measure;
use crate::problem_text::describe_limit;
use crate::renames::follow_renames;

/// What got worse in `head` compared with `base`: an entry that is new, a number that is
/// higher, a value that is new. For coverage, where the number is a floor, a lower number is
/// worse. A path that `renames` maps to another path takes its entries along.
pub fn find_growth(
    base: &Baseline,
    head: &Baseline,
    renames: &BTreeMap<String, String>,
) -> Vec<String> {
    let base = follow_renames(base, renames).0;
    let mut problems = Vec::new();
    for ((measure, key), head_values) in &head.0 {
        match base.get(&(measure.clone(), key.clone())) {
            None => problems.push(format!(
                "{measure} {key}: new entry {} ({}). An entry may not be added to the list of old problems.",
                join_values(head_values),
                describe_limit(measure, key, None)
            )),
            Some(base_values) => {
                let is_floor = measure == Measure::Coverage.name();
                problems.extend(compare_values(measure, key, base_values, head_values, is_floor));
            }
        }
    }
    problems
}

/// One message for each value that is worse than the value in the same place, and for each
/// value that has no place in the old list.
fn compare_values(
    measure: &str,
    key: &str,
    base_values: &[u32],
    head_values: &[u32],
    is_floor: bool,
) -> Vec<String> {
    head_values
        .iter()
        .enumerate()
        .filter_map(|(index, head_value)| {
            describe_if_worse(measure, key, base_values.get(index), *head_value, is_floor)
        })
        .collect()
}

fn describe_if_worse(
    measure: &str,
    key: &str,
    base_value: Option<&u32>,
    head_value: u32,
    is_floor: bool,
) -> Option<String> {
    let limit = describe_limit(measure, key, None);
    let Some(base_value) = base_value else {
        return Some(format!(
            "{measure} {key}: extra value {head_value} ({limit}). A value may not be added to the list of old problems."
        ));
    };
    let is_worse = if is_floor {
        head_value < *base_value
    } else {
        head_value > *base_value
    };
    let direction = if is_floor { "down" } else { "up" };
    is_worse.then(|| {
        format!(
            "{measure} {key}: {base_value} went {direction} to {head_value} ({limit}). A number may not move that way in the list of old problems."
        )
    })
}

/// The list as the commit `commit` has it. `None` only when the commit exists and has no such
/// file: the first version of the list. Anything else that goes wrong is an error.
pub fn read_base(root: &Path, commit: &str, file: &str) -> Result<Option<Baseline>> {
    let Some(text) = read_base_text(root, commit, file)? else {
        return Ok(None);
    };
    let baseline = Baseline::parse(&text)
        .with_context(|| format!("{file} in commit {commit} cannot be read"))?;
    Ok(Some(baseline))
}

/// The text of `file` as the commit `commit` has it; `None` when the commit has no such file.
pub fn read_base_text(root: &Path, commit: &str, file: &str) -> Result<Option<String>> {
    check_revision(commit)?;
    let commit_name = format!("{commit}^{{commit}}");
    run_git(root, &["rev-parse", "--verify", "--quiet", &commit_name]).with_context(|| {
        format!(
            "base commit {commit} not found; fetch it, for example with `git fetch origin main`"
        )
    })?;
    let listing = run_git(
        root,
        &["ls-tree", "--full-tree", "--name-only", commit, "--", file],
    )?;
    if listing.is_empty() {
        return Ok(None);
    }
    let blob = run_git(root, &["show", &format!("{commit}:{file}")])?;
    let text = String::from_utf8(blob)
        .with_context(|| format!("{file} in commit {commit} is not UTF-8"))?;
    Ok(Some(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_repository::TestRepository;

    fn list(text: &str) -> Baseline {
        Baseline::parse(text).unwrap()
    }

    fn growth(base: &str, head: &str) -> Vec<String> {
        find_growth(&list(base), &list(head), &BTreeMap::new())
    }

    #[test]
    fn reports_a_key_that_is_new() {
        let problems = growth(
            "cyclomatic\tcrates/a run\t12\n",
            "cyclomatic\tcrates/a new\t11\ncyclomatic\tcrates/a run\t12\n",
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("crates/a new"), "{problems:?}");
    }

    #[test]
    fn reports_a_key_that_is_new_for_another_measure() {
        let problems = growth(
            "cyclomatic\tcrates/a run\t12\n",
            "cognitive\tcrates/a run\t12\ncyclomatic\tcrates/a run\t12\n",
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("cognitive"), "{problems:?}");
    }

    #[test]
    fn reports_a_higher_number_with_both_numbers() {
        let problems = growth(
            "cyclomatic\tcrates/a run\t12\n",
            "cyclomatic\tcrates/a run\t13\n",
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("12"), "{problems:?}");
        assert!(problems[0].contains("13"), "{problems:?}");
    }

    #[test]
    fn reports_a_higher_number_in_any_place_of_the_values() {
        let problems = growth(
            "cyclomatic\tcrates/a run\t20,12\n",
            "cyclomatic\tcrates/a run\t20,13\n",
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn reports_an_extra_value() {
        let problems = growth(
            "cyclomatic\tcrates/a run\t12\n",
            "cyclomatic\tcrates/a run\t12,11\n",
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("11"), "{problems:?}");
    }

    #[test]
    fn does_not_report_a_lower_number_a_removed_value_or_a_removed_entry() {
        assert!(growth("cyclomatic\ta\t12\n", "cyclomatic\ta\t11\n").is_empty());
        assert!(growth("cyclomatic\ta\t12,11\n", "cyclomatic\ta\t12\n").is_empty());
        assert!(
            growth(
                "cyclomatic\ta\t12\ncyclomatic\tb\t12\n",
                "cyclomatic\tb\t12\n"
            )
            .is_empty()
        );
        assert!(growth("cyclomatic\ta\t12\n", "").is_empty());
    }

    #[test]
    fn does_not_report_an_entry_that_is_the_same() {
        let text = "cyclomatic\ta\t12,11\nfile-lines\tx.js\t600\n";
        assert!(growth(text, text).is_empty());
    }

    #[test]
    fn treats_coverage_the_other_way_round() {
        let base = "coverage\tcrates/a/src/lib.rs\t72\n";
        assert!(growth(base, "coverage\tcrates/a/src/lib.rs\t73\n").is_empty());
        assert!(growth(base, "").is_empty());
        let lower = growth(base, "coverage\tcrates/a/src/lib.rs\t71\n");
        assert_eq!(lower.len(), 1, "{lower:?}");
        assert!(
            lower[0].contains("72") && lower[0].contains("71"),
            "{lower:?}"
        );
        let added = growth(
            base,
            "coverage\tcrates/a/src/lib.rs\t72\ncoverage\tcrates/a/src/new.rs\t50\n",
        );
        assert_eq!(added.len(), 1, "{added:?}");
        assert!(added[0].contains("crates/a/src/new.rs"), "{added:?}");
    }

    #[test]
    fn names_the_limit_in_every_message() {
        let new = growth("", "cyclomatic\tcrates/a run\t12\n");
        assert!(new[0].contains("the limit is 10"), "{new:?}");
        let up = growth(
            "cyclomatic\tcrates/a run\t12\n",
            "cyclomatic\tcrates/a run\t13\n",
        );
        assert!(up[0].contains("the limit is 10"), "{up:?}");
        let extra = growth(
            "cyclomatic\tcrates/a run\t12\n",
            "cyclomatic\tcrates/a run\t12,11\n",
        );
        assert!(extra[0].contains("the limit is 10"), "{extra:?}");
    }

    #[test]
    fn follows_a_renamed_path() {
        let renames = BTreeMap::from([("docs/a.md".to_string(), "docs/b.md".to_string())]);
        let base = list("doc-sentence\tdocs/a.md\t12\n");
        let same = list("doc-sentence\tdocs/b.md\t12\n");
        assert!(find_growth(&base, &same, &renames).is_empty());
        let lower = list("doc-sentence\tdocs/b.md\t3\n");
        assert!(find_growth(&base, &lower, &renames).is_empty());
        let higher = list("doc-sentence\tdocs/b.md\t13\n");
        assert_eq!(find_growth(&base, &higher, &renames).len(), 1);
        assert_eq!(find_growth(&base, &same, &BTreeMap::new()).len(), 1);
    }

    #[test]
    fn follows_a_renamed_path_in_coverage_too() {
        let renames = BTreeMap::from([("a.rs".to_string(), "b.rs".to_string())]);
        let base = list("coverage\ta.rs\t72\n");
        assert!(find_growth(&base, &list("coverage\tb.rs\t72\n"), &renames).is_empty());
        assert_eq!(
            find_growth(&base, &list("coverage\tb.rs\t60\n"), &renames).len(),
            1
        );
    }

    #[test]
    fn does_not_use_a_rename_for_the_name_of_a_function() {
        let renames = BTreeMap::from([("crates/a".to_string(), "crates/b".to_string())]);
        let problems = find_growth(
            &list("cyclomatic\tcrates/a run\t12\n"),
            &list("cyclomatic\tcrates/b run\t12\n"),
            &renames,
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    fn two_commits() -> (TestRepository, String) {
        let repository = TestRepository::new();
        repository.track("quality/baseline.txt", "cyclomatic\tcrates/a run\t12\n");
        let commit = repository.commit_all("first");
        (repository, commit)
    }

    #[test]
    fn reads_the_list_from_a_commit_and_not_from_the_folder() {
        let (repository, commit) = two_commits();
        repository.write("quality/baseline.txt", "cyclomatic\tcrates/a run\t99\n");
        let base = read_base(repository.root(), &commit, "quality/baseline.txt")
            .unwrap()
            .unwrap();
        assert_eq!(base.0.values().next().unwrap(), &vec![12]);
    }

    #[test]
    fn gives_none_only_when_the_commit_has_no_such_file() {
        let (repository, commit) = two_commits();
        let missing = read_base(repository.root(), &commit, "quality/coverage-baseline.txt");
        assert!(missing.unwrap().is_none());
    }

    #[test]
    fn fails_when_the_commit_does_not_exist() {
        let (repository, _) = two_commits();
        for commit in [
            "0123456789012345678901234567890123456789",
            "no-such-branch",
            "",
        ] {
            let result = read_base(repository.root(), commit, "quality/baseline.txt");
            assert!(result.is_err(), "{commit:?}");
        }
    }

    #[test]
    fn refuses_a_commit_that_looks_like_an_option() {
        let (repository, _) = two_commits();
        let error = read_base(repository.root(), "--all", "quality/baseline.txt").unwrap_err();
        assert!(format!("{error:#}").contains("--all"), "{error:#}");
    }

    #[test]
    fn fails_when_the_folder_is_not_a_repository() {
        let folder = tempfile::tempdir().unwrap();
        let commit = "0123456789012345678901234567890123456789";
        assert!(read_base(folder.path(), commit, "quality/baseline.txt").is_err());
    }

    #[test]
    fn fails_when_the_list_of_the_commit_is_malformed() {
        let repository = TestRepository::new();
        repository.track("quality/baseline.txt", "cyclomatic\ta\n");
        let commit = repository.commit_all("broken");
        let error = read_base(repository.root(), &commit, "quality/baseline.txt").unwrap_err();
        let message = format!("{error:#}");
        assert!(message.contains("quality/baseline.txt"), "{message}");
        assert!(message.contains("line 1"), "{message}");
    }
}
