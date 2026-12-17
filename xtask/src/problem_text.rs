//! The words of a message about a value over its limit.

use crate::limits::{Measure, Scope};
use crate::scope_keys::split_scoped_key;

/// What the limit is for the entry `key` of `measure`, and what the value counts. The limit
/// is the one of test code when the key says so.
pub fn describe_limit(measure: &str, key: &str, value: Option<u32>) -> String {
    let (_, scope) = split_scoped_key(key);
    let known = Measure::from_name(measure);
    let limit = known
        .and_then(|measure| measure.limit(scope))
        .or_else(|| known.and_then(|measure| measure.limit(Scope::Product)))
        .unwrap_or_default();
    match (known, value) {
        (Some(Measure::DocSentence), Some(value)) => {
            format!("{value} sentences have more than {limit} words")
        }
        (Some(Measure::DocSentence), None) => {
            format!("it counts sentences of more than {limit} words")
        }
        (Some(Measure::DocAverage), Some(value)) => {
            format!("sentences average {value} words; the limit is {limit}")
        }
        (Some(Measure::DocWord), Some(value)) => {
            format!("{value} banned words; the limit is {limit}")
        }
        (Some(Measure::FileLines), Some(value)) => {
            format!("{value} lines of code; the limit is {limit}")
        }
        (Some(Measure::Silenced), Some(1)) => {
            format!("a rule is switched off once; the limit is {limit}")
        }
        (Some(Measure::Silenced), Some(value)) => {
            format!("a rule is switched off {value} times; the limit is {limit}")
        }
        _ => format!("the limit is {limit}"),
    }
}

/// What to do about a value over its limit.
pub fn advise(measure: &str, key: &str) -> String {
    match Measure::from_name(measure) {
        Some(Measure::Silenced) => "Do not switch a rule off; remove it.".to_string(),
        Some(Measure::DocSentence | Measure::DocAverage) => {
            format!("Use shorter sentences. Run `cargo xtask docs {key}` to see each one.")
        }
        Some(Measure::DocWord) => {
            format!("Use the plainer word. Run `cargo xtask docs {key}` to see each one.")
        }
        _ => "Make the code simpler.".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_once_and_not_1_times_for_a_rule_that_is_switched_off_once() {
        let once = describe_limit(
            "silenced",
            "crates/a allow(dead_code) (product, item)",
            Some(1),
        );
        assert!(once.contains("switched off once"), "{once}");
        let twice = describe_limit(
            "silenced",
            "crates/a allow(dead_code) (product, item)",
            Some(2),
        );
        assert!(twice.contains("switched off 2 times"), "{twice}");
    }

    #[test]
    fn names_the_limit_of_the_scope_that_the_key_says() {
        assert_eq!(
            describe_limit("closures", "crates/a run", None),
            "the limit is 3"
        );
        assert_eq!(
            describe_limit("closures", "crates/a run (tests)", None),
            "the limit is 5"
        );
        assert_eq!(
            describe_limit("function-lines", "crates/a run (tests)", None),
            "the limit is 60"
        );
    }

    #[test]
    fn says_what_each_value_counts() {
        assert_eq!(
            describe_limit("doc-sentence", "a.md", Some(22)),
            "22 sentences have more than 30 words"
        );
        assert_eq!(
            describe_limit("doc-average", "a.md", Some(20)),
            "sentences average 20 words; the limit is 18"
        );
        assert_eq!(
            describe_limit("doc-word", "a.md", Some(2)),
            "2 banned words; the limit is 0"
        );
        assert_eq!(
            describe_limit("file-lines", "a.rs", Some(640)),
            "640 lines of code; the limit is 500"
        );
        assert_eq!(
            describe_limit("cyclomatic", "crates/a run", Some(12)),
            "the limit is 10"
        );
    }

    #[test]
    fn advises_by_kind_of_problem() {
        assert!(advise("silenced", "crates/a x").contains("Do not switch a rule off"));
        assert!(advise("doc-word", "a.md").contains("cargo xtask docs a.md"));
        assert!(advise("doc-average", "a.md").contains("Use shorter sentences."));
        assert_eq!(
            advise("cyclomatic", "crates/a run"),
            "Make the code simpler."
        );
    }
}
