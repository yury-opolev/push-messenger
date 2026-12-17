//! Reading a coverage report in the `lcov` format.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, bail};

/// Path (relative to the root, with `/`) to line (1-based) to how often the line ran.
pub type Report = BTreeMap<String, BTreeMap<usize, u64>>;

/// Reads the text of an `lcov` report. Windows and Linux paths become the same key: the
/// part of the path below `root`. A file outside `root` is left out. Two records of one file
/// add up. A report that is cut off, that is not understood, or that holds no file inside
/// `root` is an error, never an empty answer.
pub fn read_lcov(text: &str, root: &str) -> Result<Report> {
    let root = normalize_path(root);
    let mut report = Report::new();
    let mut open: Option<Record> = None;
    for (index, line) in text.lines().enumerate() {
        read_line(line, &root, &mut open, &mut report)
            .with_context(|| format!("line {}", index + 1))?;
    }
    if open.is_some() {
        bail!("the report is cut off: the last record has no end_of_record");
    }
    if report.is_empty() {
        bail!("the report has no file below {root}");
    }
    Ok(report)
}

/// The file whose record is being read. `key` is `None` for a file outside the root.
struct Record {
    key: Option<String>,
    lines: BTreeMap<usize, u64>,
}

fn read_line(line: &str, root: &str, open: &mut Option<Record>, report: &mut Report) -> Result<()> {
    if let Some(path) = line.strip_prefix("SF:") {
        if open.is_some() {
            bail!("a file starts before the record of the last one ended");
        }
        *open = Some(Record {
            key: relative_key(path, root),
            lines: BTreeMap::new(),
        });
    } else if let Some(data) = line.strip_prefix("DA:") {
        let record = open.as_mut().context("a line count is not inside a file")?;
        let (number, hits) = parse_hits(data)?;
        let total = record.lines.entry(number).or_insert(0);
        *total = total.saturating_add(hits);
    } else if line == "end_of_record" {
        let record = open.take().context("end_of_record is not inside a file")?;
        add_record(report, record);
    }
    Ok(())
}

fn add_record(report: &mut Report, record: Record) {
    let Some(key) = record.key else {
        return;
    };
    let lines = report.entry(key).or_default();
    for (number, hits) in record.lines {
        let total = lines.entry(number).or_insert(0);
        *total = total.saturating_add(hits);
    }
}

/// `DA:<line>,<hits>[,<checksum>]`.
fn parse_hits(data: &str) -> Result<(usize, u64)> {
    let mut fields = data.split(',');
    let (Some(number), Some(hits)) = (fields.next(), fields.next()) else {
        bail!("`DA:{data}` needs a line and a count");
    };
    let number: usize = number
        .parse()
        .map_err(|_| anyhow!("`DA:{data}` has no line number"))?;
    let hits: u64 = hits
        .parse()
        .map_err(|_| anyhow!("`DA:{data}` has no count"))?;
    if number == 0 {
        bail!("`DA:{data}`: lines start at 1");
    }
    Ok((number, hits))
}

/// The path below `root`, or `None` when the path is somewhere else.
fn relative_key(path: &str, root: &str) -> Option<String> {
    let path = normalize_path(path);
    if let Some(below) = path
        .strip_prefix(root)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        return Some(below.to_string());
    }
    if path.starts_with('/') || has_drive(&path) {
        return None;
    }
    Some(path.trim_start_matches("./").to_string())
}

/// `/` as the separator, no `\\?\` prefix, a lower case drive letter, no trailing `/`.
fn normalize_path(path: &str) -> String {
    let slashed = path.replace('\\', "/");
    let plain = slashed.strip_prefix("//?/").unwrap_or(&slashed);
    let mut text = plain.trim_end_matches('/').to_string();
    if has_drive(&text) {
        text[..1].make_ascii_lowercase();
    }
    text
}

