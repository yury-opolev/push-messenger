//! The list of old problems: what it says, how it is read and written, and how findings
//! are compared with it.

use std::collections::BTreeMap;
use std::fmt::Write;

use anyhow::{Result, bail};

use crate::limits::{Finding, Measure};
use crate::problem_text::{advise, describe_limit};

/// The list of old problems in the repository.
pub const BASELINE_PATH: &str = "quality/baseline.txt";

/// The lowest share of lines that tests must run in each file that is below 90 %.
pub const COVERAGE_BASELINE_PATH: &str = "quality/coverage-baseline.txt";

/// The same measure and key, with the values over the limit, largest first, and where each
/// one was found.
type Group<'finding> = Vec<(u32, &'finding str)>;

/// Problems that are allowed for now: `(measure, key)` and the values, largest first.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Baseline(pub BTreeMap<(String, String), Vec<u32>>);

impl Baseline {
    /// Reads the text of the list. Every line is `measure<TAB>key<TAB>values`, the lines are
    /// sorted and none is listed twice, and the values are whole numbers, largest first.
    pub fn parse(text: &str) -> Result<Baseline> {
        let mut entries: BTreeMap<(String, String), Vec<u32>> = BTreeMap::new();
        if text.is_empty() {
            return Ok(Baseline(entries));
        }
        let text = text.strip_suffix('\n').unwrap_or(text);
        for (index, line) in text.split('\n').enumerate() {
            let number = index + 1;
            let (entry, values) =
                parse_line(line).map_err(|error| error.context(format!("line {number}")))?;
            if let Some(previous) = entries.last_key_value() {
                check_order(previous.0, &entry)
                    .map_err(|error| error.context(format!("line {number}")))?;
            }
            entries.insert(entry, values);
        }
        Ok(Baseline(entries))
    }

    /// The text that `parse` reads back to the same list.
    pub fn to_text(&self) -> String {
        let mut text = String::new();
        for ((measure, key), values) in &self.0 {
            let _ = writeln!(text, "{measure}\t{key}\t{}", join_values(values));
        }
        text
    }

    /// A list that holds exactly the given findings.
    pub fn from_findings(findings: &[Finding]) -> Baseline {
        let entries = group_findings(findings)
            .into_iter()
            .map(|(entry, group)| (entry, group.iter().map(|(value, _)| *value).collect()))
            .collect();
        Baseline(entries)
    }

    /// What is wrong with `findings` when this list is the only excuse: a problem that is not
    /// listed, a value above the listed one, and a listed entry that nothing matches.
    pub fn judge(&self, findings: &[Finding]) -> Vec<String> {
        let found = group_findings(findings);
        let mut problems = Vec::new();
        for (entry, group) in &found {
            match self.0.get(entry) {
                Some(listed) => problems.extend(describe_worse_values(entry, listed, group)),
                None => problems.push(describe_unlisted(entry, group)),
            }
        }
        for (entry, listed) in &self.0 {
            if !found.contains_key(entry) {
                problems.push(describe_stale(entry, listed));
            }
        }
        problems
    }

    /// This list with every number lowered to what is found now and every entry that nothing
    /// matches removed. It never adds an entry or raises a number.
    pub fn shrink(&self, findings: &[Finding]) -> Baseline {
        let found = group_findings(findings);
        let mut entries = BTreeMap::new();
        for (entry, listed) in &self.0 {
            let Some(group) = found.get(entry) else {
                continue;
            };
            let lowered: Vec<u32> = listed
                .iter()
                .zip(group)
                .map(|(listed, (found, _))| *listed.min(found))
                .collect();
            entries.insert(entry.clone(), lowered);
        }
        Baseline(entries)
    }
}

fn parse_line(line: &str) -> Result<((String, String), Vec<u32>)> {
    if line.contains('\r') {
        bail!("it contains a carriage return; the list uses LF line endings");
    }
    if line.is_empty() {
        bail!("it is empty");
    }
    let fields: Vec<&str> = line.split('\t').collect();
    let [measure, key, values] = fields[..] else {
        bail!(
            "it needs three fields (measure, key, values) separated by tabs, but has {}",
            fields.len()
        );
    };
    if !Measure::ALL.iter().any(|known| known.name() == measure) {
        bail!("unknown measure \"{measure}\"");
    }
    if key.is_empty() {
        bail!("the key is empty");
    }
    Ok((
        (measure.to_string(), key.to_string()),
        parse_values(values)?,
    ))
}

