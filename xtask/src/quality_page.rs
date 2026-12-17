//! The tables of `docs/quality.md` must hold exactly the numbers of `limits.rs`.

use std::path::Path;

use anyhow::{Context, Result};

use crate::limits::{
    CHANGED_LINES_PERCENT, COVERAGE_ALLOWANCE_LINES, COVERAGE_ALLOWANCE_PERCENT, Measure, Scope,
};

/// Where the page lives, from the root of the repository.
pub const PAGE_PATH: &str = "docs/quality.md";

const CHANGED_LINES_NAME: &str = "changed-lines";
const ALLOWANCE_PERCENT_NAME: &str = "coverage-allowance-percent";
const ALLOWANCE_LINES_NAME: &str = "coverage-allowance-lines";
const NO_LIMIT: &str = "none";
const FIRST_HEADING: &str = "Measure";

/// One row of a table: a measure and its numbers as the page writes them.
struct Row {
    name: String,
    product: String,
    test: String,
}

/// The table of limits as the page must show it.
pub fn render_limit_table() -> String {
    let mut table = format!("| {FIRST_HEADING} | Product code | Test code |\n|---|---|---|\n");
    for row in expected_rows() {
        table.push_str(&format!(
            "| `{}` | {} | {} |\n",
            row.name, row.product, row.test
        ));
    }
    table
}

/// What is wrong with the tables of `page`; none means they match `limits.rs`.
pub fn find_page_problems(page: &str) -> Vec<String> {
    compare_rows(&expected_rows(), &read_rows(page))
}

/// Reads the page of the repository at `root` and returns what is wrong with it. A page that
/// cannot be read is an error, not a pass.
pub fn read_page_problems(root: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(root.join(PAGE_PATH))
        .with_context(|| format!("cannot read {PAGE_PATH}; it shows the limits of limits.rs"))?;
    Ok(find_page_problems(&text))
}

fn expected_rows() -> Vec<Row> {
    let mut rows: Vec<Row> = Measure::ALL
        .iter()
        .map(|measure| Row {
            name: measure.name().to_string(),
            product: show_limit(measure.limit(Scope::Product)),
            test: show_limit(measure.limit(Scope::Test)),
        })
        .collect();
    for (name, number) in [
        (ALLOWANCE_PERCENT_NAME, COVERAGE_ALLOWANCE_PERCENT),
        (ALLOWANCE_LINES_NAME, COVERAGE_ALLOWANCE_LINES),
        (CHANGED_LINES_NAME, CHANGED_LINES_PERCENT),
    ] {
        rows.push(Row {
            name: name.to_string(),
            product: number.to_string(),
            test: NO_LIMIT.to_string(),
        });
    }
    rows
}

fn show_limit(limit: Option<u32>) -> String {
    limit.map_or_else(|| NO_LIMIT.to_string(), |number| number.to_string())
}

/// The rows of every table whose first heading is `Measure`.
fn read_rows(page: &str) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut is_inside_table = false;
    for line in page.lines() {
        let Some(cells) = split_cells(line) else {
            is_inside_table = false;
            continue;
        };
        if cells[0] == FIRST_HEADING {
            is_inside_table = true;
        } else if is_inside_table && !is_separator(&cells) {
            rows.push(row_from(&cells));
        }
    }
    rows
}

/// The cells of a table line, or `None` when the line is not part of a table.
fn split_cells(line: &str) -> Option<Vec<String>> {
    let trimmed = line.trim();
    let inner = trimmed.strip_prefix('|')?;
    let inner = inner.strip_suffix('|').unwrap_or(inner);
    Some(
        inner
            .split('|')
            .map(|cell| cell.trim().to_string())
            .collect(),
    )
}

fn is_separator(cells: &[String]) -> bool {
    cells
        .iter()
        .all(|cell| cell.chars().all(|letter| matches!(letter, '-' | ':' | ' ')))
}

fn row_from(cells: &[String]) -> Row {
    let cell = |index: usize| cells.get(index).cloned().unwrap_or_default();
    Row {
        name: cell(0).trim_matches('`').to_string(),
        product: cell(1),
        test: cell(2),
    }
}

fn compare_rows(expected: &[Row], found: &[Row]) -> Vec<String> {
    let mut problems = Vec::new();
    for row in expected {
        let matches: Vec<&Row> = found.iter().filter(|item| item.name == row.name).collect();
        match matches.as_slice() {
            [] => problems.push(format!(
                "{PAGE_PATH}: `{}` is missing from the tables. Add a row for it.",
                row.name
            )),
            [only] => problems.extend(compare_numbers(row, only)),
            _ => problems.push(format!(
                "{PAGE_PATH}: `{}` is listed twice. Keep one row.",
                row.name
            )),
        }
    }
    for row in found {
        if !expected.iter().any(|item| item.name == row.name) {
            problems.push(format!(
                "{PAGE_PATH}: `{}` is in the tables but has no limit in limits.rs. Remove the row.",
                row.name
            ));
        }
    }
    problems
}

