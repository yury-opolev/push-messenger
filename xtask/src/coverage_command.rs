//! The commands `coverage` and `baseline --coverage`.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::baseline::{Baseline, COVERAGE_BASELINE_PATH};
use crate::baseline_command::write_first_list;
use crate::coverage::{judge_changes, judge_files};
use crate::coverage_floors::{create_floors, raise_floors, read_floor_list};
use crate::git::{check_revision, find_merge_base, run_git};
use crate::lcov::{Report, read_lcov};
use crate::renames::{follow_renames, read_renames, read_renames_for_writing};
use crate::sources::{RustFile, read_rust_files};
use crate::unseen_files::find_unseen_files;

/// Judges the coverage report at `report_path` (all product files, and the lines that
/// changed since `base`; without it, since the branch left `origin/main`) and returns the
/// problems as text. A report that is missing, empty or cut off is an error. The list of
/// floors may be missing: then every file is judged against 90 %.
pub fn run_coverage(root: &Path, report_path: &Path, base: Option<&str>) -> Result<Vec<String>> {
    let files = read_rust_files(root)?;
    let report = read_report(root, report_path)?;
    let commit = match base {
        Some(commit) => commit.to_string(),
        None => find_merge_base(root)?,
    };
    let renames = read_renames(root, &commit)?;
    let floors = read_floors_of_folder(root, &renames)?;
    let unseen = find_unseen_files(root, &commit, &renames, &floors)?;
    let mut problems = judge_files(&report, &files, &floors)?;
    let diff = read_diff(root, &commit)?;
    problems.extend(judge_changes(&report, &files, &diff, &unseen));
    Ok(problems)
}

/// The floors in the folder, with the renames of the change applied. Without a list, every
/// file is judged against 90 %.
fn read_floors_of_folder(root: &Path, renames: &BTreeMap<String, String>) -> Result<Baseline> {
    match read_floor_list(root)? {
        Some(floors) => Ok(follow_renames(&floors, renames)),
        None => {
            eprintln!("note: there is no {COVERAGE_BASELINE_PATH}; every file needs 90 %");
            Ok(Baseline::default())
        }
    }
}

/// Writes the first list of floors (`create`) or raises the floors of the existing list and
/// removes the entries that are out of date, using the lowest share of the reports. Returns a
/// line for the user.
pub fn run_coverage_baseline(
    root: &Path,
    report_paths: &[String],
    create: bool,
    base: Option<&str>,
) -> Result<String> {
    let files = read_rust_files(root)?;
    let mut reports = Vec::new();
    for path in report_paths {
        reports.push(read_report(root, Path::new(path))?);
    }
    if create {
        let list = create_floors(&reports, &files)?;
        return write_first_list(root, COVERAGE_BASELINE_PATH, &list);
    }
    raise_list(root, &reports, &files, base)
}

fn raise_list(
    root: &Path,
    reports: &[Report],
    files: &[RustFile],
    base: Option<&str>,
) -> Result<String> {
    let Some(listed) = read_floor_list(root)? else {
        bail!(
            "cannot read {COVERAGE_BASELINE_PATH}; write it first with `cargo xtask baseline --coverage <report>... --create`"
        );
    };
    let old = follow_renames(&listed, &read_renames_for_writing(root, base)?);
    let new = raise_floors(&old, reports, files)?;
    if new == listed {
        return Ok(format!(
            "nothing to raise or remove in {COVERAGE_BASELINE_PATH}"
        ));
    }
    fs::write(root.join(COVERAGE_BASELINE_PATH), new.to_text())
        .with_context(|| format!("cannot write {COVERAGE_BASELINE_PATH}"))?;
    Ok(format!(
        "{COVERAGE_BASELINE_PATH}: {} entries left, {} removed",
        new.0.len(),
        listed.0.len() - new.0.len()
    ))
}

fn read_report(root: &Path, path: &Path) -> Result<Report> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("cannot read the coverage report {}", path.display()))?;
    read_lcov(&text, &root.to_string_lossy())
        .with_context(|| format!("the coverage report {} cannot be used", path.display()))
}