fn parse_values(text: &str) -> Result<Vec<u32>> {
    let mut values = Vec::new();
    for part in text.split(',') {
        values.push(parse_number(part)?);
    }
    if values.windows(2).any(|pair| pair[0] < pair[1]) {
        bail!("the values \"{text}\" must be written largest first");
    }
    Ok(values)
}

/// A whole number written the way `to_text` writes it: digits only, no leading zero.
fn parse_number(part: &str) -> Result<u32> {
    let is_plain = !part.is_empty()
        && part.bytes().all(|byte| byte.is_ascii_digit())
        && (part == "0" || !part.starts_with('0'));
    match part.parse::<u32>() {
        Ok(number) if is_plain => Ok(number),
        _ => bail!(
            "\"{part}\" is not a number that fits in 32 bits, written without a sign or leading zero"
        ),
    }
}

fn check_order(previous: &(String, String), current: &(String, String)) -> Result<()> {
    if current == previous {
        bail!("{} {} is listed twice", current.0, current.1);
    }
    if current < previous {
        bail!(
            "it is not sorted: it must come after {} {}",
            previous.0,
            previous.1
        );
    }
    Ok(())
}

/// The findings by measure and key. Inside a group: largest value first, then by place.
fn group_findings(findings: &[Finding]) -> BTreeMap<(String, String), Group<'_>> {
    let mut groups: BTreeMap<(String, String), Group<'_>> = BTreeMap::new();
    for finding in findings {
        let entry = (finding.measure.name().to_string(), finding.key.clone());
        groups
            .entry(entry)
            .or_default()
            .push((finding.value, finding.place.as_str()));
    }
    for group in groups.values_mut() {
        group.sort_by(|first, second| second.0.cmp(&first.0).then(first.1.cmp(second.1)));
    }
    groups
}

/// The values as the list writes them: `20,12`.
pub fn join_values(values: &[u32]) -> String {
    let texts: Vec<String> = values.iter().map(u32::to_string).collect();
    texts.join(",")
}

fn describe_unlisted(entry: &(String, String), group: &Group<'_>) -> String {
    let values: Vec<u32> = group.iter().map(|(value, _)| *value).collect();
    format!(
        "{}  {}  {} {} is over the limit ({}) and is not on the list of old problems. {}",
        group[0].1,
        entry.1,
        entry.0,
        join_values(&values),
        describe_limit(&entry.0, &entry.1, Some(values[0])),
        advise(&entry.0, &entry.1)
    )
}

/// One message for each value that is above the value listed in the same place.
fn describe_worse_values(
    entry: &(String, String),
    listed: &[u32],
    group: &Group<'_>,
) -> Vec<String> {
    let mut problems = Vec::new();
    for (index, (value, place)) in group.iter().enumerate() {
        let allowed = listed.get(index).copied();
        if allowed.is_some_and(|allowed| *value <= allowed) {
            continue;
        }
        let allowed_text = allowed.map_or_else(
            || format!("only {} value(s) are listed", listed.len()),
            |allowed| format!("the list allows {allowed}"),
        );
        problems.push(format!(
            "{place}  {}  {} {value} ({}) is worse than the list of old problems: {allowed_text}. {}",
            entry.1,
            entry.0,
            describe_limit(&entry.0, &entry.1, Some(*value)),
            advise(&entry.0, &entry.1)
        ));
    }
    problems
}

