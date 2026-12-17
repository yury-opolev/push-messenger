//! Every limit of the quality gates, in one place.

/// What is measured. The order is the order of `DEFINITIONS`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Measure {
    Cyclomatic,
    Cognitive,
    FunctionLines,
    Statements,
    Parameters,
    Depth,
    Closures,
    FileLines,
    Duplicates,
    DocSentence,
    DocAverage,
    DocWord,
    Silenced,
    Coverage,
}

/// Product code and test code have different limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Scope {
    Product,
    Test,
}

/// Share of changed lines that tests must cover, in whole percents.
pub const CHANGED_LINES_PERCENT: u32 = 90;

/// A floor in the list of coverage is out of date when the file reaches this share. It lies
/// above the 90 % limit, so a file that wavers around 90 % does not flip between two verdicts.
pub const COVERAGE_ENTRY_OUT_OF_DATE_PERCENT: u32 = 92;

/// A file, or all files together, may fall short of the coverage it needs by this share of its
/// lines, in whole percents, but by no more than `COVERAGE_ALLOWANCE_LINES` lines. Tests with
/// timing run a few lines differently from one run to the next.
pub const COVERAGE_ALLOWANCE_PERCENT: u32 = 5;

/// The most lines that the coverage allowance can be.
pub const COVERAGE_ALLOWANCE_LINES: u32 = 10;

struct Definition {
    name: &'static str,
    product: Option<u32>,
    test: Option<u32>,
}

const DEFINITIONS: [Definition; 14] = [
    Definition {
        name: "cyclomatic",
        product: Some(10),
        test: Some(10),
    },
    Definition {
        name: "cognitive",
        product: Some(10),
        test: Some(10),
    },
    Definition {
        name: "function-lines",
        product: Some(60),
        test: None,
    },
    Definition {
        name: "statements",
        product: Some(40),
        test: None,
    },
    Definition {
        name: "parameters",
        product: Some(5),
        test: Some(5),
    },
    Definition {
        name: "depth",
        product: Some(3),
        test: Some(3),
    },
    Definition {
        name: "closures",
        product: Some(3),
        test: Some(5),
    },
    Definition {
        name: "file-lines",
        product: Some(500),
        test: Some(1000),
    },
    Definition {
        name: "duplicates",
        product: Some(3),
        test: None,
    },
    Definition {
        name: "doc-sentence",
        product: Some(30),
        test: None,
    },
    Definition {
        name: "doc-average",
        product: Some(18),
        test: None,
    },
    Definition {
        name: "doc-word",
        product: Some(0),
        test: None,
    },
    Definition {
        name: "silenced",
        product: Some(0),
        test: Some(0),
    },
    Definition {
        name: "coverage",
        product: Some(90),
        test: None,
    },
];

impl Measure {
    pub const ALL: [Measure; 14] = [
        Measure::Cyclomatic,
        Measure::Cognitive,
        Measure::FunctionLines,
        Measure::Statements,
        Measure::Parameters,
        Measure::Depth,
        Measure::Closures,
        Measure::FileLines,
        Measure::Duplicates,
        Measure::DocSentence,
        Measure::DocAverage,
        Measure::DocWord,
        Measure::Silenced,
        Measure::Coverage,
    ];

    /// The name used in the list of old problems and in messages.
    pub fn name(self) -> &'static str {
        DEFINITIONS[self as usize].name
    }

    /// The measure with this name in the list, if there is one.
    pub fn from_name(name: &str) -> Option<Measure> {
        Measure::ALL
            .into_iter()
            .find(|measure| measure.name() == name)
    }

    /// The largest allowed value, or `None` when the measure does not apply to the scope.
    pub fn limit(self, scope: Scope) -> Option<u32> {
        let definition = &DEFINITIONS[self as usize];
        match scope {
            Scope::Product => definition.product,
            Scope::Test => definition.test,
        }
    }
}

/// One value over its limit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub measure: Measure,
    /// The key in the list of old problems.
    pub key: String,
    /// `path:line`, for messages only.
    pub place: String,
    pub value: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table of the plan, written out: name, product limit, test limit.
    const AGREED: [(Measure, &str, Option<u32>, Option<u32>); 14] = [
        (Measure::Cyclomatic, "cyclomatic", Some(10), Some(10)),
        (Measure::Cognitive, "cognitive", Some(10), Some(10)),
        (Measure::FunctionLines, "function-lines", Some(60), None),
        (Measure::Statements, "statements", Some(40), None),
        (Measure::Parameters, "parameters", Some(5), Some(5)),
        (Measure::Depth, "depth", Some(3), Some(3)),
        (Measure::Closures, "closures", Some(3), Some(5)),
        (Measure::FileLines, "file-lines", Some(500), Some(1000)),
        (Measure::Duplicates, "duplicates", Some(3), None),
        (Measure::DocSentence, "doc-sentence", Some(30), None),
        (Measure::DocAverage, "doc-average", Some(18), None),
        (Measure::DocWord, "doc-word", Some(0), None),
        (Measure::Silenced, "silenced", Some(0), Some(0)),
        (Measure::Coverage, "coverage", Some(90), None),
    ];

    #[test]
    fn has_the_agreed_values() {
        for (measure, name, product, test) in AGREED {
            assert_eq!(measure.name(), name);
            assert_eq!(
                measure.limit(Scope::Product),
                product,
                "{name} in product code"
            );
            assert_eq!(measure.limit(Scope::Test), test, "{name} in test code");
        }
    }

    #[test]
    fn finds_a_measure_by_its_name() {
        assert_eq!(Measure::from_name("doc-word"), Some(Measure::DocWord));
        assert_eq!(Measure::from_name("nonsense"), None);
    }

    #[test]
    fn lists_every_measure_once_in_the_agreed_order() {
        let agreed: Vec<Measure> = AGREED.iter().map(|row| row.0).collect();
        assert_eq!(Measure::ALL.to_vec(), agreed);
    }

    #[test]
    fn asks_for_changed_lines_to_be_covered_to_ninety_percent() {
        assert_eq!(CHANGED_LINES_PERCENT, 90);
    }

    #[test]
    fn allows_coverage_to_fall_short_by_five_percent_of_the_lines_or_ten_lines() {
        assert_eq!(COVERAGE_ALLOWANCE_PERCENT, 5);
        assert_eq!(COVERAGE_ALLOWANCE_LINES, 10);
    }

    #[test]
    fn calls_a_coverage_entry_out_of_date_at_ninety_two_percent() {
        assert_eq!(COVERAGE_ENTRY_OUT_OF_DATE_PERCENT, 92);
    }
}
