//! The list of floors: the lowest share of lines that tests must run in a file.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::baseline::{Baseline, COVERAGE_BASELINE_PATH};
use crate::file_coverage::{TOTAL_KEY, measure_files, sum_files};
use crate::lcov::Report;
use crate::limits::{COVERAGE_ENTRY_OUT_OF_DATE_PERCENT, Measure, Scope};
use crate::sources::RustFile;

/// The floor of every key of `list`. The list holds only coverage, one number for each key.
pub fn read_floors(list: &Baseline) -> Result<BTreeMap<&str, u32>> {
    let mut floors = BTreeMap::new();
    for ((measure, key), values) in &list.0 {
        if measure != Measure::Coverage.name() {
            bail!("{COVERAGE_BASELINE_PATH} lists `{measure} {key}`, but it holds only coverage");
        }
        let [floor] = values[..] else {
            bail!("{COVERAGE_BASELINE_PATH}: coverage {key} needs exactly one number");
        };
        floors.insert(key.as_str(), floor);
    }
    Ok(floors)
}

/// The list of floors in the repository at `root`, or `None` when the file does not exist
/// yet. A list that cannot be read is an error.
pub fn read_floor_list(root: &Path) -> Result<Option<Baseline>> {
    let text = match fs::read_to_string(root.join(COVERAGE_BASELINE_PATH)) {
        Ok(text) => text,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(error).with_context(|| format!("cannot read {COVERAGE_BASELINE_PATH}"));
        }
    };
    let list = Baseline::parse(&text)
        .with_context(|| format!("{COVERAGE_BASELINE_PATH} cannot be read"))?;
    read_floors(&list).with_context(|| format!("{COVERAGE_BASELINE_PATH} cannot be used"))?;
    Ok(Some(list))
}

/// The first list of floors. Each file below 90 % gets its lowest share over the reports,
/// rounded down to a whole percent, and so does the key `total` while it is below 92 %.
pub fn create_floors(reports: &[Report], files: &[RustFile]) -> Result<Baseline> {
    let limit = Measure::Coverage.limit(Scope::Product).unwrap_or_default();
    let entries = find_lowest_percents(reports, files)?
        .into_iter()
        .filter(|(key, percent)| {
            let top = if key == TOTAL_KEY {
                COVERAGE_ENTRY_OUT_OF_DATE_PERCENT
            } else {
                limit
            };
            *percent < top
        })
        .map(|(key, percent)| ((Measure::Coverage.name().to_string(), key), vec![percent]))
        .collect();
    Ok(Baseline(entries))
}

/// `list` with every floor raised to the lowest share over the reports, and every entry
/// removed that is out of date or has no file any more. It never adds an entry and never
/// lowers a floor.
pub fn raise_floors(list: &Baseline, reports: &[Report], files: &[RustFile]) -> Result<Baseline> {
    let floors = read_floors(list)?;
    let lowest = find_lowest_percents(reports, files)?;
    let mut entries = BTreeMap::new();
    for (key, floor) in floors {
        let Some(percent) = lowest.get(key) else {
            continue;
        };
        if *percent < COVERAGE_ENTRY_OUT_OF_DATE_PERCENT {
            let entry = (Measure::Coverage.name().to_string(), key.to_string());
            entries.insert(entry, vec![floor.max(*percent)]);
        }
    }
    Ok(Baseline(entries))
}