fn describe_stale(entry: &(String, String), listed: &[u32]) -> String {
    format!(
        "{BASELINE_PATH}  {}  {} {} is listed, but nothing is over the limit there any more ({}). Remove the entry: run \"cargo xtask baseline\".",
        entry.1,
        entry.0,
        join_values(listed),
        describe_limit(&entry.0, &entry.1, None)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::functions::find_code_problems;
    use crate::limits::Measure;
    use crate::sources::RustFile;

    fn finding(measure: Measure, key: &str, value: u32) -> Finding {
        Finding {
            measure,
            key: key.to_string(),
            place: format!("{key}:7"),
            value,
        }
    }

    fn cyclomatic(key: &str, value: u32) -> Finding {
        finding(Measure::Cyclomatic, key, value)
    }

    fn list(text: &str) -> Baseline {
        Baseline::parse(text).unwrap()
    }

    fn parse_error(text: &str) -> String {
        format!("{:#}", Baseline::parse(text).unwrap_err())
    }

    const LISTED_12: &str = "cyclomatic\tcrates/a run\t12\n";

    #[test]
    fn allows_the_listed_value_and_a_lower_one() {
        let baseline = list(LISTED_12);
        assert!(baseline.judge(&[cyclomatic("crates/a run", 12)]).is_empty());
        assert!(baseline.judge(&[cyclomatic("crates/a run", 11)]).is_empty());
    }

    #[test]
    fn reports_a_higher_value_with_both_numbers() {
        let problems = list(LISTED_12).judge(&[cyclomatic("crates/a run", 13)]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("13"), "{problems:?}");
        assert!(problems[0].contains("12"), "{problems:?}");
        assert!(problems[0].contains("crates/a run"), "{problems:?}");
        assert!(problems[0].contains("crates/a run:7"), "{problems:?}");
    }

    #[test]
    fn reports_a_problem_that_is_not_listed() {
        let problems = list(LISTED_12).judge(&[
            cyclomatic("crates/a run", 12),
            cyclomatic("crates/a other", 11),
        ]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("crates/a other"), "{problems:?}");
        assert!(problems[0].contains("11"), "{problems:?}");
    }

    #[test]
    fn reports_a_problem_of_another_measure_under_the_same_key() {
        let problems = list(LISTED_12).judge(&[finding(Measure::Cognitive, "crates/a run", 12)]);
        assert!(
            problems.iter().any(|problem| problem.contains("cognitive")),
            "{problems:?}"
        );
    }

    #[test]
    fn tells_the_writer_not_to_switch_a_rule_off() {
        let silenced = finding(Measure::Silenced, "crates/a allow(dead_code)", 1);
        let problems = Baseline::default().judge(std::slice::from_ref(&silenced));
        assert!(
            problems[0].contains("Do not switch a rule off"),
            "{problems:?}"
        );
        let listed = list("silenced\tcrates/a allow(dead_code)\t1\n");
        let worse = listed.judge(&[Finding {
            value: 2,
            ..silenced
        }]);
        assert!(worse[0].contains("Do not switch a rule off"), "{worse:?}");
        let other = Baseline::default().judge(&[cyclomatic("crates/a run", 12)]);
        assert!(other[0].contains("Make the code simpler"), "{other:?}");
    }

    #[test]
    fn names_the_limit_in_every_message() {
        let unlisted = Baseline::default().judge(&[cyclomatic("crates/a run", 12)]);
        assert!(unlisted[0].contains("the limit is 10"), "{unlisted:?}");
        let worse = list(LISTED_12).judge(&[cyclomatic("crates/a run", 13)]);
        assert!(worse[0].contains("the limit is 10"), "{worse:?}");
        let stale = list(LISTED_12).judge(&[]);
        assert!(stale[0].contains("the limit is 10"), "{stale:?}");
        let in_tests =
            Baseline::default().judge(&[finding(Measure::Closures, "crates/a run (tests)", 6)]);
        assert!(in_tests[0].contains("the limit is 5"), "{in_tests:?}");
        let lines = Baseline::default().judge(&[finding(Measure::FileLines, "a.rs", 640)]);
        assert!(lines[0].contains("the limit is 500"), "{lines:?}");
    }

    #[test]
    fn says_that_a_document_value_is_a_number_of_sentences_and_what_to_do() {
        let found = [finding(Measure::DocSentence, "docs/guide.md", 22)];
        let problems = Baseline::default().judge(&found);
        let message = &problems[0];
        assert!(
            message.contains("22 sentences have more than 30 words"),
            "{message}"
        );
        assert!(message.contains("Use shorter sentences."), "{message}");
        assert!(
            message.contains("cargo xtask docs docs/guide.md"),
            "{message}"
        );
        let average = Baseline::default().judge(&[finding(Measure::DocAverage, "a.md", 20)]);
        assert!(average[0].contains("average 20 words"), "{average:?}");
        assert!(average[0].contains("Use shorter sentences."), "{average:?}");
        let word = Baseline::default().judge(&[finding(Measure::DocWord, "a.md", 2)]);
        assert!(word[0].contains("2 banned words"), "{word:?}");
        assert!(word[0].contains("cargo xtask docs a.md"), "{word:?}");
    }

    #[test]
    fn names_the_document_command_for_a_stale_or_worse_document_entry() {
        let listed = list("doc-sentence\tdocs/guide.md\t22\n");
        let stale = listed.judge(&[]);
        assert!(stale[0].contains("cargo xtask baseline"), "{stale:?}");
        let worse = listed.judge(&[finding(Measure::DocSentence, "docs/guide.md", 23)]);
        assert!(
            worse[0].contains("cargo xtask docs docs/guide.md"),
            "{worse:?}"
        );
        assert!(worse[0].contains("23 sentences"), "{worse:?}");
    }

    #[test]
    fn reports_an_entry_that_nothing_matches_and_names_the_command() {
        let problems = list(LISTED_12).judge(&[]);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("crates/a run"), "{problems:?}");
        assert!(
            problems[0].contains("run \"cargo xtask baseline\""),
            "{problems:?}"
        );
    }

    #[test]
    fn compares_several_values_from_large_to_small() {
        let baseline = list("cyclomatic\tcrates/a run\t20,12\n");
        let judge = |values: &[u32]| {
            let findings: Vec<Finding> = values
                .iter()
                .map(|value| cyclomatic("crates/a run", *value))
                .collect();
            baseline.judge(&findings)
        };
        assert!(judge(&[12, 20]).is_empty());
        assert!(judge(&[20]).is_empty());
        assert!(judge(&[11, 20]).is_empty());
        assert_eq!(judge(&[21, 5]).len(), 1);
        assert_eq!(judge(&[13, 13]).len(), 1);
        assert_eq!(judge(&[20, 12, 11]).len(), 1, "a third value is new");
    }

    #[test]
    fn does_not_fail_for_a_listed_key_when_only_one_of_its_values_is_left() {
        let baseline = list("cyclomatic\tcrates/a run\t20,12\n");
        assert!(baseline.judge(&[cyclomatic("crates/a run", 15)]).is_empty());
    }

    #[test]
    fn parses_and_writes_the_same_text() {
        let text = "cognitive\tcrates/a Bridge::run\t30,12\ncyclomatic\tcrates/a <A as B>::c\t11\nfile-lines\tcrates/a/src/lib.rs\t640\n";
        let baseline = list(text);
        assert_eq!(baseline.0.len(), 3);
        assert_eq!(baseline.to_text(), text);
        assert_eq!(list(&baseline.to_text()), baseline);
    }

    #[test]
    fn writes_nothing_for_an_empty_list() {
        assert_eq!(Baseline::default().to_text(), "");
        assert_eq!(list(""), Baseline::default());
    }

    #[test]
    fn builds_the_list_from_findings_with_the_largest_value_first() {
        let baseline = Baseline::from_findings(&[
            cyclomatic("crates/a run", 11),
            cyclomatic("crates/a run", 14),
            finding(Measure::Depth, "crates/a deep", 4),
        ]);
        assert_eq!(
            baseline.to_text(),
            "cyclomatic\tcrates/a run\t14,11\ndepth\tcrates/a deep\t4\n"
        );
    }

    #[test]
    fn refuses_lines_that_are_unsorted_doubled_or_malformed() {
        let cases = [
            ("cyclomatic\tb\t5\ncyclomatic\ta\t5\n", "line 2", "sorted"),
            ("cyclomatic\ta\t5\ncyclomatic\ta\t4\n", "line 2", "twice"),
            ("cyclomatic\ta\t5\ncognitive\ta\t5\n", "line 2", "sorted"),
            ("cyclomatic\ta\t5,6\n", "line 1", "largest first"),
            ("cyclomatic\ta\n", "line 1", "three"),
            ("cyclomatic\ta\t5\textra\n", "line 1", "three"),
            ("cyclomatic\ta\t\n", "line 1", "number"),
            ("cyclomatic\ta\t5,\n", "line 1", "number"),
            ("cyclomatic\ta\t-5\n", "line 1", "number"),
            ("cyclomatic\ta\t+5\n", "line 1", "number"),
            ("cyclomatic\ta\t05\n", "line 1", "number"),
            ("cyclomatic\ta\t4294967296\n", "line 1", "number"),
            ("cyclomatic\ta\t5\n\ncyclomatic\tb\t5\n", "line 2", "empty"),
            ("cyclomatic\t\t5\n", "line 1", "key"),
            ("nonsense\ta\t5\n", "line 1", "nonsense"),
            ("cyclomatic\ta\t5\r\n", "line 1", "carriage return"),
        ];
        for (text, line, word) in cases {
            let message = parse_error(text);
            assert!(message.contains(line), "{text:?}: {message}");
            assert!(message.contains(word), "{text:?}: {message}");
        }
    }

    /// Measures the given files of a crate the way `cargo xtask` does.
    fn measure(files: &[(&str, &str)]) -> Vec<Finding> {
        let files: Vec<RustFile> = files
            .iter()
            .map(|(path, source)| RustFile::parse(path, source).unwrap())
            .collect();
        find_code_problems(&files).unwrap()
    }

    const HEAVY_METHOD: &str = "impl<T: Clone> Bridge<T> {\n    pub fn run(&self, a: u32, b: u32, c: u32, d: u32, e: u32, f: u32) {\n        if a > 0 { if b > 0 { if c > 0 { if d > 0 { self.go(); } } } }\n    }\n}\n";

    fn list_of(files: &[(&str, &str)]) -> Baseline {
        let findings = measure(files);
        assert!(
            findings.len() >= 2,
            "the source must have problems: {findings:?}"
        );
        Baseline::from_findings(&findings)
    }

    fn assert_no_noise(listed: &Baseline, files: &[(&str, &str)]) {
        let problems = listed.judge(&measure(files));
        assert!(problems.is_empty(), "{problems:?}");
    }

    #[test]
    fn makes_no_noise_when_lines_are_added_above_a_function() {
        let listed = list_of(&[("crates/a/src/lib.rs", HEAVY_METHOD)]);
        let moved_down =
            format!("//! New docs.\n\nuse std::fmt;\n\nconst A: u32 = 1;\n\n{HEAVY_METHOD}");
        assert_no_noise(&listed, &[("crates/a/src/lib.rs", &moved_down)]);
    }

    #[test]
    fn makes_no_noise_when_functions_change_places() {
        let light = "pub fn light() {}\n";
        let listed = list_of(&[("crates/a/src/lib.rs", &format!("{HEAVY_METHOD}{light}"))]);
        assert_no_noise(
            &listed,
            &[("crates/a/src/lib.rs", &format!("{light}{HEAVY_METHOD}"))],
        );
    }

    #[test]
    fn makes_no_noise_when_a_function_moves_to_another_file_of_the_crate() {
        let listed = list_of(&[("crates/a/src/lib.rs", HEAVY_METHOD)]);
        assert_no_noise(
            &listed,
            &[
                ("crates/a/src/lib.rs", "pub mod bridge;\n"),
                ("crates/a/src/bridge/inner.rs", HEAVY_METHOD),
            ],
        );
    }

    #[test]
    fn makes_no_noise_when_a_file_is_renamed() {
        let listed = list_of(&[("crates/a/src/old_name.rs", HEAVY_METHOD)]);
        assert_no_noise(&listed, &[("crates/a/src/new_name.rs", HEAVY_METHOD)]);
    }

    #[test]
    fn makes_no_noise_when_the_generics_change() {
        let listed = list_of(&[("crates/a/src/lib.rs", HEAVY_METHOD)]);
        let changed = HEAVY_METHOD.replace(
            "impl<T: Clone> Bridge<T>",
            "impl<U: Clone + Send, V> Bridge<U, V>",
        );
        assert_no_noise(&listed, &[("crates/a/src/lib.rs", &changed)]);
    }

    #[test]
    fn does_not_excuse_a_function_that_moves_to_another_crate() {
        let listed = list_of(&[("crates/a/src/lib.rs", HEAVY_METHOD)]);
        let problems = listed.judge(&measure(&[("crates/b/src/lib.rs", HEAVY_METHOD)]));
        assert!(!problems.is_empty());
    }

    #[test]
    fn lowers_numbers_and_drops_what_is_gone_but_never_adds_or_raises() {
        let baseline = list(
            "cyclomatic\tcrates/a gone\t12\ncyclomatic\tcrates/a lower\t20,12\ncyclomatic\tcrates/a same\t11\n",
        );
        let shrunk = baseline.shrink(&[
            cyclomatic("crates/a lower", 15),
            cyclomatic("crates/a same", 11),
            cyclomatic("crates/a new", 30),
            cyclomatic("crates/a same", 99),
        ]);
        assert_eq!(
            shrunk.to_text(),
            "cyclomatic\tcrates/a lower\t15\ncyclomatic\tcrates/a same\t11\n"
        );
    }

    #[test]
    fn shrinks_each_position_to_the_smaller_of_the_two_values() {
        let baseline = list("cyclomatic\tcrates/a run\t20,12\n");
        let shrunk = baseline.shrink(&[
            cyclomatic("crates/a run", 13),
            cyclomatic("crates/a run", 13),
        ]);
        assert_eq!(shrunk.to_text(), "cyclomatic\tcrates/a run\t13,12\n");
    }
}