fn has_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str, root: &str) -> Report {
        read_lcov(text, root).unwrap()
    }

    fn failure(text: &str, root: &str) -> String {
        format!("{:#}", read_lcov(text, root).unwrap_err())
    }

    fn lines(report: &Report, path: &str) -> Vec<(usize, u64)> {
        report[path]
            .iter()
            .map(|(line, hits)| (*line, *hits))
            .collect()
    }

    const LINUX: &str = "TN:\nSF:/work/repo/crates/a/src/lib.rs\nFN:1,run\nFNDA:3,run\nDA:1,3\nDA:2,0\nLF:2\nLH:1\nend_of_record\n";

    #[test]
    fn reads_the_hits_of_a_linux_path() {
        let report = read(LINUX, "/work/repo");
        assert_eq!(report.len(), 1);
        assert_eq!(lines(&report, "crates/a/src/lib.rs"), [(1, 3), (2, 0)]);
    }

    #[test]
    fn gives_windows_and_linux_paths_the_same_key() {
        let windows = "SF:C:\\work\\repo\\crates\\a\\src\\lib.rs\nDA:1,3\nDA:2,0\nend_of_record\n";
        for root in ["C:\\work\\repo", "c:/work/repo", "C:\\work\\repo\\"] {
            let report = read(windows, root);
            assert_eq!(
                lines(&report, "crates/a/src/lib.rs"),
                [(1, 3), (2, 0)],
                "{root}"
            );
        }
        let extended = "SF:\\\\?\\C:\\work\\repo\\crates\\a\\src\\lib.rs\nDA:1,3\nend_of_record\n";
        assert!(read(extended, "C:\\work\\repo").contains_key("crates/a/src/lib.rs"));
    }

    #[test]
    fn reads_a_relative_path_as_below_the_root() {
        let text = "SF:crates/a/src/lib.rs\nDA:1,1\nend_of_record\nSF:./crates/b/src/lib.rs\nDA:1,1\nend_of_record\n";
        let report = read(text, "/work/repo");
        assert!(report.contains_key("crates/a/src/lib.rs"));
        assert!(report.contains_key("crates/b/src/lib.rs"));
    }

    #[test]
    fn leaves_out_a_file_outside_the_root() {
        let text = format!(
            "{LINUX}SF:/home/user/.cargo/registry/src/dep/lib.rs\nDA:1,1\nend_of_record\nSF:/work/repo2/crates/a/src/lib.rs\nDA:1,1\nend_of_record\n"
        );
        let report = read(&text, "/work/repo");
        assert_eq!(report.keys().collect::<Vec<_>>(), ["crates/a/src/lib.rs"]);
    }

    #[test]
    fn adds_up_the_hits_of_two_records_of_one_file() {
        let text =
            format!("{LINUX}SF:/work/repo/crates/a/src/lib.rs\nDA:2,4\nDA:3,0\nend_of_record\n");
        let report = read(&text, "/work/repo");
        assert_eq!(
            lines(&report, "crates/a/src/lib.rs"),
            [(1, 3), (2, 4), (3, 0)]
        );
    }

    #[test]
    fn ignores_the_checksum_and_the_lines_it_does_not_need() {
        let text = "TN:t\nSF:/work/repo/a.rs\nFNF:1\nBRDA:1,0,0,1\nDA:5,2,abcdef\nLF:1\nLH:1\nend_of_record\n";
        assert_eq!(lines(&read(text, "/work/repo"), "a.rs"), [(5, 2)]);
    }

    #[test]
    fn keeps_a_file_that_has_no_lines() {
        let text = "SF:/work/repo/a.rs\nend_of_record\n";
        assert!(read(text, "/work/repo")["a.rs"].is_empty());
    }

    #[test]
    fn refuses_a_report_without_files() {
        assert!(failure("", "/work/repo").contains("no file"));
        assert!(failure("TN:\n", "/work/repo").contains("no file"));
    }

    #[test]
    fn refuses_a_report_with_no_file_inside_the_root() {
        let message = failure(LINUX, "/somewhere/else");
        assert!(message.contains("/somewhere/else"), "{message}");
    }

    #[test]
    fn refuses_a_report_that_is_cut_off() {
        let cut = "SF:/work/repo/a.rs\nDA:1,1\n";
        assert!(failure(cut, "/work/repo").contains("end_of_record"));
        let two = "SF:/work/repo/a.rs\nDA:1,1\nSF:/work/repo/b.rs\nend_of_record\n";
        assert!(failure(two, "/work/repo").contains("line 3"));
    }

    #[test]
    fn refuses_a_line_that_is_not_understood_and_names_it() {
        for broken in ["DA:x,1", "DA:1", "DA:1,y", "DA:0,1", "DA:1,-2"] {
            let text = format!("SF:/work/repo/a.rs\n{broken}\nend_of_record\n");
            let message = failure(&text, "/work/repo");
            assert!(message.contains("line 2"), "{broken}: {message}");
        }
        let stray = "DA:1,1\nend_of_record\n";
        assert!(failure(stray, "/work/repo").contains("line 1"));
        assert!(failure("end_of_record\n", "/work/repo").contains("line 1"));
    }

    #[test]
    fn reads_crlf_like_lf() {
        let crlf = LINUX.replace('\n', "\r\n");
        assert_eq!(read(&crlf, "/work/repo"), read(LINUX, "/work/repo"));
    }
}