/// The lowest whole percent of each file over the reports, and of all files together under
/// the key `total`. A file that a report has no lines for is taken from the others.
fn find_lowest_percents(reports: &[Report], files: &[RustFile]) -> Result<BTreeMap<String, u32>> {
    if reports.is_empty() {
        bail!("no coverage report was given");
    }
    let mut lowest: BTreeMap<String, u32> = BTreeMap::new();
    for report in reports {
        let measured = measure_files(report, files)?;
        let total = sum_files(&measured).whole_percent();
        let percents = measured
            .into_iter()
            .map(|(path, coverage)| (path, coverage.whole_percent()))
            .chain([(TOTAL_KEY.to_string(), total)]);
        for (key, percent) in percents {
            let slot = lowest.entry(key).or_insert(percent);
            *slot = (*slot).min(percent);
        }
    }
    Ok(lowest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_coverage::{PATH, parse, report_of, source_with_statements};

    const OTHER: &str = "crates/b/src/lib.rs";

    fn files() -> Vec<RustFile> {
        vec![
            parse(PATH, &source_with_statements(100)),
            parse(OTHER, &source_with_statements(100)),
        ]
    }

    /// A report where the first file ran `first` lines of 100 and the second `second`.
    fn report(first: usize, second: usize) -> Report {
        let mut report = report_of(PATH, first, 100 - first);
        report.extend(report_of(OTHER, second, 100 - second));
        report
    }

    fn list(text: &str) -> Baseline {
        Baseline::parse(text).unwrap()
    }

    #[test]
    fn reads_the_floor_of_every_key() {
        let listed = list("coverage\ta\t50\ncoverage\ttotal\t60\n");
        let floors = read_floors(&listed).unwrap();
        assert_eq!(
            floors.into_iter().collect::<Vec<_>>(),
            [("a", 50), ("total", 60)]
        );
    }

    #[test]
    fn refuses_a_list_that_is_not_a_list_of_floors() {
        assert!(read_floors(&list("cyclomatic\tcrates/a run\t12\n")).is_err());
        assert!(read_floors(&list("coverage\ta\t50,40\n")).is_err());
    }

    #[test]
    fn creates_a_floor_for_each_file_below_ninety_percent() {
        let created = create_floors(&[report(80, 95)], &files()).unwrap();
        assert_eq!(
            created.to_text(),
            format!("coverage\t{PATH}\t80\ncoverage\ttotal\t87\n")
        );
    }

    #[test]
    fn takes_the_lowest_share_of_the_reports_rounded_down() {
        let reports = [report(80, 91), report(70, 89), report(90, 99)];
        let created = create_floors(&reports, &files()).unwrap();
        assert_eq!(
            created.to_text(),
            format!("coverage\t{PATH}\t70\ncoverage\t{OTHER}\t89\ncoverage\ttotal\t79\n")
        );
    }

    #[test]
    fn gives_floor_zero_to_a_file_that_one_report_lacks() {
        let lacking = report_of(PATH, 100, 0);
        let created = create_floors(&[report(100, 100), lacking], &files()).unwrap();
        assert_eq!(
            created.to_text(),
            format!("coverage\t{OTHER}\t0\ncoverage\ttotal\t49\n")
        );
    }

    #[test]
    fn lists_no_total_at_ninety_two_percent_or_more() {
        let created = create_floors(&[report(92, 92)], &files()).unwrap();
        assert_eq!(created.to_text(), "");
        let created = create_floors(&[report(91, 91)], &files()).unwrap();
        assert_eq!(created.to_text(), "coverage\ttotal\t91\n");
    }

    #[test]
    fn refuses_to_create_floors_without_a_report() {
        assert!(create_floors(&[], &files()).is_err());
    }

    #[test]
    fn raises_a_floor_and_never_lowers_one() {
        let old = list(&format!("coverage\t{PATH}\t50\ncoverage\t{OTHER}\t60\n"));
        let raised = raise_floors(&old, &[report(70, 40)], &files()).unwrap();
        assert_eq!(
            raised.to_text(),
            format!("coverage\t{PATH}\t70\ncoverage\t{OTHER}\t60\n")
        );
    }

    #[test]
    fn removes_an_entry_that_is_out_of_date_or_has_no_file() {
        let old = list(&format!(
            "coverage\t{PATH}\t50\ncoverage\t{OTHER}\t60\ncoverage\tcrates/gone/src/lib.rs\t10\n"
        ));
        let raised = raise_floors(&old, &[report(92, 91)], &files()).unwrap();
        assert_eq!(raised.to_text(), format!("coverage\t{OTHER}\t91\n"));
    }

    #[test]
    fn never_adds_an_entry() {
        let old = list(&format!("coverage\t{PATH}\t50\n"));
        let raised = raise_floors(&old, &[report(60, 10)], &files()).unwrap();
        assert_eq!(raised.to_text(), format!("coverage\t{PATH}\t60\n"));
    }

    #[test]
    fn raises_the_total_like_a_file() {
        let old = list("coverage\ttotal\t40\n");
        let raised = raise_floors(&old, &[report(60, 50), report(70, 70)], &files()).unwrap();
        assert_eq!(raised.to_text(), "coverage\ttotal\t55\n");
    }

    #[test]
    fn takes_the_lowest_share_of_the_reports_when_raising() {
        let old = list(&format!("coverage\t{PATH}\t50\n"));
        let raised = raise_floors(&old, &[report(80, 0), report(65, 0)], &files()).unwrap();
        assert_eq!(raised.to_text(), format!("coverage\t{PATH}\t65\n"));
        assert!(raise_floors(&old, &[], &files()).is_err());
    }
}