/// What changed since `commit`, in the form `judge_changes` reads. The folder is compared,
/// because that is what the report measured.
fn read_diff(root: &Path, commit: &str) -> Result<String> {
    check_revision(commit)?;
    let arguments = [
        "-c",
        "core.quotepath=false",
        "diff",
        "--unified=0",
        "-M",
        "--no-ext-diff",
        "--no-textconv",
        "--text",
        "--no-color",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        commit,
        "--",
    ];
    let printed = run_git(root, &arguments)?;
    String::from_utf8(printed).context("git printed a path that is not UTF-8")
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::PathBuf;

    use super::*;
    use crate::baseline::COVERAGE_BASELINE_PATH;
    use crate::test_coverage::{PATH, source_with_statements};
    use crate::test_repository::TestRepository;

    const REPORT: &str = "target/coverage.lcov";

    fn repository(statements: usize) -> (TestRepository, String) {
        let repository = TestRepository::new();
        repository.track(PATH, &source_with_statements(statements));
        let base = repository.commit_all("base");
        (repository, base)
    }

    /// An `lcov` report where the lines from 2 on ran `covered` times in a row, then not.
    fn write_report(repository: &TestRepository, name: &str, covered: usize, missed: usize) {
        let lines: String = (0..covered + missed)
            .map(|index| format!("DA:{},{}\n", index + 2, u64::from(index < covered)))
            .collect();
        let root = repository.root().display();
        repository.write(name, &format!("SF:{root}/{PATH}\n{lines}end_of_record\n"));
    }

    fn report_path(repository: &TestRepository, name: &str) -> PathBuf {
        repository.root().join(name)
    }

    fn coverage(repository: &TestRepository, base: &str) -> Result<Vec<String>> {
        run_coverage(
            repository.root(),
            &report_path(repository, REPORT),
            Some(base),
        )
    }

    fn list(repository: &TestRepository) -> String {
        fs::read_to_string(repository.root().join(COVERAGE_BASELINE_PATH)).unwrap()
    }

    #[test]
    fn passes_a_covered_file_when_there_is_no_list_of_floors() {
        let (repository, base) = repository(10);
        write_report(&repository, REPORT, 10, 0);
        assert!(coverage(&repository, &base).unwrap().is_empty());
    }

    #[test]
    fn judges_every_file_against_ninety_percent_when_there_is_no_list() {
        let (repository, base) = repository(10);
        write_report(&repository, REPORT, 5, 5);
        let problems = coverage(&repository, &base).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains(PATH), "{problems:?}");
    }

    #[test]
    fn holds_a_file_to_the_floor_of_the_list() {
        let (repository, base) = repository(10);
        write_report(&repository, REPORT, 5, 5);
        repository.write(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t50\n"));
        assert!(coverage(&repository, &base).unwrap().is_empty());
        repository.write(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t60\n"));
        assert_eq!(coverage(&repository, &base).unwrap().len(), 1);
    }

    #[test]
    fn judges_the_lines_that_changed_since_the_base() {
        let (repository, base) = repository(10);
        repository.write(PATH, &source_with_statements(20));
        write_report(&repository, REPORT, 10, 10);
        repository.write(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t50\n"));
        let problems = coverage(&repository, &base).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("changed lines"), "{problems:?}");
        assert!(problems[0].contains(&format!("{PATH}:12")), "{problems:?}");
    }

    #[test]
    fn sees_the_changed_lines_of_a_file_that_gitattributes_hides_from_diffs() {
        let repository = TestRepository::new();
        repository.track(".gitattributes", "*.rs -diff\n");
        repository.track(PATH, &source_with_statements(10));
        let base = repository.commit_all("base");
        repository.write(PATH, &source_with_statements(20));
        write_report(&repository, REPORT, 10, 10);
        repository.write(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t50\n"));
        let problems = coverage(&repository, &base).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("changed lines"), "{problems:?}");
    }

    #[test]
    fn refuses_a_report_that_is_missing_empty_or_not_a_report() {
        let (repository, base) = repository(10);
        let error = coverage(&repository, &base).unwrap_err();
        assert!(format!("{error:#}").contains(REPORT), "{error:#}");
        repository.write(REPORT, "");
        assert!(coverage(&repository, &base).is_err());
        repository.write(REPORT, "not a report\n");
        assert!(coverage(&repository, &base).is_err());
    }

    #[test]
    fn refuses_a_list_of_floors_that_cannot_be_read() {
        let (repository, base) = repository(10);
        write_report(&repository, REPORT, 10, 0);
        repository.write(COVERAGE_BASELINE_PATH, "coverage\tbroken\n");
        let error = coverage(&repository, &base).unwrap_err();
        assert!(
            format!("{error:#}").contains(COVERAGE_BASELINE_PATH),
            "{error:#}"
        );
    }

    #[test]
    fn refuses_a_base_that_does_not_exist() {
        let (repository, _) = repository(10);
        write_report(&repository, REPORT, 10, 0);
        assert!(coverage(&repository, "no-such-commit").is_err());
    }

    /// A report that holds only `path`, with every line of its ten statements run.
    fn write_report_only_for(repository: &TestRepository, path: &str, name: &str) {
        let lines: String = (2..12).map(|line| format!("DA:{line},1\n")).collect();
        let root = repository.root().display();
        repository.write(name, &format!("SF:{root}/{path}\n{lines}end_of_record\n"));
    }

    const OTHER: &str = "crates/b/src/lib.rs";

    /// PATH and OTHER, both with ten statements, and the list of floors of the base.
    fn repository_with_invisible_file(base_list: Option<&str>) -> (TestRepository, String) {
        let repository = TestRepository::new();
        repository.track(PATH, &source_with_statements(10));
        repository.track(OTHER, &source_with_statements(10));
        if let Some(text) = base_list {
            repository.track(COVERAGE_BASELINE_PATH, text);
        }
        let base = repository.commit_all("base");
        repository.write(PATH, &source_with_statements(20));
        write_report_only_for(&repository, OTHER, REPORT);
        (repository, base)
    }

    #[test]
    fn skips_the_changed_lines_of_a_file_the_report_cannot_see_when_the_base_gives_it_floor_zero() {
        let list = format!("coverage\t{PATH}\t0\n");
        let (repository, base) = repository_with_invisible_file(Some(&list));
        let problems = coverage(&repository, &base).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn does_not_skip_a_file_that_got_floor_zero_only_in_this_change() {
        let (repository, base) = repository_with_invisible_file(Some(""));
        repository.write(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t0\n"));
        let problems = coverage(&repository, &base).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("changed lines"), "{problems:?}");
    }

    #[test]
    fn uses_the_list_of_the_folder_while_the_base_has_no_list() {
        let (repository, base) = repository_with_invisible_file(None);
        repository.write(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t0\n"));
        let problems = coverage(&repository, &base).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn still_judges_a_file_with_floor_zero_that_the_report_does_have() {
        let list = format!("coverage\t{PATH}\t0\ncoverage\t{OTHER}\t0\n");
        let (repository, base) = repository_with_invisible_file(Some(&list));
        write_report(&repository, REPORT, 5, 15);
        let problems = coverage(&repository, &base).unwrap();
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn holds_a_file_that_git_renamed_to_the_floor_of_its_old_path() {
        let repository = TestRepository::new();
        repository.track(PATH, &source_with_statements(100));
        repository.track(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t50\n"));
        let base = repository.commit_all("base");
        repository.move_file(PATH, "crates/a/src/other.rs");
        repository.write(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t50\n"));
        let root = repository.root().display();
        let lines: String = (2..102)
            .map(|line| format!("DA:{line},{}\n", u64::from(line < 62)))
            .collect();
        repository.write(
            REPORT,
            &format!("SF:{root}/crates/a/src/other.rs\n{lines}end_of_record\n"),
        );
        let problems = coverage(&repository, &base).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn writes_the_new_path_when_it_raises_the_floor_of_a_renamed_file() {
        let repository = TestRepository::new();
        repository.track(PATH, &source_with_statements(100));
        repository.track(COVERAGE_BASELINE_PATH, &format!("coverage\t{PATH}\t50\n"));
        let base = repository.commit_all("base");
        repository.move_file(PATH, "crates/a/src/other.rs");
        let root = repository.root().display();
        let lines: String = (2..102)
            .map(|line| format!("DA:{line},{}\n", u64::from(line < 82)))
            .collect();
        repository.write(
            "target/a.lcov",
            &format!("SF:{root}/crates/a/src/other.rs\n{lines}end_of_record\n"),
        );
        let reports = [report_path(&repository, "target/a.lcov")
            .display()
            .to_string()];
        run_coverage_baseline(repository.root(), &reports, false, Some(&base)).unwrap();
        assert_eq!(list(&repository), "coverage\tcrates/a/src/other.rs\t80\n");
    }

    fn create(repository: &TestRepository, names: &[&str]) -> Result<String> {
        let paths: Vec<String> = names
            .iter()
            .map(|name| report_path(repository, name).display().to_string())
            .collect();
        run_coverage_baseline(repository.root(), &paths, true, None)
    }

    fn raise(repository: &TestRepository, names: &[&str]) -> Result<String> {
        let paths: Vec<String> = names
            .iter()
            .map(|name| report_path(repository, name).display().to_string())
            .collect();
        run_coverage_baseline(repository.root(), &paths, false, None)
    }

    #[test]
    fn creates_the_list_from_the_lowest_of_the_reports() {
        let (repository, _) = repository(100);
        write_report(&repository, "target/a.lcov", 80, 20);
        write_report(&repository, "target/b.lcov", 70, 30);
        create(&repository, &["target/a.lcov", "target/b.lcov"]).unwrap();
        assert_eq!(
            list(&repository),
            format!("coverage\t{PATH}\t70\ncoverage\ttotal\t70\n")
        );
    }

    #[test]
    fn refuses_to_create_the_list_twice_and_leaves_it_alone() {
        let (repository, _) = repository(100);
        write_report(&repository, "target/a.lcov", 80, 20);
        repository.write(COVERAGE_BASELINE_PATH, "coverage\ttotal\t10\n");
        let error = create(&repository, &["target/a.lcov"]).unwrap_err();
        assert!(format!("{error:#}").contains("already exists"), "{error:#}");
        assert_eq!(list(&repository), "coverage\ttotal\t10\n");
    }

    #[test]
    fn refuses_to_create_the_list_from_a_bad_report_or_no_report() {
        let (repository, _) = repository(100);
        assert!(create(&repository, &["target/missing.lcov"]).is_err());
        assert!(create(&repository, &[]).is_err());
        assert!(!repository.root().join(COVERAGE_BASELINE_PATH).exists());
    }

    #[test]
    fn raises_the_floors_and_says_when_nothing_changes() {
        let (repository, _) = repository(100);
        write_report(&repository, "target/a.lcov", 80, 20);
        repository.write(
            COVERAGE_BASELINE_PATH,
            &format!("coverage\t{PATH}\t50\ncoverage\ttotal\t50\n"),
        );
        raise(&repository, &["target/a.lcov"]).unwrap();
        assert_eq!(
            list(&repository),
            format!("coverage\t{PATH}\t80\ncoverage\ttotal\t80\n")
        );
        let message = raise(&repository, &["target/a.lcov"]).unwrap();
        assert!(message.contains("nothing"), "{message}");
    }

    #[test]
    fn asks_for_create_when_there_is_no_list_to_raise() {
        let (repository, _) = repository(100);
        write_report(&repository, "target/a.lcov", 80, 20);
        let error = raise(&repository, &["target/a.lcov"]).unwrap_err();
        assert!(format!("{error:#}").contains("--create"), "{error:#}");
    }
}
