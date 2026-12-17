//! Files that the coverage report cannot see: tests for them run elsewhere, such as the Node
//! tests of `bindings/node`, or the files only build on Windows or macOS. The list of floors of
//! the base gives them floor 0.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::Result;

use crate::baseline::{Baseline, COVERAGE_BASELINE_PATH};
use crate::coverage_floors::read_floors;
use crate::file_coverage::TOTAL_KEY;
use crate::growth::read_base;
use crate::renames::follow_renames;

/// The files with floor 0 in the list of floors of `commit`, with the renames applied. A file
/// of the change is not on this set just because the change gives it floor 0: that needs the
/// owner's approval. While `commit` has no list at all (the first version), the list in the
/// folder, `head`, is used.
pub fn find_unseen_files(
    root: &Path,
    commit: &str,
    renames: &BTreeMap<String, String>,
    head: &Baseline,
) -> Result<BTreeSet<String>> {
    let list = match read_base(root, commit, COVERAGE_BASELINE_PATH)? {
        Some(base) => follow_renames(&base, renames),
        None => head.clone(),
    };
    Ok(read_floors(&list)?
        .into_iter()
        .filter(|(key, floor)| *floor == 0 && *key != TOTAL_KEY)
        .map(|(key, _)| key.to_string())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_repository::TestRepository;

    fn list(text: &str) -> Baseline {
        Baseline::parse(text).unwrap()
    }

    fn found(repository: &TestRepository, commit: &str, head: &str) -> Vec<String> {
        find_unseen_files(repository.root(), commit, &BTreeMap::new(), &list(head))
            .unwrap()
            .into_iter()
            .collect()
    }

    #[test]
    fn takes_the_files_with_floor_zero_from_the_list_of_the_base() {
        let repository = TestRepository::new();
        repository.track(
            COVERAGE_BASELINE_PATH,
            "coverage\ta.rs\t0\ncoverage\tb.rs\t50\ncoverage\ttotal\t0\n",
        );
        let base = repository.commit_all("base");
        assert_eq!(found(&repository, &base, "coverage\tc.rs\t0\n"), ["a.rs"]);
    }

    #[test]
    fn takes_the_list_of_the_folder_while_the_base_has_none() {
        let repository = TestRepository::new();
        repository.track("x.txt", "x");
        let base = repository.commit_all("base");
        assert_eq!(found(&repository, &base, "coverage\tc.rs\t0\n"), ["c.rs"]);
    }

    #[test]
    fn follows_a_renamed_file() {
        let repository = TestRepository::new();
        repository.track(COVERAGE_BASELINE_PATH, "coverage\ta.rs\t0\n");
        let base = repository.commit_all("base");
        let renames = BTreeMap::from([("a.rs".to_string(), "b.rs".to_string())]);
        let unseen = find_unseen_files(repository.root(), &base, &renames, &list("")).unwrap();
        assert_eq!(unseen.into_iter().collect::<Vec<_>>(), ["b.rs"]);
    }

    #[test]
    fn fails_for_a_base_that_does_not_exist() {
        let repository = TestRepository::new();
        repository.track("x.txt", "x");
        repository.commit_all("base");
        let result = find_unseen_files(repository.root(), "no-such", &BTreeMap::new(), &list(""));
        assert!(result.is_err());
    }
}
