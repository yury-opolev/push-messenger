//! How much of each file tests run.

use std::collections::BTreeMap;

use anyhow::{Result, bail};

use crate::covered_lines::{is_measured_file, read_line_hits};
use crate::lcov::Report;
use crate::sources::RustFile;

/// The key of the sum over all product files in the list of floors.
pub const TOTAL_KEY: &str = "total";

/// Lines that ran and lines that could run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileCoverage {
    pub covered: u64,
    pub total: u64,
}

impl FileCoverage {
    /// True when at least `percent` of the lines ran. No rounding is involved.
    pub fn reaches(&self, percent: u32) -> bool {
        self.covered * 100 >= u64::from(percent) * self.total
    }

    /// The share that ran, rounded down to a whole percent.
    pub fn whole_percent(&self) -> u32 {
        u32::try_from(self.covered * 100 / self.total.max(1)).unwrap_or(u32::MAX)
    }

    /// The share that ran, rounded down to a tenth, for messages: `89.9`.
    pub fn describe(&self) -> String {
        let tenths = self.covered * 1000 / self.total.max(1);
        format!("{}.{}", tenths / 10, tenths % 10)
    }
}

/// The coverage of every product file that has lines tests could run, by path. A file
/// missing from the report counts as not run. It is an error when there is no such file.
pub fn measure_files(
    report: &Report,
    files: &[RustFile],
) -> Result<BTreeMap<String, FileCoverage>> {
    let mut measured = BTreeMap::new();
    for file in files.iter().filter(|file| is_measured_file(file)) {
        let hits = read_line_hits(file, report)?;
        if !hits.is_empty() {
            let covered = hits.values().filter(|is_covered| **is_covered).count();
            measured.insert(
                file.path.clone(),
                FileCoverage {
                    covered: covered as u64,
                    total: hits.len() as u64,
                },
            );
        }
    }
    if measured.is_empty() {
        bail!("no product file has lines that tests could run");
    }
    Ok(measured)
}

/// All lines of all the files together.
pub fn sum_files(measured: &BTreeMap<String, FileCoverage>) -> FileCoverage {
    FileCoverage {
        covered: measured.values().map(|file| file.covered).sum(),
        total: measured.values().map(|file| file.total).sum(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_coverage::{PATH, parse, report_of, source_with_statements};

    fn coverage(covered: u64, total: u64) -> FileCoverage {
        FileCoverage { covered, total }
    }

    #[test]
    fn reaches_a_share_without_rounding() {
        assert!(coverage(9, 10).reaches(90));
        assert!(!coverage(899, 1000).reaches(90));
        assert!(coverage(72, 100).reaches(72));
        assert!(!coverage(71, 100).reaches(72));
        assert!(coverage(0, 5).reaches(0));
    }

    #[test]
    fn rounds_down_to_a_whole_percent_and_to_a_tenth() {
        assert_eq!(coverage(899, 1000).whole_percent(), 89);
        assert_eq!(coverage(9, 10).whole_percent(), 90);
        assert_eq!(coverage(1, 3).whole_percent(), 33);
        assert_eq!(coverage(899, 1000).describe(), "89.9");
        assert_eq!(coverage(1, 3).describe(), "33.3");
        assert_eq!(coverage(999, 1000).describe(), "99.9");
        assert_eq!(coverage(10, 10).describe(), "100.0");
        assert_eq!(coverage(0, 7).describe(), "0.0");
    }

    #[test]
    fn measures_a_file_and_sums_the_files() {
        let files = [
            parse(PATH, &source_with_statements(3)),
            parse("crates/b/src/lib.rs", &source_with_statements(1)),
        ];
        let mut report = report_of(PATH, 2, 1);
        report.extend(report_of("crates/b/src/lib.rs", 1, 0));
        let measured = measure_files(&report, &files).unwrap();
        assert_eq!(measured[PATH], coverage(2, 3));
        assert_eq!(measured["crates/b/src/lib.rs"], coverage(1, 1));
        assert_eq!(sum_files(&measured), coverage(3, 4));
    }

    #[test]
    fn counts_a_file_missing_from_the_report_as_not_run() {
        let files = [parse(PATH, &source_with_statements(2))];
        let measured = measure_files(&report_of("crates/b/src/lib.rs", 1, 0), &files).unwrap();
        assert_eq!(measured[PATH], coverage(0, 4));
    }

    #[test]
    fn leaves_out_files_with_nothing_to_run_and_files_that_are_not_measured() {
        let mut test_file = parse("crates/a/tests/it.rs", &source_with_statements(2));
        test_file.is_test = true;
        let files = [
            parse(PATH, &source_with_statements(1)),
            parse("crates/a/src/types.rs", "pub struct A;\n"),
            test_file,
        ];
        let measured = measure_files(&report_of(PATH, 1, 0), &files).unwrap();
        assert_eq!(measured.keys().collect::<Vec<_>>(), [PATH]);
    }

    #[test]
    fn refuses_when_there_is_no_file_to_measure() {
        let files = [parse("crates/a/src/types.rs", "pub struct A;\n")];
        let error = measure_files(&report_of(PATH, 1, 0), &files).unwrap_err();
        assert!(
            format!("{error:#}").contains("no product file"),
            "{error:#}"
        );
        assert!(measure_files(&report_of(PATH, 1, 0), &[]).is_err());
    }
}
