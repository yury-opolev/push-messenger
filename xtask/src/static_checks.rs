//! The `static` command: everything that needs no build, compared with the list of old
//! problems.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::baseline::{BASELINE_PATH, Baseline, COVERAGE_BASELINE_PATH};
use crate::coverage_floors::read_floor_list;
use crate::documents::find_document_problems;
use crate::duplicates::duplicate_percent;
use crate::functions::find_code_problems;
use crate::git::find_merge_base;
use crate::growth::{find_growth, read_base};
use crate::limits::{Finding, Measure, Scope};
use crate::other_files::find_long_files;
use crate::quality_page::read_page_problems;
use crate::renames::{describe_old_paths, follow_renames, read_renames};
use crate::silenced::find_silenced;
use crate::sources::{RustFile, read_rust_files};
use crate::versions::find_version_problems;
use crate::workspace_lints::find_weakened_lints;

/// Every value over a limit that is kept in the list of old problems: code, silenced rules,
/// long files that are not Rust and documents.
pub fn collect_findings(root: &Path, files: &[RustFile]) -> Result<Vec<Finding>> {
    let mut findings = find_code_problems(files)?;
    findings.extend(find_silenced(files, root)?);
    findings.extend(find_long_files(root)?);
    findings.extend(find_document_problems(root)?);
    Ok(findings)
}

/// Checks the repository at `root` and returns the problems as text; none means it passes.
/// `base` is the commit that the list is compared with. Without it, the base is where the
/// branch left `origin/main`. Anything that cannot be read is an error, not a pass.
pub fn run_static(root: &Path, base: Option<&str>) -> Result<Vec<String>> {
    let files = read_rust_files(root)?;
    let findings = collect_findings(root, &files)?;
    let commit = match base {
        Some(commit) => commit.to_string(),
        None => find_merge_base(root)?,
    };
    let renames = read_renames(root, &commit)?;
    let listed = read_list(root)?;
    let listed_floors = read_floor_list(root)?;
    let head = follow_renames(&listed, &renames);
    let floors = listed_floors
        .as_ref()
        .map(|list| follow_renames(list, &renames));
    let mut problems = describe_old_paths(BASELINE_PATH, &listed, &renames)
        .into_iter()
        .collect::<Vec<_>>();
    problems.extend(
        listed_floors
            .as_ref()
            .and_then(|list| describe_old_paths(COVERAGE_BASELINE_PATH, list, &renames)),
    );
    problems.extend(find_weakened_lints(root, &commit, &renames)?);
    problems.extend(head.judge(&findings));
    problems.extend(find_too_many_copies(&files)?);
    problems.extend(find_version_problems(root)?);
    problems.extend(read_page_problems(root)?);
    let lists = Lists {
        head: &head,
        floors: floors.as_ref(),
    };
    problems.extend(find_list_growth(root, &commit, &renames, &lists)?);
    Ok(problems)
}

fn read_list(root: &Path) -> Result<Baseline> {
    let text = std::fs::read_to_string(root.join(BASELINE_PATH)).with_context(|| {
        format!("cannot read {BASELINE_PATH}; write it with `cargo xtask baseline --create`")
    })?;
    Baseline::parse(&text).with_context(|| format!("{BASELINE_PATH} cannot be read"))
}

fn find_too_many_copies(files: &[RustFile]) -> Result<Vec<String>> {
    let limit = Measure::Duplicates
        .limit(Scope::Product)
        .unwrap_or_default();
    let percent = duplicate_percent(files)?;
    eprintln!("note: {percent:.2} % of the product lines are copies (limit {limit} %)");
    if percent <= f64::from(limit) {
        return Ok(Vec::new());
    }
    Ok(vec![format!(
        "duplicates {percent:.2} % of the product lines are copies; the limit is {limit} %. Remove the copies."
    )])
}

/// The two lists of old problems as they are now, with the renames applied.
struct Lists<'list> {
    head: &'list Baseline,
    floors: Option<&'list Baseline>,
}

/// What the lists of old problems got worse since the base commit.
fn find_list_growth(
    root: &Path,
    commit: &str,
    renames: &BTreeMap<String, String>,
    lists: &Lists<'_>,
) -> Result<Vec<String>> {
    let mut problems = compare_list(root, commit, renames, BASELINE_PATH, Some(lists.head))?;
    problems.extend(compare_list(
        root,
        commit,
        renames,
        COVERAGE_BASELINE_PATH,
        lists.floors,
    )?);
    Ok(problems)
}

