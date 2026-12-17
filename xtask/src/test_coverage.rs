//! Sources and reports for the tests of the coverage check.

use crate::lcov::Report;
use crate::sources::RustFile;

pub const PATH: &str = "crates/a/src/lib.rs";

/// `fn run() {`, then `count` statements on the lines 2 to `count + 1`, then `}`.
pub fn source_with_statements(count: usize) -> String {
    format!("fn run() {{\n{}}}\n", "    step();\n".repeat(count))
}

pub fn parse(path: &str, text: &str) -> RustFile {
    RustFile::parse(path, text).unwrap()
}

/// A report for `path` that counts the lines from 2 on: `covered` lines ran once, the
/// `missed` lines after them did not run.
pub fn report_of(path: &str, covered: usize, missed: usize) -> Report {
    let lines = (0..covered + missed)
        .map(|index| (index + 2, u64::from(index < covered)))
        .collect();
    Report::from([(path.to_string(), lines)])
}
