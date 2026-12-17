//! Judging a coverage report: every file, and the lines of a change.

use anyhow::{Context, Result};

use crate::baseline::{Baseline, COVERAGE_BASELINE_PATH};
use crate::coverage_floors::read_floors;
use crate::covered_lines::{is_measured_file, read_line_hits};
use crate::diff_lines::read_changed_lines;
use crate::file_coverage::{FileCoverage, TOTAL_KEY, measure_files, sum_files};
use crate::lcov::Report;
use crate::limits::{CHANGED_LINES_PERCENT, COVERAGE_ENTRY_OUT_OF_DATE_PERCENT, Measure, Scope};
use crate::sources::RustFile;

/// How many uncovered lines a message names before it says "and n more".
const LINES_NAMED: usize = 20;

const REMOVE_ADVICE: &str =
    "Remove the entry: run \"cargo xtask baseline --coverage <report>...\".";

/// What is wrong with the coverage of the product files, as text. A file needs 90 % of its
/// lines run, or the floor listed for it in `floors`. A listed file may not fall below its
/// floor, and its entry is out of date once the file reaches 92 %. The key `total` is judged
/// only when it is listed. A file missing from the report counts as 0 %.
pub fn judge_files(report: &Report, files: &[RustFile], floors: &Baseline) -> Result<Vec<String>> {
    let floors = read_floors(floors)?;
    let measured = measure_files(report, files)?;
    let mut problems = Vec::new();
    for (path, coverage) in &measured {
        let floor = floors.get(path.as_str()).copied();
        let missing = if report.contains_key(path) {
            ""
        } else {
            " The file is missing from the coverage report."
        };
        problems.extend(judge_one(path, coverage, floor, missing));
    }
    if let Some(floor) = floors.get(TOTAL_KEY) {
        problems.extend(judge_one(
            TOTAL_KEY,
            &sum_files(&measured),
            Some(*floor),
            "",
        ));
    }
    for (key, floor) in &floors {
        if *key != TOTAL_KEY && !measured.contains_key(*key) {
            problems.push(format!(
                "{COVERAGE_BASELINE_PATH}  {key}  coverage {floor} is listed, but the file has no lines that tests could run any more. {REMOVE_ADVICE}"
            ));
        }
    }
    Ok(problems)
}

fn judge_one(key: &str, coverage: &FileCoverage, floor: Option<u32>, note: &str) -> Option<String> {
    let limit = Measure::Coverage.limit(Scope::Product).unwrap_or_default();
    let shown = coverage.describe();
    match floor {
        None if coverage.reaches(limit) => None,
        None => Some(format!(
            "{key}  coverage {shown} % of the lines ran; the limit is {limit} %, and the file is not on the list of floors. Write tests for it.{note}"
        )),
        Some(floor) if coverage.reaches(COVERAGE_ENTRY_OUT_OF_DATE_PERCENT) => Some(format!(
            "{COVERAGE_BASELINE_PATH}  {key}  coverage {floor} is out of date: {shown} % of the lines run now. {REMOVE_ADVICE}"
        )),
        Some(floor) if !coverage.reaches(floor) => Some(format!(
            "{key}  coverage {shown} % of the lines ran; the list of floors says {floor} %. Write tests for it.{note}"
        )),
        Some(_) => None,
    }
}

/// What is wrong with the coverage of the lines that `diff` (the text of
/// `git diff --unified=0 -M`) added or changed: at least 90 % of the product lines that
/// tests could run must have run.
pub fn judge_changes(report: &Report, files: &[RustFile], diff: &str) -> Vec<String> {
    match find_changes_not_run(report, files, diff) {
        Ok(problems) => problems,
        Err(error) => vec![format!("changed lines  {error:#}")],
    }
}

fn find_changes_not_run(report: &Report, files: &[RustFile], diff: &str) -> Result<Vec<String>> {
    let changed = read_changed_lines(diff).context("cannot read the changes")?;
    let mut measurable: Vec<(String, bool)> = Vec::new();
    for file in files.iter().filter(|file| is_measured_file(file)) {
        let Some(lines) = changed.get(&file.path) else {
            continue;
        };
        let hits = read_line_hits(file, report)?;
        measurable.extend(lines.iter().filter_map(|line| {
            let has_run = *hits.get(line)?;
            Some((format!("{}:{line}", file.path), has_run))
        }));
    }
    let not_run: Vec<String> = measurable
        .iter()
        .filter(|(_, has_run)| !has_run)
        .map(|(place, _)| place.clone())
        .collect();
    let coverage = FileCoverage {
        covered: (measurable.len() - not_run.len()) as u64,
        total: measurable.len() as u64,
    };
    if coverage.reaches(CHANGED_LINES_PERCENT) {
        return Ok(Vec::new());
    }
    Ok(vec![format!(
        "changed lines  {} % of the {} changed lines that tests can run ran; at least {CHANGED_LINES_PERCENT} % must. Not run: {}. Write tests for them.",
        coverage.describe(),
        measurable.len(),
        name_lines(&not_run)
    )])
}

