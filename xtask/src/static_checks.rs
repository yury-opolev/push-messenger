//! The `static` command: everything that needs no build, compared with the list of old
//! problems.

use std::path::Path;

use anyhow::{Context, Result};

use crate::baseline::{BASELINE_PATH, Baseline};
use crate::documents::find_document_problems;
use crate::duplicates::duplicate_percent;
use crate::functions::find_code_problems;
use crate::git::run_git;
use crate::growth::{find_growth, read_base};
use crate::limits::{Finding, Measure, Scope};
use crate::other_files::find_long_files;
use crate::renames::read_renames;
use crate::silenced::find_silenced;
use crate::sources::{RustFile, read_rust_files};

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
    let head = read_list(root)?;
    let mut problems = head.judge(&findings);
    problems.extend(find_too_many_copies(&files)?);
    problems.extend(find_list_growth(root, base, &head)?);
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

/// What the list of old problems got worse since the base commit.
fn find_list_growth(root: &Path, base: Option<&str>, head: &Baseline) -> Result<Vec<String>> {
    let commit = match base {
        Some(commit) => commit.to_string(),
        None => find_merge_base(root)?,
    };
    let Some(base_list) = read_base(root, &commit, BASELINE_PATH)? else {
        eprintln!("note: {commit} has no {BASELINE_PATH}; this is the first version of the list");
        return Ok(Vec::new());
    };
    let renames = read_renames(root, &commit)?;
    Ok(find_growth(&base_list, head, &renames))
}

fn find_merge_base(root: &Path) -> Result<String> {
    let printed = run_git(root, &["merge-base", "origin/main", "HEAD"]).context(
        "cannot find where this branch left origin/main; fetch main first with `git fetch origin main`",
    )?;
    Ok(String::from_utf8_lossy(&printed).trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::baseline::BASELINE_PATH;
    use crate::git::run_git;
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

    fn problems(repository: &TestRepository, base: &str) -> Vec<String> {
        run_static(repository.root(), Some(base)).unwrap()
    }

    fn failure(repository: &TestRepository, base: &str) -> String {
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
        let (repository, base) = committed(source, "silenced\tcrates/a allow(dead_code)\t1\n");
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
}