fn compare_numbers(expected: &Row, found: &Row) -> Vec<String> {
    let mut problems = Vec::new();
    for (scope, wanted, written) in [
        ("product code", &expected.product, &found.product),
        ("test code", &expected.test, &found.test),
    ] {
        if wanted != written {
            problems.push(format!(
                "{PAGE_PATH}: `{}` shows \"{written}\" for {scope}, but limits.rs says \"{wanted}\". Make the page match.",
                expected.name
            ));
        }
    }
    problems
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "\
| Measure | Product code | Test code |
|---|---|---|
| `cyclomatic` | 10 | 10 |
| `cognitive` | 10 | 10 |
| `function-lines` | 60 | none |
| `statements` | 40 | none |
| `parameters` | 5 | 5 |
| `depth` | 3 | 3 |
| `closures` | 3 | 5 |
| `file-lines` | 500 | 1000 |
| `duplicates` | 3 | none |
| `doc-sentence` | 30 | none |
| `doc-average` | 18 | none |
| `doc-word` | 0 | none |
| `silenced` | 0 | 0 |
| `coverage` | 90 | none |
| `coverage-allowance-percent` | 5 | none |
| `coverage-allowance-lines` | 10 | none |
| `changed-lines` | 90 | none |
";

    fn page(table: &str) -> String {
        format!("# Quality\n\nSome words.\n\n{table}\nMore words.\n")
    }

    fn change(from: &str, to: &str) -> String {
        assert!(TABLE.contains(from), "{from}");
        page(&TABLE.replace(from, to))
    }

    #[test]
    fn accepts_the_agreed_table() {
        assert_eq!(find_page_problems(&page(TABLE)), Vec::<String>::new());
    }

    #[test]
    fn renders_the_agreed_table() {
        assert_eq!(render_limit_table(), TABLE);
    }

    #[test]
    fn accepts_extra_columns() {
        let wide = TABLE
            .replace("| Test code |", "| Test code | Unit |")
            .replace("|---|---|---|", "|---|---|---|---|")
            .replace(" none |\n", " none | words |\n");
        assert_eq!(find_page_problems(&page(&wide)), Vec::<String>::new());
    }

    #[test]
    fn reports_a_changed_number() {
        let found = find_page_problems(&change(
            "| `cyclomatic` | 10 | 10 |",
            "| `cyclomatic` | 11 | 10 |",
        ));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("cyclomatic"), "{found:?}");
        assert!(
            found[0].contains("11") && found[0].contains("10"),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_changed_number_for_test_code() {
        let found = find_page_problems(&change(
            "| `closures` | 3 | 5 |",
            "| `closures` | 3 | none |",
        ));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("closures"), "{found:?}");
    }

    #[test]
    fn reports_the_changed_lines_number() {
        let found = find_page_problems(&change(
            "| `changed-lines` | 90 | none |",
            "| `changed-lines` | 80 | none |",
        ));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("changed-lines"), "{found:?}");
    }

    #[test]
    fn reports_a_missing_row() {
        let found = find_page_problems(&change("| `depth` | 3 | 3 |\n", ""));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("depth") && found[0].contains("missing"),
            "{found:?}"
        );
    }

    #[test]
    fn reports_an_extra_row() {
        let found = find_page_problems(&change(
            "| `coverage` | 90 | none |\n",
            "| `coverage` | 90 | none |\n| `branches` | 85 | none |\n",
        ));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("branches"), "{found:?}");
    }

    #[test]
    fn reports_a_row_that_is_listed_twice() {
        let found = find_page_problems(&change(
            "| `depth` | 3 | 3 |\n",
            "| `depth` | 3 | 3 |\n| `depth` | 3 | 3 |\n",
        ));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(
            found[0].contains("depth") && found[0].contains("twice"),
            "{found:?}"
        );
    }

    #[test]
    fn reports_a_row_that_is_too_short() {
        let found = find_page_problems(&change("| `depth` | 3 | 3 |", "| `depth` | 3 |"));
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].contains("depth"), "{found:?}");
    }

    #[test]
    fn reports_every_row_of_a_page_without_a_table() {
        let found = find_page_problems("# Quality\n\nNo table here.\n");
        assert_eq!(found.len(), 17, "{found:?}");
    }

    #[test]
    fn ignores_other_tables_and_words() {
        let other = "\n| Name | Value |\n|---|---|\n| `cyclomatic` | 99 |\n\nA `depth` of 7.\n";
        assert_eq!(
            find_page_problems(&page(&format!("{TABLE}{other}"))),
            Vec::<String>::new()
        );
    }

    #[test]
    fn reads_a_page_with_crlf() {
        let windows = page(TABLE).replace('\n', "\r\n");
        assert_eq!(find_page_problems(&windows), Vec::<String>::new());
    }

    #[test]
    fn reads_the_page_of_a_repository() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(PAGE_PATH);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, page(TABLE)).unwrap();
        assert!(read_page_problems(folder.path()).unwrap().is_empty());
        std::fs::write(&path, change("| `depth` | 3 | 3 |", "| `depth` | 4 | 3 |")).unwrap();
        assert_eq!(read_page_problems(folder.path()).unwrap().len(), 1);
    }

    #[test]
    fn refuses_a_repository_without_the_page() {
        let folder = tempfile::tempdir().unwrap();
        let message = format!("{:#}", read_page_problems(folder.path()).unwrap_err());
        assert!(message.contains("docs/quality.md"), "{message}");
    }
}