fn name_lines(lines: &[String]) -> String {
    let named = lines[..lines.len().min(LINES_NAMED)].join(", ");
    match lines.len().checked_sub(LINES_NAMED) {
        Some(rest) if rest > 0 => format!("{named} and {rest} more"),
        _ => named,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcov::Report;
    use crate::test_coverage::{PATH, parse, report_of, source_with_statements};

    fn floors(text: &str) -> Baseline {
        Baseline::parse(text).unwrap()
    }

    fn judge(report: &Report, files: &[RustFile], floors_text: &str) -> Vec<String> {
        judge_files(report, files, &floors(floors_text)).unwrap()
    }

    /// One file with `statements` statement lines, `covered` of them run.
    fn one_file(statements: usize, covered: usize, floors_text: &str) -> Vec<String> {
        let files = [parse(PATH, &source_with_statements(statements))];
        let report = report_of(PATH, covered, statements - covered);
        judge(&report, &files, floors_text)
    }

    #[test]
    fn passes_a_file_at_ninety_percent_and_fails_below_it() {
        assert!(one_file(10, 9, "").is_empty());
        let problems = one_file(1000, 899, "");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains(PATH), "{problems:?}");
        assert!(problems[0].contains("89.9"), "{problems:?}");
        assert!(problems[0].contains("90"), "{problems:?}");
    }

    #[test]
    fn does_not_count_the_lines_of_an_inline_test_module() {
        let source = "fn run() {\n    step();\n}\n#[cfg(test)]\nmod tests {\n    fn helper() {\n        step();\n    }\n}\n";
        let files = [parse(PATH, source)];
        let report = Report::from([(
            PATH.to_string(),
            [(2, 1), (6, 0), (7, 0)].into_iter().collect(),
        )]);
        assert!(judge(&report, &files, "").is_empty());
    }

    #[test]
    fn holds_a_listed_file_to_its_floor() {
        let listed = "coverage\tcrates/a/src/lib.rs\t72\n";
        assert!(one_file(100, 72, listed).is_empty());
        let problems = one_file(100, 71, listed);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("71.0") && problems[0].contains("72"),
            "{problems:?}"
        );
    }

    #[test]
    fn calls_an_entry_out_of_date_only_at_ninety_two_percent() {
        let listed = "coverage\tcrates/a/src/lib.rs\t72\n";
        assert!(
            one_file(100, 91, listed).is_empty(),
            "near 90 does not flip"
        );
        assert!(one_file(100, 90, listed).is_empty());
        let problems = one_file(100, 92, listed);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("cargo xtask baseline --coverage"),
            "{problems:?}"
        );
    }

    #[test]
    fn counts_a_file_with_a_function_that_is_missing_from_the_report_as_zero() {
        let files = [
            parse(PATH, &source_with_statements(2)),
            parse("crates/b/src/lib.rs", &source_with_statements(1)),
        ];
        let report = report_of("crates/b/src/lib.rs", 1, 0);
        let problems = judge(&report, &files, "");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains(PATH) && problems[0].contains("0.0"),
            "{problems:?}"
        );
        assert!(problems[0].contains("missing"), "{problems:?}");
        assert!(judge(&report, &files, "coverage\tcrates/a/src/lib.rs\t0\n").is_empty());
    }

    #[test]
    fn does_not_judge_a_file_of_types_or_a_file_that_is_not_measured() {
        let mut test_file = parse("crates/a/tests/it.rs", &source_with_statements(2));
        test_file.is_test = true;
        let files = [
            parse("crates/b/src/lib.rs", &source_with_statements(1)),
            parse("crates/a/src/types.rs", "pub struct A;\nmod b;\n"),
            parse("crates/a/build.rs", &source_with_statements(2)),
            parse(
                "apps/push-agent-tray/src/lib.rs",
                &source_with_statements(2),
            ),
            test_file,
        ];
        assert!(judge(&report_of("crates/b/src/lib.rs", 1, 0), &files, "").is_empty());
    }

    #[test]
    fn judges_the_total_only_when_it_is_listed() {
        let files = [
            parse(PATH, &source_with_statements(100)),
            parse("crates/b/src/lib.rs", &source_with_statements(100)),
        ];
        let mut report = report_of(PATH, 50, 50);
        report.extend(report_of("crates/b/src/lib.rs", 60, 40));
        let per_file = "coverage\tcrates/a/src/lib.rs\t50\ncoverage\tcrates/b/src/lib.rs\t60\n";
        assert!(
            judge(&report, &files, per_file).is_empty(),
            "no total entry"
        );
        let total_55 = format!("{per_file}coverage\ttotal\t55\n");
        assert!(judge(&report, &files, &total_55).is_empty());
        let total_56 = format!("{per_file}coverage\ttotal\t56\n");
        let problems = judge(&report, &files, &total_56);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("total") && problems[0].contains("55.0"),
            "{problems:?}"
        );
    }

    #[test]
    fn reports_an_entry_for_a_file_that_is_not_measured_any_more() {
        let files = [parse(PATH, &source_with_statements(10))];
        let report = report_of(PATH, 10, 0);
        let problems = judge(&report, &files, "coverage\tcrates/gone/src/lib.rs\t50\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(
            problems[0].contains("crates/gone/src/lib.rs"),
            "{problems:?}"
        );
        assert!(
            problems[0].contains("cargo xtask baseline --coverage"),
            "{problems:?}"
        );
    }

    #[test]
    fn refuses_a_list_that_is_not_a_list_of_floors() {
        let files = [parse(PATH, &source_with_statements(10))];
        let report = report_of(PATH, 10, 0);
        for text in [
            "cyclomatic\tcrates/a run\t12\n",
            "coverage\tcrates/a/src/lib.rs\t50,40\n",
        ] {
            assert!(
                judge_files(&report, &files, &floors(text)).is_err(),
                "{text}"
            );
        }
    }

    #[test]
    fn refuses_when_there_is_no_product_file() {
        let report = report_of(PATH, 1, 0);
        assert!(judge_files(&report, &[], &floors("")).is_err());
    }

    fn added(path: &str, first: usize, count: usize) -> String {
        format!(
            "diff --git a/{path} b/{path}\n--- a/{path}\n+++ b/{path}\n@@ -0,0 +{first},{count} @@\n{}",
            "+    step();\n".repeat(count)
        )
    }

    fn change(statements: usize, covered: usize, diff: &str) -> Vec<String> {
        let files = [parse(PATH, &source_with_statements(statements))];
        judge_changes(
            &report_of(PATH, covered, statements - covered),
            &files,
            diff,
        )
    }

    #[test]
    fn passes_changes_with_nine_of_ten_lines_covered() {
        assert!(change(10, 9, &added(PATH, 2, 10)).is_empty());
    }

    #[test]
    fn lists_the_uncovered_lines_when_only_eight_of_ten_are_covered() {
        let problems = change(10, 8, &added(PATH, 2, 10));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("80.0"), "{problems:?}");
        assert!(problems[0].contains(&format!("{PATH}:10")), "{problems:?}");
        assert!(problems[0].contains(&format!("{PATH}:11")), "{problems:?}");
        assert!(!problems[0].contains(&format!("{PATH}:9")), "{problems:?}");
    }

    #[test]
    fn counts_comments_test_code_and_renames_for_nothing() {
        let source = "// a comment\nfn run() {\n    step();\n}\n#[cfg(test)]\nmod tests {\n    fn helper() {\n        step();\n    }\n}\n";
        let report = Report::from([(PATH.to_string(), [(3, 0), (8, 0)].into_iter().collect())]);
        let files = [parse(PATH, source)];
        let comment_and_tests = format!("{}{}", added(PATH, 1, 1), added(PATH, 8, 1));
        assert!(judge_changes(&report, &files, &comment_and_tests).is_empty());
        let mut test_file = parse("crates/a/tests/it.rs", &source_with_statements(2));
        test_file.is_test = true;
        let report = report_of("crates/a/tests/it.rs", 0, 2);
        let in_test_file = added("crates/a/tests/it.rs", 2, 2);
        assert!(judge_changes(&report, &[test_file], &in_test_file).is_empty());
        let renamed = "diff --git a/old.rs b/crates/a/src/lib.rs\nsimilarity index 100%\nrename from old.rs\nrename to crates/a/src/lib.rs\n";
        assert!(change(10, 0, renamed).is_empty());
    }

    #[test]
    fn counts_nothing_when_no_line_changed_or_the_file_is_not_ours() {
        assert!(change(10, 0, "").is_empty());
        assert!(change(10, 0, &added("docs/readme.md", 1, 5)).is_empty());
        assert!(change(10, 0, &added("crates/z/src/lib.rs", 1, 5)).is_empty());
    }

    #[test]
    fn counts_a_changed_file_that_is_missing_from_the_report_as_not_run() {
        let files = [parse(PATH, &source_with_statements(3))];
        let problems = judge_changes(
            &report_of("crates/b/src/lib.rs", 1, 0),
            &files,
            &added(PATH, 2, 3),
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains(&format!("{PATH}:2")), "{problems:?}");
    }

    #[test]
    fn shortens_a_long_list_of_uncovered_lines() {
        let problems = change(50, 0, &added(PATH, 2, 50));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("and 30 more"), "{problems:?}");
    }

    #[test]
    fn turns_a_diff_that_cannot_be_read_into_a_problem() {
        let problems = change(10, 10, "diff --git a/x b/x\n--- a/x\n+++ \"b/x\"\n");
        assert_eq!(problems.len(), 1, "{problems:?}");
    }
}
