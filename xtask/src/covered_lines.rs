//! Which lines of a file tests are expected to run, and whether they did.

use std::collections::BTreeMap;

use anyhow::Result;

use crate::code_lines::read_code_lines;
use crate::function_bodies::has_function_body;
use crate::lcov::Report;
use crate::sources::RustFile;

/// The tray application has its own workspace and no Rust tests.
const TRAY_FOLDER: &str = "apps/push-agent-tray/";

/// Coverage leaves out test code, `build.rs` files and the tray application, which is its
/// own workspace.
pub fn is_measured_file(file: &RustFile) -> bool {
    let is_build_script = file.path.rsplit('/').next() == Some("build.rs");
    !file.is_test && !is_build_script && !file.path.starts_with(TRAY_FOLDER)
}

/// Each product line that tests could run and whether it ran. A line that is not in the
/// report is not measurable, unless the whole file is missing from the report: then every
/// product line of a file with a function body counts as not run.
pub fn read_line_hits(file: &RustFile, report: &Report) -> Result<BTreeMap<usize, bool>> {
    let product = read_code_lines(file)?.product;
    let Some(hits) = report.get(&file.path) else {
        let has_body = has_function_body(&file.syntax, &product);
        return Ok(product
            .into_iter()
            .filter(|_| has_body)
            .map(|line| (line, false))
            .collect());
    };
    Ok(product
        .into_iter()
        .filter_map(|line| hits.get(&line).map(|count| (line, *count > 0)))
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lcov::Report;
    use crate::test_coverage::{PATH, parse, report_of, source_with_statements};

    fn hits(file: &RustFile, report: &Report) -> Vec<(usize, bool)> {
        read_line_hits(file, report).unwrap().into_iter().collect()
    }

    #[test]
    fn measures_product_files_only() {
        assert!(is_measured_file(&parse(PATH, "fn run() {}\n")));
        let mut test_file = parse("crates/a/tests/it.rs", "fn run() {}\n");
        test_file.is_test = true;
        assert!(!is_measured_file(&test_file));
        for path in [
            "apps/push-agent-tray/src/main.rs",
            "crates/a/build.rs",
            "build.rs",
        ] {
            assert!(!is_measured_file(&parse(path, "fn run() {}\n")), "{path}");
        }
        assert!(is_measured_file(&parse(
            "crates/a/src/rebuild.rs",
            "fn run() {}\n"
        )));
    }

    #[test]
    fn keeps_the_lines_of_the_report_that_are_product_code() {
        let file = parse(PATH, &source_with_statements(3));
        let report = report_of(PATH, 2, 1);
        assert_eq!(hits(&file, &report), [(2, true), (3, true), (4, false)]);
    }

    #[test]
    fn leaves_out_lines_of_an_inline_test_module() {
        let source = "fn run() {\n    step();\n}\n#[cfg(test)]\nmod tests {\n    fn helper() {\n        step();\n    }\n}\n";
        let file = parse(PATH, source);
        let report = Report::from([(
            PATH.to_string(),
            [(2, 1), (6, 0), (7, 0)].into_iter().collect(),
        )]);
        assert_eq!(hits(&file, &report), [(2, true)]);
    }

    #[test]
    fn counts_every_product_line_of_a_file_missing_from_the_report() {
        let file = parse(PATH, &source_with_statements(2));
        let other = report_of("crates/b/src/lib.rs", 1, 0);
        assert_eq!(
            hits(&file, &other),
            [(1, false), (2, false), (3, false), (4, false)]
        );
    }

    #[test]
    fn counts_nothing_for_a_missing_file_without_a_function_body() {
        let file = parse(PATH, "pub struct A;\nmod b;\n");
        assert!(hits(&file, &report_of("crates/b/src/lib.rs", 1, 0)).is_empty());
    }
}