/// One list compared with the same list in `commit`. A commit that has no such list means
/// this is its first version. A list that was deleted is a problem.
fn compare_list(
    root: &Path,
    commit: &str,
    renames: &BTreeMap<String, String>,
    file: &str,
    head: Option<&Baseline>,
) -> Result<Vec<String>> {
    match (read_base(root, commit, file)?, head) {
        (None, Some(_)) => {
            eprintln!("note: {commit} has no {file}; this is the first version of the list");
            Ok(Vec::new())
        }
        (None, None) => Ok(Vec::new()),
        (Some(_), None) => Ok(vec![format!(
            "{file}: the list exists in {commit} and is missing now. A list may not be deleted."
        )]),
        (Some(base_list), Some(head_list)) => Ok(find_growth(&base_list, head_list, renames)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseline::{BASELINE_PATH, COVERAGE_BASELINE_PATH};
    use crate::git::run_git;
    use crate::quality_page::{PAGE_PATH, render_limit_table};
    use crate::test_repository::TestRepository;

    const FINE: &str = "pub fn fine() {}\n";
    const HEAVY: &str = "pub fn heavy(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) {}\n";
    const HEAVIER: &str =
        "pub fn heavy(a: u32, b: u32, c: u32, d: u32, e: u32, f: u32, g: u32) {}\n";
    const HEAVY_ENTRY: &str = "parameters\tcrates/a heavy\t6\n";
    const LIB: &str = "crates/a/src/lib.rs";

    /// A repository with `source` and `list`, and a commit of it to compare with.
    fn committed(source: &str, list: &str) -> (TestRepository, String) {
        let repository = TestRepository::new();
        repository.track(LIB, source);
        repository.track(BASELINE_PATH, list);
        let base = repository.commit_all("base");
        (repository, base)
    }

    /// Writes the page of the limits, unless the test wrote its own.
    fn ensure_page(repository: &TestRepository) {
        if !repository.root().join(PAGE_PATH).exists() {
            repository.write(PAGE_PATH, &render_limit_table());
        }
    }

    fn problems(repository: &TestRepository, base: &str) -> Vec<String> {
        ensure_page(repository);
        run_static(repository.root(), Some(base)).unwrap()
    }

    fn failure(repository: &TestRepository, base: &str) -> String {
        ensure_page(repository);
        format!(
            "{:#}",
            run_static(repository.root(), Some(base)).unwrap_err()
        )
    }

    #[test]
    fn passes_a_repository_with_nothing_over_a_limit() {
        let (repository, base) = committed(FINE, "");
        assert!(problems(&repository, &base).is_empty());
    }

    #[test]
    fn passes_an_old_problem_that_is_listed() {
        let (repository, base) = committed(HEAVY, HEAVY_ENTRY);
        assert!(problems(&repository, &base).is_empty());
    }

    #[test]
    fn reports_a_problem_that_is_not_listed() {
        let (repository, base) = committed(FINE, "");
        repository.write(LIB, HEAVY);
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("crates/a heavy"), "{found:?}");
    }

    #[test]
    fn reports_a_listed_problem_that_got_worse() {
        let (repository, base) = committed(HEAVY, HEAVY_ENTRY);
        repository.write(LIB, HEAVIER);
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains('7') && found[0].contains('6'),
            "{found:?}"
        );
    }

    #[test]
    fn reports_an_entry_that_nothing_matches_any_more() {
        let (repository, base) = committed(HEAVY, HEAVY_ENTRY);
        repository.write(LIB, FINE);
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("run \"cargo xtask baseline\""),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_rule_that_is_switched_off_unless_it_is_listed() {
        let source = "#[allow(dead_code)]\nfn unused() {}\n";
        let (repository, base) = committed(FINE, "");
        repository.write(LIB, source);
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("crates/a allow(dead_code)"), "{found:?}");
        let (repository, base) = committed(
            source,
            "silenced\tcrates/a allow(dead_code) (product, item)\t1\n",
        );
        assert!(problems(&repository, &base).is_empty());
    }

    #[test]
    fn reports_a_long_script_unless_it_is_listed() {
        let script = "run();\n".repeat(501);
        let (repository, base) = committed(FINE, "");
        repository.track("tools/long.js", &script);
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("tools/long.js"), "{found:?}");
        repository.write(BASELINE_PATH, "file-lines\ttools/long.js\t501\n");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "the entry is new: {found:?}");
        assert!(
            found[0].contains("new") || found[0].contains("added"),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_document_with_a_banned_word_unless_it_is_listed() {
        let (repository, base) = committed(FINE, "");
        repository.track("docs/guide.md", "We utilize it.\n");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("doc-word") && found[0].contains("docs/guide.md"),
            "{found:?}"
        );
        repository.write(BASELINE_PATH, "doc-word\tdocs/guide.md\t1\n");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "the entry is new: {found:?}");
        assert!(
            found[0].contains("new") || found[0].contains("added"),
            "{found:?}"
        );
    }

    /// A document long enough that git still sees it as the same file after a small change.
    const GUIDE: &str = "We utilize it.\n\nThe first section is plain.\n\nThe second section is plain.\n\nThe third section is plain.\n\nThe fourth section is plain.\n";

    fn repository_with_listed_document() -> (TestRepository, String) {
        let repository = TestRepository::new();
        repository.track(LIB, FINE);
        repository.track("docs/guide.md", GUIDE);
        repository.track(BASELINE_PATH, "doc-word\tdocs/guide.md\t1\n");
        let base = repository.commit_all("base");
        (repository, base)
    }

    #[test]
    fn follows_a_listed_file_that_git_renamed_but_did_not_commit() {
        let (repository, base) = repository_with_listed_document();
        repository.move_file("docs/guide.md", "docs/manual.md");
        repository.write(BASELINE_PATH, "doc-word\tdocs/manual.md\t1\n");
        let found = problems(&repository, &base);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn follows_a_listed_file_that_git_renamed_and_committed() {
        let (repository, base) = repository_with_listed_document();
        repository.move_file("docs/guide.md", "docs/manual.md");
        repository.write(BASELINE_PATH, "doc-word\tdocs/manual.md\t1\n");
        repository.commit_all("rename");
        let found = problems(&repository, &base);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn reports_a_workspace_lint_that_was_deleted() {
        let lints = "[workspace.lints.rust]\nunsafe_code = \"forbid\"\n";
        let repository = TestRepository::new();
        repository.track(LIB, FINE);
        repository.track(BASELINE_PATH, "");
        repository.track("Cargo.toml", lints);
        let base = repository.commit_all("base");
        assert!(problems(&repository, &base).is_empty());
        repository.write("Cargo.toml", "[workspace.lints.rust]\n");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("unsafe_code"), "{found:?}");
    }

    #[test]
    fn reports_a_place_with_another_version() {
        let (repository, base) = committed(FINE, "");
        let manifest = "[workspace.package]\nversion = \"0.1.2\"\n";
        repository.track("Cargo.toml", manifest);
        repository.track("deploy/helm/push-messenger/Chart.yaml", "version: 0.1.1\n");
        let found = problems(&repository, &base).join("\n");
        assert!(found.contains("Chart.yaml: version is 0.1.1"), "{found}");
    }

    #[test]
    fn reports_a_list_that_still_has_the_old_path_of_a_renamed_file() {
        let (repository, base) = repository_with_listed_document();
        repository.move_file("docs/guide.md", "docs/manual.md");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains(BASELINE_PATH), "{found:?}");
        assert!(found[0].contains("docs/guide.md"), "{found:?}");
        assert!(found[0].contains("cargo xtask baseline"), "{found:?}");
    }

    #[test]
    fn reports_a_coverage_list_that_still_has_the_old_path_without_a_report() {
        let (repository, _) = repository_with_listed_document();
        repository.track(COVERAGE_BASELINE_PATH, "coverage\tdocs/guide.md\t50\n");
        let base = repository.commit_all("floors");
        repository.move_file("docs/guide.md", "docs/manual.md");
        repository.write(BASELINE_PATH, "doc-word\tdocs/manual.md\t1\n");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains(COVERAGE_BASELINE_PATH), "{found:?}");
    }

    #[test]
    fn still_fails_a_renamed_document_that_got_worse() {
        let (repository, base) = repository_with_listed_document();
        repository.move_file("docs/guide.md", "docs/manual.md");
        repository.write(BASELINE_PATH, "doc-word\tdocs/manual.md\t1\n");
        repository.write(
            "docs/manual.md",
            &GUIDE.replace("We utilize it.", "We utilize it. We utilize it."),
        );
        assert_eq!(problems(&repository, &base).len(), 1);
    }

    #[test]
    fn passes_an_old_document_problem_that_is_listed() {
        let repository = TestRepository::new();
        repository.track(LIB, FINE);
        repository.track("docs/guide.md", "We utilize it.\n");
        repository.track(BASELINE_PATH, "doc-word\tdocs/guide.md\t1\n");
        let base = repository.commit_all("base");
        assert!(problems(&repository, &base).is_empty());
        repository.write("docs/guide.md", "We utilize it. We utilize it.\n");
        assert_eq!(problems(&repository, &base).len(), 1);
    }

    #[test]
    fn reports_a_page_that_shows_other_limits() {
        let (repository, base) = committed(FINE, "");
        repository.write(
            PAGE_PATH,
            &render_limit_table().replace("| 500 |", "| 600 |"),
        );
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("file-lines") && found[0].contains("600"),
            "{found:?}"
        );
    }

    #[test]
    fn fails_when_the_page_is_missing() {
        let (repository, base) = committed(FINE, "");
        let message = format!(
            "{:#}",
            run_static(repository.root(), Some(&base)).unwrap_err()
        );
        assert!(message.contains(PAGE_PATH), "{message}");
    }

    #[test]
    fn reports_copied_code_over_the_limit() {
        let body = "    a(1);\n".repeat(20);
        let source = format!("fn one() {{\n{body}}}\nfn two() {{\n{body}}}\n");
        let (repository, base) = committed(&source, "");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("duplicates") && found[0].contains("90.91"),
            "{found:?}"
        );
    }

    #[test]
    fn reports_an_entry_that_is_new_since_the_base() {
        let (repository, base) = committed(HEAVY, "");
        repository.write(BASELINE_PATH, HEAVY_ENTRY);
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("crates/a heavy"), "{found:?}");
    }

    #[test]
    fn reports_a_number_that_went_up_since_the_base_even_when_the_list_matches_the_code() {
        let (repository, base) = committed(HEAVY, HEAVY_ENTRY);
        repository.write(LIB, HEAVIER);
        repository.write(BASELINE_PATH, "parameters\tcrates/a heavy\t7\n");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains('7') && found[0].contains('6'),
            "{found:?}"
        );
    }

    #[test]
    fn passes_when_the_base_has_no_list_yet() {
        let repository = TestRepository::new();
        repository.track(LIB, HEAVY);
        let base = repository.commit_all("before the list");
        repository.write(BASELINE_PATH, HEAVY_ENTRY);
        assert!(problems(&repository, &base).is_empty());
    }

    #[test]
    fn still_judges_the_list_when_the_base_has_none() {
        let repository = TestRepository::new();
        repository.track(LIB, HEAVY);
        let base = repository.commit_all("before the list");
        repository.write(BASELINE_PATH, "");
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
    }

    #[test]
    fn follows_a_file_that_git_sees_as_renamed() {
        let script = "run();\n".repeat(501);
        let (repository, _) = committed(FINE, "file-lines\ttools/old.js\t501\n");
        repository.track("tools/old.js", &script);
        let base = repository.commit_all("old name");
        repository.remove("tools/old.js");
        repository.write("tools/new.js", &script);
        repository.write(BASELINE_PATH, "file-lines\ttools/new.js\t501\n");
        repository.commit_all("new name");
        assert!(problems(&repository, &base).is_empty());
    }

    #[test]
    fn fails_without_a_list() {
        let (repository, base) = committed(FINE, "");
        repository.remove(BASELINE_PATH);
        assert!(failure(&repository, &base).contains(BASELINE_PATH));
    }

    #[test]
    fn fails_for_a_list_that_cannot_be_read() {
        let (repository, base) = committed(FINE, "");
        repository.write(BASELINE_PATH, "parameters\tcrates/a heavy\n");
        let message = failure(&repository, &base);
        assert!(
            message.contains(BASELINE_PATH) && message.contains("line 1"),
            "{message}"
        );
    }

    #[test]
    fn fails_for_a_base_that_does_not_exist() {
        let (repository, _) = committed(FINE, "");
        let message = failure(&repository, "0123456789012345678901234567890123456789");
        assert!(message.contains("0123456789"), "{message}");
    }

    #[test]
    fn fails_for_a_file_that_does_not_parse() {
        let (repository, base) = committed(FINE, "");
        repository.write(LIB, "fn broken( {");
        assert!(failure(&repository, &base).contains(LIB));
    }

    #[test]
    fn fails_when_there_is_no_rust_file() {
        let repository = TestRepository::new();
        repository.track(BASELINE_PATH, "");
        let base = repository.commit_all("empty");
        assert!(failure(&repository, &base).contains("no Rust files"));
    }

    #[test]
    fn takes_the_base_from_origin_main_and_says_how_to_fetch_it() {
        let (repository, base) = committed(HEAVY, HEAVY_ENTRY);
        ensure_page(&repository);
        let message = format!("{:#}", run_static(repository.root(), None).unwrap_err());
        assert!(message.contains("git fetch origin main"), "{message}");
        run_git(
            repository.root(),
            &["update-ref", "refs/remotes/origin/main", &base],
        )
        .unwrap();
        repository.write(LIB, HEAVIER);
        repository.write(BASELINE_PATH, "parameters\tcrates/a heavy\t7\n");
        let found = run_static(repository.root(), None).unwrap();
        assert_eq!(found.len(), 1, "{found:?}");
    }

    const FLOOR: &str = "coverage\tcrates/a/src/lib.rs\t72\n";

    /// A repository whose base commit has the coverage list `list`.
    fn committed_with_floors(list: &str) -> (TestRepository, String) {
        let (repository, _) = committed(FINE, "");
        repository.track(COVERAGE_BASELINE_PATH, list);
        let base = repository.commit_all("floors");
        (repository, base)
    }

    #[test]
    fn passes_a_coverage_list_that_stays_the_same_or_rises() {
        let (repository, base) = committed_with_floors(FLOOR);
        assert!(problems(&repository, &base).is_empty());
        repository.write(
            COVERAGE_BASELINE_PATH,
            "coverage\tcrates/a/src/lib.rs\t80\n",
        );
        assert!(problems(&repository, &base).is_empty());
    }

    #[test]
    fn reports_a_floor_that_went_down_since_the_base() {
        let (repository, base) = committed_with_floors(FLOOR);
        repository.write(
            COVERAGE_BASELINE_PATH,
            "coverage\tcrates/a/src/lib.rs\t60\n",
        );
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("72") && found[0].contains("60"),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_floor_that_is_new_since_the_base() {
        let (repository, base) = committed_with_floors(FLOOR);
        repository.write(
            COVERAGE_BASELINE_PATH,
            &format!("{FLOOR}coverage\tcrates/b/src/lib.rs\t10\n"),
        );
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("crates/b/src/lib.rs"), "{found:?}");
    }

    #[test]
    fn accepts_the_first_version_of_the_coverage_list_and_only_then() {
        let (repository, base) = committed(FINE, "");
        repository.write(COVERAGE_BASELINE_PATH, FLOOR);
        assert!(problems(&repository, &base).is_empty());
        assert!(failure_for_unknown_base(&repository).contains("0123456789"));
    }

    fn failure_for_unknown_base(repository: &TestRepository) -> String {
        failure(repository, "0123456789012345678901234567890123456789")
    }

    #[test]
    fn needs_no_coverage_list_while_the_base_has_none() {
        let (repository, base) = committed(FINE, "");
        assert!(!repository.root().join(COVERAGE_BASELINE_PATH).exists());
        assert!(problems(&repository, &base).is_empty());
    }

    #[test]
    fn reports_a_coverage_list_that_was_deleted() {
        let (repository, base) = committed_with_floors(FLOOR);
        repository.remove(COVERAGE_BASELINE_PATH);
        let found = problems(&repository, &base);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains(COVERAGE_BASELINE_PATH), "{found:?}");
    }

    #[test]
    fn fails_for_a_coverage_list_that_cannot_be_read() {
        let (repository, base) = committed_with_floors(FLOOR);
        repository.write(COVERAGE_BASELINE_PATH, "coverage\tbroken\n");
        let message = failure(&repository, &base);
        assert!(message.contains(COVERAGE_BASELINE_PATH), "{message}");
    }

    #[test]
    fn follows_a_floor_of_a_file_that_git_sees_as_renamed() {
        let source = "pub fn run() {\n    step();\n}\n".repeat(4);
        let (repository, _) = committed(FINE, "");
        repository.track("crates/a/src/old.rs", &source);
        repository.track(
            COVERAGE_BASELINE_PATH,
            "coverage\tcrates/a/src/old.rs\t50\n",
        );
        let base = repository.commit_all("old name");
        repository.remove("crates/a/src/old.rs");
        repository.write("crates/a/src/new.rs", &source);
        repository.write(
            COVERAGE_BASELINE_PATH,
            "coverage\tcrates/a/src/new.rs\t50\n",
        );
        repository.commit_all("new name");
        assert!(problems(&repository, &base).is_empty());
    }
}
